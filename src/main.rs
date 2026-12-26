mod api;
mod app;
mod core;
mod daemon;
mod form;
mod geodata;
mod rule_files;
mod ui;

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use tokio::sync::broadcast;

use crate::app::{init_logging, App};
use crate::core::log::new_store;

const DEFAULT_CONFIG: &str = r#"# meow-tui default configuration
# The meow-rs kernel is embedded in this process. This file is also written
# back by the REST API when you edit settings from the TUI.

mode: rule
log-level: info
mixed-port: 7890
external-controller: 127.0.0.1:9090
allow-lan: false
bind-address: 0.0.0.0
ipv6: false
tcp-concurrent: true
unified-delay: true

profile:
  store-selected: true

# GeoIP / ASN / GeoSite databases are kept under %APPDATA%\meow-tui.
# Missing files are downloaded on first start; auto-update uses the
# interval below (hours).
geodata:
  auto-update: true
  auto-update-interval: 24

proxies: []

proxy-groups: []

rules:
  - DOMAIN-SUFFIX,local,DIRECT
  - IP-CIDR,127.0.0.0/8,DIRECT,no-resolve
  - IP-CIDR,192.168.0.0/16,DIRECT,no-resolve
  - IP-CIDR,10.0.0.0/8,DIRECT,no-resolve
  - IP-CIDR,172.16.0.0/12,DIRECT,no-resolve
  - MATCH,DIRECT

dns:
  enable: true
  listen: 127.0.0.1:1053
  enhanced-mode: fake-ip
  nameserver:
    - 223.5.5.5
    - 119.29.29.29
  fallback:
    - 8.8.8.8
    - 1.1.1.1
  default-nameserver:
    - 223.5.5.5
    - 119.29.29.29
  fake-ip-filter:
    - '*.lan'
    - '*.local'
    - localhost.ptlogin2.qq.com

sniffer:
  enable: true
  timeout: 100
  parse-pure-ip: true
  override-destination: true
  sniff:
    TLS:
      ports: [443, 8443]
    HTTP:
      ports: [80, 8080]
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliCommand {
    Daemon,
    Start,
    Restart,
    Launch,
    Stop,
    Status,
    Install,
    Uninstall,
    GeoStatus,
    GeoUpdate,
}

struct Cli {
    config: PathBuf,
    dir: Option<PathBuf>,
    test: bool,
    check_kernel: bool,
    command: Option<CliCommand>,
}

/// Per-user application directory.
///
/// On Windows this is `%APPDATA%\meow-tui`; on Linux/macOS it follows the
/// platform convention (`$XDG_CONFIG_HOME/meow-tui` / Application Support).
pub(crate) fn app_dir() -> PathBuf {
    dirs::config_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .join("meow-tui")
}

impl Cli {
    fn parse() -> Result<Option<Self>> {
        let mut args = std::env::args().skip(1);
        let mut config: Option<PathBuf> = None;
        let mut dir = None;
        let mut test = false;
        let mut check_kernel = false;
        let mut command = None;

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "daemon" => command = Some(CliCommand::Daemon),
                "start" => command = Some(CliCommand::Start),
                "restart" => command = Some(CliCommand::Restart),
                "launch" => command = Some(CliCommand::Launch),
                "stop" => command = Some(CliCommand::Stop),
                "status" => command = Some(CliCommand::Status),
                "install" => command = Some(CliCommand::Install),
                "uninstall" => command = Some(CliCommand::Uninstall),
                "geo" => {
                    let sub = args
                        .next()
                        .ok_or_else(|| anyhow!("geo 需要 status 或 update 参数"))?;
                    command = Some(match sub.as_str() {
                        "status" => CliCommand::GeoStatus,
                        "update" => CliCommand::GeoUpdate,
                        other => return Err(anyhow!("未知 geo 子命令: {other}")),
                    });
                }
                "-h" | "--help" => {
                    print_help();
                    return Ok(None);
                }
                "-V" | "--version" => {
                    println!("meow-tui {}", env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                "-f" | "--config" => {
                    let value = args
                        .next()
                        .ok_or_else(|| anyhow!("{arg} 需要一个路径参数"))?;
                    config = Some(PathBuf::from(value));
                }
                "-d" | "--dir" | "--directory" => {
                    let value = args
                        .next()
                        .ok_or_else(|| anyhow!("{arg} 需要一个目录参数"))?;
                    dir = Some(PathBuf::from(value));
                }
                "-t" | "--test" => test = true,
                "--check-kernel" => check_kernel = true,
                other => {
                    if let Some(value) = other.strip_prefix("--config=") {
                        config = Some(PathBuf::from(value));
                    } else if let Some(value) = other.strip_prefix("--dir=") {
                        dir = Some(PathBuf::from(value));
                    } else {
                        return Err(anyhow!("未知参数: {other}（使用 --help 查看用法）"));
                    }
                }
            }
        }

        let config = match (config, &dir) {
            // Explicit relative config + explicit directory: keep the
            // historical behaviour of resolving it under that directory.
            (Some(config), Some(dir)) if config.is_relative() => dir.join(config),
            (Some(config), _) => config,
            // `--dir` is an explicit override for the whole data/config home.
            (None, Some(dir)) => dir.join("config.yaml"),
            // Default: %APPDATA%\meow-tui\config.yaml on Windows.
            (None, None) => app_dir().join("config.yaml"),
        };

        Ok(Some(Self {
            config,
            dir,
            test,
            check_kernel,
            command,
        }))
    }
}

