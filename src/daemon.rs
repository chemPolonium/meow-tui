//! Headless daemon mode and TUI attachment.
//!
//! `meow-tui daemon` runs the embedded kernel without the TUI, publishes a
//! small state file (API address, secret, control endpoint) and waits for a
//! stop request. The TUI attaches to that API when a daemon is already
//! running, so quitting the TUI leaves the proxy running.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tracing::{error, info, warn};

use crate::core::{self, CoreEvent, ListenerInfo};

const START_TIMEOUT: Duration = Duration::from_secs(120);
const CONTROL_PING_TIMEOUT: Duration = Duration::from_millis(700);
const START_WAIT: Duration = Duration::from_secs(120);
const STOP_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DaemonState {
    pub pid: u32,
    pub api_base: String,
    pub secret: Option<String>,
    pub control_addr: String,
    pub control_token: String,
    pub config: String,
    /// Explicit `--dir` home passed when the daemon was launched, so a
    /// restart preserves custom data/geodata locations.
    #[serde(default)]
    pub home: Option<String>,
    pub started_at: i64,
    pub listeners: Vec<ListenerInfo>,
}

pub fn state_path() -> PathBuf {
    crate::app_dir().join("daemon.json")
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn read_state() -> Option<DaemonState> {
    let text = std::fs::read_to_string(state_path()).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_state(state: &DaemonState) -> Result<()> {
    let path = state_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(state)?;
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(text.as_bytes())?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, text)?;
    }
    Ok(())
}

fn remove_state() {
    let _ = std::fs::remove_file(state_path());
}

/// Ping the daemon control port, retrying briefly so that a freshly started
/// daemon is not mistaken for a stale state file.
fn ping_control(addr: &str) -> bool {
    for attempt in 0..3 {
        if ping_control_once(addr) {
            return true;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    false
}

fn ping_control_once(addr: &str) -> bool {
    let Ok(addr) = addr.parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, CONTROL_PING_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(CONTROL_PING_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONTROL_PING_TIMEOUT));
    let request = "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = [0u8; 64];
    let Ok(read) = stream.read(&mut response) else {
        return false;
    };
    String::from_utf8_lossy(&response[..read]).starts_with("HTTP/1.1 200")
}

/// Return the running daemon, removing a stale state file.
pub fn running_state() -> Option<DaemonState> {
    let state = read_state()?;
    if !ping_control(&state.control_addr) {
        remove_state();
        return None;
    }
    if !state.listeners.iter().any(|listener| listener.bound) {
        // A daemon that failed to bind every proxy listener is an API-only
        // ghost; do not let a TUI attach to it instead of a working kernel.
        let _ = stop_impl();
        remove_state();
        return None;
    }
    Some(state)
}

fn generate_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0),
    );
    format!("{:016x}", hasher.finish())
}

fn init_logging() -> Result<(
    tracing_appender::non_blocking::WorkerGuard,
    broadcast::Sender<meow_api::log_stream::LogMessage>,
)> {
    use tracing_subscriber::filter::LevelFilter;
    use tracing_subscriber::prelude::*;

    let log_dir = crate::app_dir().join("logs");
    std::fs::create_dir_all(&log_dir)
        .with_context(|| format!("创建日志目录失败: {}", log_dir.display()))?;
    let file = tracing_appender::rolling::daily(&log_dir, "meow-tui.log");
    let (writer, guard) = tracing_appender::non_blocking(file);
    let (log_tx, _) = broadcast::channel(1_024);

    let _ = tracing_subscriber::registry()
        .with(LevelFilter::INFO)
        .with(
            meow_api::log_stream::LogBroadcastLayer { tx: log_tx.clone() }
                .with_filter(LevelFilter::TRACE),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_ansi(false),
        )
        .try_init();

    Ok((guard, log_tx))
}

/// Run the headless kernel in the foreground (used by the OS service /
/// scheduled task and by `meow-tui daemon`).
pub fn run(config_path: PathBuf, home: Option<PathBuf>) -> Result<()> {
    let (_log_guard, log_tx) = init_logging()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("meow-tui-daemon")
        .build()
        .context("创建后台内核运行时失败")?;
    runtime.block_on(run_async(config_path, home, log_tx))
}

async fn run_async(
    config_path: PathBuf,
    home: Option<PathBuf>,
    log_tx: broadcast::Sender<meow_api::log_stream::LogMessage>,
) -> Result<()> {
    let (events_tx, events_rx) = std::sync::mpsc::channel();
    let mut kernel = core::spawn_kernel(config_path.clone(), log_tx, events_tx);
    let info = wait_started(&events_rx).await?;
    if !listeners_ready(&info.listeners) {
        let details = info
            .listeners
            .iter()
            .filter(|listener| !listener.bound)
            .map(|listener| format!("{} {}:{}", listener.name, listener.listen, listener.port))
            .collect::<Vec<_>>()
            .join(", ");
        let detail_text = if details.is_empty() {
            "没有可用监听器".to_string()
        } else {
            details
        };
        error!("后台内核监听端口启动失败: {detail_text}");
        let _ = tokio::task::spawn_blocking(move || kernel.stop()).await;
        bail!("监听端口启动失败（可能被其他代理占用）: {detail_text}");
    }

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .context("绑定后台控制端口失败")?;
    let control_addr = listener.local_addr()?.to_string();
    let (stop_tx, stop_rx) = watch::channel(false);
    let home = home
        .map(|path| absolute(&path).unwrap_or(path))
        .map(|path| path.to_string_lossy().to_string());
    let state = DaemonState {
        pid: std::process::id(),
        api_base: info.api_base.clone(),
        secret: info.secret.clone(),
        control_addr: control_addr.clone(),
        control_token: generate_token(),
        config: config_path.to_string_lossy().to_string(),
        home,
        started_at: now_secs(),
        listeners: info.listeners.clone(),
    };
    let state_for_control = state.clone();
    tokio::spawn(async move {
        control_loop(listener, stop_tx, state_for_control).await;
    });
    // Publish the state file only once the control endpoint is being served,
    // so `start` returning means `status` / the TUI can attach immediately.
    write_state(&state)?;
    info!(
        "meow-tui daemon 已启动: api={}, control={}, pid={}",
        state.api_base, control_addr, state.pid
    );

    tokio::select! {
        _ = wait_stop(stop_rx) => {
            info!("收到后台停止请求");
        }
        _ = shutdown_signal() => {
            info!("收到系统停止信号");
        }
    }

    // Stop the kernel (release all proxy/API ports) before clearing the
    // state file. `stop` waits for the control port to close, so a
    // subsequent `start`/`restart` cannot race the old listeners.
    let _ = tokio::task::spawn_blocking(move || kernel.stop()).await;
    remove_state();
    Ok(())
}

pub(crate) fn listeners_ready(listeners: &[core::ListenerInfo]) -> bool {
    let any_bound = listeners.iter().any(|listener| listener.bound);
    let mixed_unbound = listeners
        .iter()
        .any(|listener| listener.kind == "mixed" && !listener.bound);
    any_bound && !mixed_unbound
}

async fn wait_started(events: &std::sync::mpsc::Receiver<CoreEvent>) -> Result<core::KernelInfo> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match events.try_recv() {
            Ok(CoreEvent::Started(info)) => return Ok(info),
            Ok(CoreEvent::Failed(message)) => bail!("内核启动失败: {message}"),
            Ok(CoreEvent::Stopped) => bail!("内核在启动前停止"),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                bail!("内核线程提前退出")
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if Instant::now() >= deadline {
                    bail!("内核启动超时");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn wait_stop(mut stop: watch::Receiver<bool>) {
    while !*stop.borrow() {
        if stop.changed().await.is_err() {
            break;
        }
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(terminate) = terminate.as_mut() {
                    terminate.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn control_loop(listener: TcpListener, stop: watch::Sender<bool>, state: DaemonState) {
    loop {
        match listener.accept().await {
            Ok((mut socket, _)) => {
                let stop = stop.clone();
                let state = state.clone();
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(10),
                        handle_control(&mut socket, stop, &state),
                    )
                    .await;
                });
            }
            Err(error) => {
                warn!("后台控制端口 accept 失败: {error}");
                break;
            }
        }
    }
}

async fn handle_control(
    socket: &mut tokio::net::TcpStream,
    stop: watch::Sender<bool>,
    state: &DaemonState,
) -> std::io::Result<()> {
    let mut request = Vec::with_capacity(1024);
    let mut buffer = [0u8; 1024];
    loop {
        let read = socket.read(&mut buffer).await?;
        if read == 0 {
            return Ok(());
        }
        request.extend_from_slice(&buffer[..read]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if request.len() > 16 * 1024 {
            return respond(socket, 413, "text/plain", b"request too large").await;
        }
    }

    let text = String::from_utf8_lossy(&request);
    let mut lines = text.lines();
    let Some(request_line) = lines.next() else {
        return respond(socket, 400, "text/plain", b"bad request").await;
    };
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    let (method, path) = match parts.as_slice() {
        [method, path, ..] => (*method, *path),
        _ => return respond(socket, 400, "text/plain", b"bad request").await,
    };
    let path = path.split('?').next().unwrap_or(path);

    match (method, path) {
        ("GET", "/health") => respond(socket, 200, "text/plain", b"ok").await,
        ("GET", "/status") => {
            let body = serde_json::json!({
                "pid": state.pid,
                "api_base": state.api_base,
                "config": state.config,
                "started_at": state.started_at,
                "control_addr": state.control_addr,
                "listeners": state.listeners,
            });
            respond(
                socket,
                200,
                "application/json",
                serde_json::to_string(&body).unwrap_or_default().as_bytes(),
            )
            .await
        }
        ("POST", "/stop") => {
            let token = lines.find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("x-meow-tui-token")
                    .then(|| value.trim())
            });
            if token != Some(state.control_token.as_str()) {
                return respond(socket, 403, "text/plain", b"forbidden").await;
            }
            respond(socket, 200, "text/plain", b"stopping").await?;
            let _ = stop.send(true);
            Ok(())
        }
        _ => respond(socket, 404, "text/plain", b"not found").await,
    }
}

async fn respond(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes()).await?;
    socket.write_all(body).await?;
    socket.flush().await
}