fn print_help() {
    println!(
        "meow-tui {} — ratatui TUI with the meow-rs kernel embedded\n\n\
用法:\n  meow-tui [选项]             打开 TUI（若后台内核已运行则自动连接）\n  meow-tui start              启动后台内核\n  meow-tui restart            重启后台内核（未运行则启动；保留原配置目录）\n  meow-tui launch             静默拉起后台内核后立即退出（登录自启动使用）\n  meow-tui stop               停止后台内核\n  meow-tui status             查看后台内核状态\n  meow-tui daemon             前台运行无界面内核（供服务管理器使用）\n  meow-tui install            注册登录自启动 / 用户服务\n  meow-tui uninstall          移除自启动 / 用户服务\n  meow-tui geo status         查看 GeoIP / ASN / GeoSite 数据库状态\n  meow-tui geo update         立即下载 / 更新数据库\n\n\
选项:\n  -f, --config <路径>   配置文件路径 (默认: %APPDATA%\\meow-tui\\config.yaml)\n  -d, --dir <目录>      meow 数据/配置目录（geodata、缓存、默认配置）\n  -t, --test            只校验配置并退出\n      --check-kernel    启动内嵌内核、打印监听信息后退出（诊断用）\n  -h, --help            显示帮助\n  -V, --version         显示版本\n\n\
快捷键:\n  Tab 切换页面 · r 刷新 · R 重启内核（后台模式会重启后台进程）· ? 帮助 · q 退出\n",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() -> Result<()> {
    let Some(cli) = Cli::parse()? else {
        return Ok(());
    };

    if let Some(dir) = &cli.dir {
        std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
        meow_common::set_home_dir(dir.clone());
    } else {
        let home = app_dir();
        std::fs::create_dir_all(&home)
            .with_context(|| format!("创建配置目录失败: {}", home.display()))?;
        meow_common::set_home_dir(home);
    }

    if !matches!(
        cli.command,
        Some(CliCommand::Stop | CliCommand::Status | CliCommand::Uninstall)
    ) {
        ensure_config(&cli.config)?;
    }

    match cli.command {
        Some(CliCommand::Daemon) => return daemon::run(cli.config, cli.dir),
        Some(CliCommand::Start) => {
            return daemon::start(&cli.config, cli.dir.as_deref());
        }
        Some(CliCommand::Restart) => {
            return daemon::restart(&cli.config, cli.dir.as_deref());
        }
        Some(CliCommand::Launch) => {
            return daemon::launch(&cli.config, cli.dir.as_deref());
        }
        Some(CliCommand::Stop) => return daemon::stop(),
        Some(CliCommand::Status) => return daemon::status(),
        Some(CliCommand::Install) => {
            return daemon::install(&cli.config, cli.dir.as_deref());
        }
        Some(CliCommand::Uninstall) => return daemon::uninstall(),
        Some(CliCommand::GeoStatus) => return geodata::print_status(&cli.config),
        Some(CliCommand::GeoUpdate) => return geodata::update_cli(&cli.config),
        None => {}
    }

    if cli.test {
        return test_config(&cli.config);
    }

    let main_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        // A panic inside the kernel thread must not tear down the still-live
        // TUI's alternate screen. Only restore the terminal for the thread
        // that owns it.
        if std::thread::current().id() == main_thread {
            let _ = crossterm::terminal::disable_raw_mode();
            let _ = crossterm::execute!(
                std::io::stdout(),
                crossterm::terminal::LeaveAlternateScreen,
                crossterm::event::DisableMouseCapture,
                crossterm::event::DisableBracketedPaste,
                crossterm::cursor::Show
            );
        }
        eprintln!("meow-tui panicked: {info}");
    }));

    let log_store = new_store();
    let (log_tx, _) = broadcast::channel(2_048);
    init_logging(
        log_store.clone(),
        log_tx.clone(),
        config_log_level(&cli.config),
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("meow-tui")
        .build()
        .context("创建 TUI 运行时失败")?;

    if cli.check_kernel {
        return check_kernel(cli.config, log_tx);
    }

    runtime.block_on(async move {
        let app = App::new(cli.config, cli.dir, log_store, log_tx);
        app.run().await
    })
}