fn absolute(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn spawn_daemon(config_path: &Path, home: Option<&Path>) -> Result<std::process::Child> {
    let exe = std::env::current_exe().context("定位 meow-tui 可执行文件失败")?;
    let config = absolute(config_path)?;
    let mut command = Command::new(exe);
    command.arg("daemon").arg("--config").arg(&config);
    if let Some(home) = home {
        command.arg("--dir").arg(absolute(home)?);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        command.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    let child = command.spawn().context("启动后台内核进程失败")?;
    Ok(child)
}

pub fn start_wait(config_path: &Path, home: Option<&Path>) -> Result<DaemonState> {
    if let Some(state) = running_state() {
        return Ok(state);
    }
    // Clear a stale state file before the child writes a fresh one.
    remove_state();
    let mut child = spawn_daemon(config_path, home)?;
    let deadline = Instant::now() + START_WAIT;
    while Instant::now() < deadline {
        if let Some(state) = running_state() {
            return Ok(state);
        }
        if let Ok(Some(status)) = child.try_wait() {
            bail!(
                "后台内核启动失败（退出码 {status}）；请查看日志 {}",
                crate::app_dir().join("logs").display()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!(
        "后台内核启动超时；请查看日志 {}",
        crate::app_dir().join("logs").display()
    )
}

pub fn start(config_path: &Path, home: Option<&Path>) -> Result<()> {
    let already = running_state().is_some();
    let state = start_wait(config_path, home)?;
    println!(
        "meow-tui 后台内核{}: {} (pid {})",
        if already { "已在运行" } else { "已启动" },
        state.api_base,
        state.pid
    );
    println!("日志: {}", crate::app_dir().join("logs").display());
    Ok(())
}

/// Login launcher: spawn the detached daemon and exit immediately.
///
/// The Windows `Run` entry invokes this so the brief console window closes as
/// soon as the daemon has been created, instead of waiting for it to finish
/// starting.
pub fn launch(config_path: &Path, home: Option<&Path>) -> Result<()> {
    if running_state().is_some() {
        return Ok(());
    }
    remove_state();
    let _child = spawn_daemon(config_path, home)?;
    Ok(())
}

fn stop_impl() -> Result<bool> {
    let Some(state) = read_state() else {
        return Ok(false);
    };
    if !ping_control(&state.control_addr) {
        remove_state();
        return Ok(false);
    }
    let addr: SocketAddr = state.control_addr.parse().context("后台控制地址无效")?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .context("连接后台控制端口失败")?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let request = format!(
        "POST /stop HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Meow-Tui-Token: {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        state.control_token
    );
    stream.write_all(request.as_bytes())?;
    let mut response = [0u8; 128];
    let _ = stream.read(&mut response);

    let deadline = Instant::now() + STOP_WAIT;
    while Instant::now() < deadline {
        if !ping_control(&state.control_addr) {
            remove_state();
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("后台内核未在超时内停止")
}

pub fn stop_silent() -> Result<()> {
    stop_impl().map(|_| ())
}

pub fn stop() -> Result<()> {
    if stop_impl()? {
        println!("meow-tui 后台内核已停止");
    } else {
        println!("meow-tui 后台内核未运行");
    }
    Ok(())
}

/// Stop the running daemon (if any) and start it again.
///
/// When a daemon is already running its recorded config/home are reused so
/// `meow-tui restart` works without repeating the original `--config`/`--dir`
/// arguments. If nothing is running, this behaves like `start`.
pub fn restart(config_path: &Path, home: Option<&Path>) -> Result<()> {
    let previous = running_state();
    let was_running = previous.is_some();
    let target_config = previous
        .as_ref()
        .map(|state| PathBuf::from(&state.config))
        .unwrap_or_else(|| config_path.to_path_buf());
    let target_home = previous
        .as_ref()
        .and_then(|state| state.home.as_deref().map(PathBuf::from))
        .or_else(|| home.map(Path::to_path_buf));
    if was_running {
        stop_impl()?;
    }
    let state = start_wait(&target_config, target_home.as_deref())?;
    println!(
        "meow-tui 后台内核{}: {} (pid {})",
        if was_running {
            "已重启"
        } else {
            "已启动"
        },
        state.api_base,
        state.pid
    );
    println!("日志: {}", crate::app_dir().join("logs").display());
    Ok(())
}

pub fn status() -> Result<()> {
    match running_state() {
        Some(state) => {
            println!("meow-tui 后台内核: 运行中");
            println!("  API:   {}", state.api_base);
            println!("  配置:  {}", state.config);
            println!("  PID:   {}", state.pid);
            println!("  控制:  {}", state.control_addr);
            println!("  日志:  {}", crate::app_dir().join("logs").display());
            for listener in &state.listeners {
                println!(
                    "  {} ({}) {}:{} {}",
                    listener.name,
                    listener.kind,
                    listener.listen,
                    listener.port,
                    if listener.bound {
                        "已监听"
                    } else {
                        "未启动"
                    }
                );
            }
        }
        None => println!("meow-tui 后台内核: 未运行"),
    }
    Ok(())
}

#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
fn startup_script() -> PathBuf {
    crate::app_dir().join("startup.vbs")
}

/// Build the `HKCU\...\Run` value used at login.
///
/// It points straight at the current executable with the internal `launch`
/// command. The launcher spawns a detached daemon and exits immediately, so the
/// console window only flashes briefly; no VBScript or PowerShell is involved.
#[cfg(windows)]
fn autostart_value(exe: &Path, config: &Path, home: Option<&Path>) -> Result<String> {
    let config = absolute(config)?;
    let mut value = format!(
        "\"{}\" launch --config \"{}\"",
        exe.display(),
        config.display()
    );
    if let Some(home) = home {
        value.push_str(&format!(" --dir \"{}\"", absolute(home)?.display()));
    }
    Ok(value)
}

#[cfg(windows)]
pub fn install_autostart(config_path: &Path, home: Option<&Path>) -> Result<()> {
    let exe = std::env::current_exe().context("定位 meow-tui 可执行文件失败")?;
    let value = autostart_value(&exe, config_path, home)?;
    let status = Command::new("reg")
        .args([
            "add",
            RUN_KEY,
            "/v",
            "meow-tui",
            "/t",
            "REG_SZ",
            "/d",
            value.as_str(),
            "/f",
        ])
        .status()
        .context("执行 reg add 失败")?;
    if !status.success() {
        bail!("注册登录自启动失败（reg add 退出码 {status}）");
    }
    // Remove the legacy VBS watchdog so it can no longer run or pop a script
    // error at login.
    let _ = std::fs::remove_file(startup_script());
    Ok(())
}

#[cfg(windows)]
pub fn remove_autostart() -> Result<bool> {
    let status = Command::new("reg")
        .args(["delete", RUN_KEY, "/v", "meow-tui", "/f"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("执行 reg delete 失败")?;
    let _ = std::fs::remove_file(startup_script());
    Ok(status.success())
}

#[cfg(windows)]
pub fn autostart_installed() -> bool {
    Command::new("reg")
        .args(["query", RUN_KEY, "/v", "meow-tui"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn service_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("systemd/user/meow-tui.service")
}

#[cfg(target_os = "linux")]
pub fn install_autostart(config_path: &Path, home: Option<&Path>) -> Result<()> {
    let exe = std::env::current_exe()?;
    let config = absolute(config_path)?;
    let mut exec = format!(
        "\"{}\" daemon --config \"{}\"",
        exe.display(),
        config.display()
    );
    if let Some(home) = home {
        exec.push_str(&format!(" --dir \"{}\"", home.display()));
    }
    let path = service_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let unit = format!(
        "[Unit]\nDescription=meow-tui background kernel\nAfter=network-online.target\n\n[Service]\nExecStart={exec}\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n"
    );
    std::fs::write(&path, unit)?;
    for args in [
        vec!["--user", "daemon-reload"],
        vec!["--user", "enable", "meow-tui.service"],
    ] {
        let status = Command::new("systemctl").args(args).status()?;
        if !status.success() {
            bail!("systemctl 失败");
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn remove_autostart() -> Result<bool> {
    let path = service_path();
    let existed = path.exists();
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "meow-tui.service"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = std::fs::remove_file(&path);
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(existed)
}

#[cfg(target_os = "linux")]
pub fn autostart_installed() -> bool {
    service_path().exists()
}

#[cfg(target_os = "macos")]
fn plist_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library/LaunchAgents/com.meow-tui.daemon.plist")
}

#[cfg(target_os = "macos")]
pub fn install_autostart(config_path: &Path, home: Option<&Path>) -> Result<()> {
    let exe = std::env::current_exe()?;
    let config = absolute(config_path)?;
    let mut args = vec![
        exe.display().to_string(),
        "daemon".to_string(),
        "--config".to_string(),
        config.display().to_string(),
    ];
    if let Some(home) = home {
        args.push("--dir".to_string());
        args.push(home.display().to_string());
    }
    let arg_xml = args
        .iter()
        .map(|arg| format!("        <string>{}</string>", xml_escape(arg)))
        .collect::<Vec<_>>()
        .join("\n");
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n    <key>Label</key><string>com.meow-tui.daemon</string>\n    <key>ProgramArguments</key>\n    <array>\n{arg_xml}\n    </array>\n    <key>RunAtLoad</key><true/>\n    <key>KeepAlive</key>\n    <dict><key>SuccessfulExit</key><false/></dict>\n</dict>\n</plist>\n"
    );
    let path = plist_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, plist)?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn remove_autostart() -> Result<bool> {
    let path = plist_path();
    let existed = path.exists();
    let target = format!("gui/{}", unsafe { libc::getuid() });
    let _ = Command::new("launchctl")
        .args(["bootout", target.as_str(), path.to_str().unwrap_or("")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = std::fs::remove_file(&path);
    Ok(existed)
}

#[cfg(target_os = "macos")]
pub fn autostart_installed() -> bool {
    plist_path().exists()
}

#[cfg(target_os = "macos")]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn install_autostart(_config_path: &Path, _home: Option<&Path>) -> Result<()> {
    bail!("当前平台不支持自动安装后台服务")
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn remove_autostart() -> Result<bool> {
    bail!("当前平台不支持自动安装后台服务")
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn autostart_installed() -> bool {
    false
}

/// Register the login autostart entry / user service and start the daemon.
pub fn install(config_path: &Path, home: Option<&Path>) -> Result<()> {
    install_autostart(config_path, home)?;
    println!("已注册登录自启动 / 用户服务");
    if let Err(error) = start(config_path, home) {
        println!("自启动已注册，但立即启动失败: {error:#}");
    }
    Ok(())
}

/// Stop the daemon and remove the login autostart entry / user service.
pub fn uninstall() -> Result<()> {
    let _ = stop();
    if remove_autostart()? {
        println!("已移除登录自启动 / 用户服务");
    } else {
        println!("未找到登录自启动 / 用户服务");
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_autostart_launches_detached_daemon() {
        let value = autostart_value(
            Path::new(r"C:\Program Files\meow-tui\meow-tui.exe"),
            Path::new(r"C:\Users\me\config's.yaml"),
            None,
        )
        .unwrap();
        assert_eq!(
            value,
            r#""C:\Program Files\meow-tui\meow-tui.exe" launch --config "C:\Users\me\config's.yaml""#
        );
        assert!(!value.to_ascii_lowercase().contains("wscript"));
        assert!(!value.to_ascii_lowercase().contains("powershell"));

        let with_home = autostart_value(
            Path::new(r"C:\meow-tui.exe"),
            Path::new(r"C:\config.yaml"),
            Some(Path::new(r"C:\data")),
        )
        .unwrap();
        assert!(with_home.ends_with(r#"--dir "C:\data""#));
    }

    fn listener(kind: &str, bound: bool) -> core::ListenerInfo {
        core::ListenerInfo {
            name: kind.into(),
            kind: kind.into(),
            listen: "127.0.0.1".into(),
            port: 7890,
            bound,
        }
    }

    #[test]
    fn daemon_health_requires_bound_listeners() {
        assert!(!listeners_ready(&[]));
        assert!(!listeners_ready(&[listener("mixed", false)]));
        assert!(listeners_ready(&[listener("mixed", true)]));
        assert!(listeners_ready(&[listener("http", true)]));
        assert!(!listeners_ready(&[
            listener("mixed", false),
            listener("http", true)
        ]));
        assert!(listeners_ready(&[
            listener("mixed", true),
            listener("http", false)
        ]));
    }
}