fn check_kernel(
    config: PathBuf,
    log_tx: broadcast::Sender<meow_api::log_stream::LogMessage>,
) -> Result<()> {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use crate::core::{spawn_kernel, CoreEvent};

    let (tx, rx) = mpsc::channel();
    let mut kernel = spawn_kernel(config, log_tx, tx);
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(CoreEvent::Started(info)) => {
                println!("内核启动成功");
                println!("  API: {}", info.api_base);
                for listener in &info.listeners {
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
                for path in [
                    "/version",
                    "/configs",
                    "/api/subscriptions",
                    "/rules",
                    "/connections",
                ] {
                    match http_probe(&info.api_base, path, info.secret.as_deref()) {
                        Ok((status, body)) => println!(
                            "  {path:<20} HTTP {status}  {}",
                            body.chars().take(100).collect::<String>()
                        ),
                        Err(e) => println!("  {path:<20} 请求失败: {e:#}"),
                    }
                }
                kernel.stop();
                return Ok(());
            }
            Ok(CoreEvent::Failed(message)) => {
                kernel.stop();
                return Err(anyhow!("内核启动失败: {message}"));
            }
            Ok(CoreEvent::Stopped) => {
                kernel.stop();
                return Err(anyhow!("内核在启动前停止"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                kernel.stop();
                return Err(anyhow!("内核启动超时"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                kernel.stop();
                return Err(anyhow!("内核线程提前退出"));
            }
        }
    }
}

fn config_log_level(path: &Path) -> tracing_subscriber::filter::LevelFilter {
    use tracing_subscriber::filter::LevelFilter;

    let Ok(text) = std::fs::read_to_string(path) else {
        return LevelFilter::INFO;
    };
    let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
        return LevelFilter::INFO;
    };
    match value.get("log-level").and_then(serde_yaml::Value::as_str) {
        Some("debug") => LevelFilter::DEBUG,
        Some("warning") | Some("warn") => LevelFilter::WARN,
        Some("error") => LevelFilter::ERROR,
        Some("silent") | Some("off") => LevelFilter::OFF,
        _ => LevelFilter::INFO,
    }
}

fn http_probe(base: &str, path: &str, secret: Option<&str>) -> Result<(u16, String)> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    let authority = base
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("不支持的 API 地址: {base}"))?;
    let mut stream =
        TcpStream::connect(authority).with_context(|| format!("连接 {authority} 失败"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let auth = secret
        .map(|secret| format!("Authorization: Bearer {secret}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\n{auth}Connection: close\r\nAccept: application/json\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.trim().to_string())
        .unwrap_or_default();
    Ok((status, body))
}

fn ensure_config(path: &Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
    }
    std::fs::write(path, DEFAULT_CONFIG)
        .with_context(|| format!("写入默认配置失败: {}", path.display()))?;
    println!("已创建默认配置: {}", path.display());
    Ok(())
}

fn test_config(path: &Path) -> Result<()> {
    meow_config::set_offline_validate(true);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        meow_config::load_config(&path.to_string_lossy())
            .await
            .with_context(|| format!("配置校验失败: {}", path.display()))?;
        println!("配置校验通过: {}", path.display());
        Ok::<(), anyhow::Error>(())
    })
}
