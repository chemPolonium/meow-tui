pub mod log;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;

use anyhow::{anyhow, Context, Result};
use dashmap::DashMap;
use meow_api::log_stream::LogMessage;
use meow_api::routes::DnsServerHandle;
use meow_api::ApiServer;
use meow_config::proxy_provider::ProxyProvider;
use meow_config::raw::RawConfig;
use meow_config::rule_provider::RuleProvider;
use meow_config::{
    build_config, load_raw_config_with_hash, resource_cache_dir_for_config_path, ListenerSpec,
};
use meow_dns::DnsServer;
use meow_listener::{MixedListener, SnifferRuntime};
use meow_tunnel::Tunnel;
use parking_lot::RwLock;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tracing::{error, info, warn};

/// A listener as reported to the TUI header.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ListenerInfo {
    pub name: String,
    pub kind: String,
    pub listen: String,
    pub port: u16,
    pub bound: bool,
}

/// Everything the TUI needs to talk to the in-process kernel.
#[derive(Clone, Debug)]
pub struct KernelInfo {
    pub api_base: String,
    pub secret: Option<String>,
    pub listeners: Vec<ListenerInfo>,
}

/// Messages sent from the kernel thread to the TUI.
pub enum CoreEvent {
    Started(KernelInfo),
    Failed(String),
    Stopped,
}

/// Owns the kernel OS thread and its shutdown signal.
pub struct Kernel {
    stop: Option<watch::Sender<bool>>,
    thread: Option<JoinHandle<()>>,
}

impl Kernel {
    /// Ask the kernel runtime to stop, then wait for the thread to exit.
    ///
    /// This is a blocking call and is normally invoked from
    /// `tokio::task::spawn_blocking`.
    pub fn stop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(true);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Kernel {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(true);
        }
    }
}

/// Spawn the complete meow-rs stack (tunnel, listeners, DNS, REST API) on a
/// dedicated OS thread with its own tokio runtime.
///
/// Keeping it off the TUI runtime is what makes "restart kernel" possible:
/// dropping that runtime closes every listener and the API socket.
pub fn spawn_kernel(
    config_path: PathBuf,
    log_tx: broadcast::Sender<LogMessage>,
    events: Sender<CoreEvent>,
) -> Kernel {
    let (stop_tx, stop_rx) = watch::channel(false);
    let thread = std::thread::Builder::new()
        .name("meow-kernel".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("meow-kernel-worker")
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    let _ = events.send(CoreEvent::Failed(format!("创建内核运行时失败: {e}")));
                    return;
                }
            };

            let thread_events = events.clone();
            let started = runtime.block_on(async move {
                match start_kernel(&config_path, log_tx).await {
                    Ok(info) => {
                        let _ = thread_events.send(CoreEvent::Started(info));
                        wait_for_stop(stop_rx).await;
                    }
                    Err(e) => {
                        let _ = thread_events.send(CoreEvent::Failed(format!("{e:#}")));
                    }
                }
            });
            let _ = started;
            drop(runtime);
            let _ = events.send(CoreEvent::Stopped);
        })
        .expect("failed to spawn meow-kernel thread");

    Kernel {
        stop: Some(stop_tx),
        thread: Some(thread),
    }
}

async fn wait_for_stop(mut stop: watch::Receiver<bool>) {
    while !*stop.borrow() {
        if stop.changed().await.is_err() {
            break;
        }
    }
}

fn bind_socket_addr(listen: &str, port: u16) -> Result<SocketAddr> {
    let ip: IpAddr = listen
        .parse()
        .map_err(|e| anyhow!("无效的监听地址 '{listen}': {e}"))?;
    Ok(SocketAddr::new(ip, port))
}

fn listener_supported(spec: &ListenerSpec) -> bool {
    matches!(
        spec,
        ListenerSpec::Mixed | ListenerSpec::Http | ListenerSpec::Socks5
    )
}

async fn start_kernel(
    config_path: &Path,
    log_tx: broadcast::Sender<LogMessage>,
) -> Result<KernelInfo> {
    let config_path = config_path.to_path_buf();
    let config_str = config_path.to_string_lossy().to_string();
    info!("正在加载配置 {}", config_path.display());

    // Read the raw document first so process-wide options (routing mark,
    // interface, UA, concurrent dialing, keepalive) are installed before the
    // build's first socket is opened — the same ordering meow's own binary uses.
    let (raw, disk_hash) = load_raw_config_with_hash(&config_str)
        .await
        .with_context(|| format!("读取配置失败: {}", config_path.display()))?;
    let disk_baseline = Arc::new(meow_config::DiskConfigBaseline::from_loaded(
        raw.clone(),
        disk_hash,
    ));

    meow_common::set_routing_mark(raw.routing_mark);
    meow_common::set_global_interface_name(raw.interface_name.as_deref());
    meow_common::set_global_ua(meow_config::validate_global_ua(raw.global_ua.as_deref())?);
    meow_common::dial::set_tcp_concurrent(meow_config::effective_tcp_concurrent(
        raw.tcp_concurrent,
    ));
    meow_common::set_outbound_tcp_keepalive(meow_config::resolve_outbound_tcp_keepalive(&raw)?);

    let cache_dir = resource_cache_dir_for_config_path(&config_str);
    let config = build_config(raw, Some(cache_dir.as_path()))
        .await
        .context("构建 meow-rs 配置失败")?;
    // meow-rs downloads missing databases at build time only when a rule
    // references them. Keep the common GeoIP/ASN/GeoSite files present even
    // without such rules, and run the periodic refresh for the daemon's
    // lifetime.
    crate::geodata::spawn_auto_update(config_path.clone());

    info!(
        "配置加载完成: mode={:?}, listeners={}",
        config.general.mode,
        config.listeners.named.len()
    );
    if std::env::var_os("RUST_LOG").is_none() {
        if let Some(level) = config.raw.log_level.as_deref() {
            if let Err(e) = meow_api::log_stream::reload_log_level(level) {
                warn!("应用 log-level '{level}' 失败: {e}");
            }
        }
    }
    meow_proxy::health::set_unified_delay(config.raw.unified_delay.unwrap_or(false));

    // The DNS resolver becomes the process-wide host resolver used by proxy
    // adapters to resolve their servers. Mirrors meow-app's startup.
    if config.dns.enabled {
        meow_common::set_host_resolver(Arc::new(
            meow_dns::ResolverHostHook::new_with_proxy_resolver(
                Arc::clone(&config.dns.resolver),
                config.dns.proxy_resolver.clone(),
            ),
        ));
    } else {
        meow_common::clear_host_resolver();
    }

    let tunnel = Tunnel::new_with_slot(Arc::clone(&config.dns.resolver_slot));
    tunnel.set_selection_backing(Arc::clone(&config.selection));
    tunnel.set_mode(config.general.mode);
    tunnel.set_connection_notes(config.general.connection_notes);
    tunnel.set_tcp_idle_timeout(config.general.tcp_idle_timeout);
    tunnel.set_process_lookup_mode(config.general.find_process_mode);
    tunnel.set_dialer_registry(config.provider_dialer_registry.clone());
    tunnel.set_dns_outbound_cell(Arc::clone(&config.provider_dns_cell));
    tunnel.update_routing(
        config.proxies,
        config.rules,
        config.sub_rules,
        config.dialer_registry,
    );
    tunnel.spawn_background_tasks();

    tunnel.reconcile_health_checks(&meow_config::extract_health_check_specs(
        config.raw.proxy_groups.as_deref().unwrap_or(&[]),
    ));

    // Standalone DNS server (dns.listen).
    let dns_server_handle: Arc<RwLock<Option<DnsServerHandle>>> = Arc::new(RwLock::new(None));
    if let Some(listen_addr) = config.dns.listen_addr {
        let dns_server = DnsServer::new(Arc::clone(&config.dns.resolver), listen_addr);
        let resolver_slot = dns_server.resolver_slot();
        match dns_server.bind().await {
            Ok(bound) => {
                let socket = bound.socket_weak();
                let task = tokio::spawn(async move {
                    if let Err(e) = bound.run().await {
                        error!("DNS 服务停止: {e}");
                    }
                });
                *dns_server_handle.write() = Some(DnsServerHandle {
                    listen: listen_addr,
                    task,
                    resolver_slot,
                    socket: Some(socket),
                });
                info!("DNS 服务监听 {listen_addr}");
            }
            Err(e) => {
                warn!(
                    "DNS 服务绑定 {listen_addr} 失败: {e}；内核继续运行，可在 DNS 页修改监听地址后按 R 重启"
                );
            }
        }
    }

    // Shared sniffer runtime used by all inbound mixed/http/socks listeners.
    let sniffer_runtime = Arc::new(SnifferRuntime::new(config.sniffer));
    let auth = Arc::clone(&config.auth);

    // Bind shorthand/named listeners. This build serves mixed/http/socks5
    // inbounds; other types are reported as skipped instead of killing the TUI.
    let mut named_listeners = config.listeners.named.clone();
    let mut listener_info = Vec::with_capacity(named_listeners.len());
    for nl in &mut named_listeners {
        let kind = nl.spec.type_name().to_string();
        if !listener_supported(&nl.spec) {
            warn!(
                "监听 '{}' 的类型 {} 未包含在此构建中，已跳过",
                nl.name, kind
            );
            listener_info.push(ListenerInfo {
                name: nl.name.clone(),
                kind,
                listen: nl.listen.clone(),
                port: nl.port,
                bound: false,
            });
            continue;
        }

        let addr = match bind_socket_addr(&nl.listen, nl.port) {
            Ok(addr) => addr,
            Err(e) => {
                warn!("监听 '{}' 地址无效: {e}", nl.name);
                listener_info.push(ListenerInfo {
                    name: nl.name.clone(),
                    kind,
                    listen: nl.listen.clone(),
                    port: nl.port,
                    bound: false,
                });
                continue;
            }
        };

        match TcpListener::bind(addr).await {
            Ok(socket) => {
                let bound = socket.local_addr().unwrap_or(addr);
                nl.port = bound.port();
                let listener = MixedListener::new(tunnel.clone(), bound, nl.name.clone())
                    .with_sniffer(Arc::clone(&sniffer_runtime))
                    .with_auth(Arc::clone(&auth))
                    .with_lan_acl(Arc::clone(&config.listeners.lan_acl))
                    .with_max_connections(nl.max_connections)
                    .with_tcp_keepalive(config.listeners.tcp_keepalive)
                    .with_route_override(nl.route_override.clone())
                    .with_routing_mark(nl.routing_mark);
                tokio::spawn(async move {
                    if let Err(e) = listener.run_on(socket).await {
                        error!("监听 {bound} 停止: {e}");
                    }
                });
                info!("监听 {kind} 已启动: {bound}");
                listener_info.push(ListenerInfo {
                    name: nl.name.clone(),
                    kind,
                    listen: bound.ip().to_string(),
                    port: bound.port(),
                    bound: true,
                });
            }
            Err(e) => {
                warn!("监听 '{}' 绑定 {addr} 失败: {e}", nl.name);
                listener_info.push(ListenerInfo {
                    name: nl.name.clone(),
                    kind,
                    listen: nl.listen.clone(),
                    port: nl.port,
                    bound: false,
                });
            }
        }
    }

    let proxy_providers: Arc<DashMap<String, Arc<ProxyProvider>>> = {
        let map = DashMap::new();
        for (name, provider) in config.proxy_providers {
            map.insert(name, provider);
        }
        Arc::new(map)
    };
    let rule_providers: Arc<RwLock<HashMap<String, Arc<RuleProvider>>>> =
        Arc::new(RwLock::new(config.rule_providers));

    let rule_provider_refresh =
        Arc::new(meow_config::rule_provider_refresh::RefreshSupervisor::default());
    let proxy_provider_refresh =
        Arc::new(meow_config::proxy_provider_refresh::ProxyProviderRefreshSupervisor::default());

    rule_provider_refresh.reconcile(&rule_providers);
    proxy_provider_refresh.reconcile(&proxy_providers, config.raw.proxy_providers.as_ref());
    meow_config::proxy_provider::spawn_deferred_initial_fetches(&proxy_providers);

    let raw_config: Arc<RwLock<RawConfig>> = Arc::new(RwLock::new(config.raw.clone()));

    // Bind the REST controller used by the TUI. If the configured address is
    // occupied we fall back to an ephemeral loopback port rather than failing
    // the whole kernel.
    let desired = config.api.external_controller;
    let mut bind_addr = desired.unwrap_or_else(|| SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 0));
    let api_listener = match TcpListener::bind(bind_addr).await {
        Ok(listener) => listener,
        Err(e) => {
            if desired.is_some() {
                warn!("external-controller {bind_addr} 绑定失败 ({e})，改用随机本地端口");
                bind_addr = SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 0);
            }
            TcpListener::bind(bind_addr)
                .await
                .with_context(|| format!("绑定 REST API {bind_addr} 失败"))?
        }
    };
    let actual = api_listener.local_addr()?;
    let display_addr = if actual.ip().is_unspecified() {
        let loopback = if actual.is_ipv4() {
            IpAddr::from([127, 0, 0, 1])
        } else {
            IpAddr::from(std::net::Ipv6Addr::LOCALHOST)
        };
        SocketAddr::new(loopback, actual.port())
    } else {
        actual
    };
    let api_base = format!("http://{display_addr}");
    let secret = config
        .api
        .secret
        .clone()
        .filter(|secret| !secret.is_empty());

    let api_server = ApiServer::new(
        tunnel.clone(),
        Some(actual),
        secret.clone(),
        config.api.cors.clone(),
        Some(config_str.clone()),
        Arc::clone(&raw_config),
        disk_baseline,
        log_tx,
        Arc::clone(&proxy_providers),
        Arc::clone(&rule_providers),
        Arc::clone(&rule_provider_refresh),
        Arc::clone(&proxy_provider_refresh),
        named_listeners.clone(),
        config.api.external_ui.as_deref(),
        config.api.external_ui_name.as_deref(),
        Arc::clone(&dns_server_handle),
        config.provider_dialer_registry.clone(),
        None,
        config.listeners.lan_acl_slot.clone(),
    );
    tokio::spawn(async move {
        if let Err(e) = api_server.run_on(api_listener).await {
            error!("REST API 停止: {e}");
        }
    });
    info!("REST API 监听 {api_base}");

    Ok(KernelInfo {
        api_base,
        secret,
        listeners: listener_info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use base64::Engine as _;
    use serde_json::{json, Value};

    const TEST_CONFIG: &str = r#"
mode: rule
log-level: info
mixed-port: 0
external-controller: 127.0.0.1:0
allow-lan: false
bind-address: 0.0.0.0
dns:
  enable: false
proxies: []
proxy-groups:
  - name: Proxy
    type: select
    proxies: [DIRECT]
rules:
  - MATCH,Proxy
"#;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn embedded_kernel_api_smoke() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.yaml");
        std::fs::write(&config_path, TEST_CONFIG).unwrap();

        let (log_tx, _) = broadcast::channel(32);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut kernel = spawn_kernel(config_path.clone(), log_tx, tx);

        let info = loop {
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(CoreEvent::Started(info)) => break info,
                Ok(CoreEvent::Failed(message)) => panic!("kernel failed: {message}"),
                Ok(CoreEvent::Stopped) => panic!("kernel stopped during startup"),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(e) => panic!("kernel event channel: {e}"),
            }
        };

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let get = |path: &str| {
            let http = http.clone();
            let path = path.to_string();
            let url = format!("{}{path}", info.api_base);
            async move {
                let response = http.get(url).send().await.unwrap();
                assert!(
                    response.status().is_success(),
                    "GET {path}: {}",
                    response.status()
                );
                response.json::<Value>().await.unwrap()
            }
        };

        let configs = get("/configs").await;
        assert_eq!(configs["mode"], "rule");

        let append = http
            .post(format!("{}/rules/append", info.api_base))
            .json(&json!({"rule": "DOMAIN-SUFFIX,example.test,DIRECT"}))
            .send()
            .await
            .unwrap();
        assert_eq!(append.status().as_u16(), 204);
        let rules = get("/rules").await;
        assert!(rules["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["payload"] == "example.test"));

        let create = http
            .post(format!("{}/api/proxy-groups", info.api_base))
            .json(&json!({
                "name": "TestGroup",
                "type": "select",
                "proxies": ["DIRECT"],
            }))
            .send()
            .await
            .unwrap();
        assert!(create.status().is_success());
        let groups = http
            .get(format!("{}/api/proxy-groups", info.api_base))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(groups
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["name"] == "TestGroup"));

        let delete = http
            .delete(format!("{}/api/proxy-groups/TestGroup", info.api_base))
            .send()
            .await
            .unwrap();
        assert!(delete.status().is_success());

        let connections = get("/connections").await;
        assert!(connections["connections"].is_array());

        for path in ["/cache/dns/flush", "/cache/fakeip/flush"] {
            let response = http
                .post(format!("{}{path}", info.api_base))
                .send()
                .await
                .unwrap();
            assert!(
                response.status().is_success(),
                "POST {path}: {}",
                response.status()
            );
        }

        let yaml = std::fs::read_to_string(&config_path)
            .unwrap()
            .replace("log-level: info", "log-level: debug");
        let payload = base64::engine::general_purpose::STANDARD.encode(yaml.as_bytes());
        let put = http
            .put(format!("{}/configs?force=true", info.api_base))
            .json(&json!({ "payload": payload }))
            .send()
            .await
            .unwrap();
        assert!(put.status().is_success(), "PUT /configs: {}", put.status());
        let configs = get("/configs").await;
        assert_eq!(configs["log-level"], "debug");

        // Exercise the same YAML mutation path the DNS form uses.
        let mut yaml_value: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        let mut dns = crate::form::dns_form(&yaml_value);
        dns.fields
            .iter_mut()
            .find(|field| field.key == "nameserver")
            .unwrap()
            .value = "1.1.1.1, 8.8.8.8".to_string();
        crate::form::apply_dns(&mut yaml_value, &dns).unwrap();
        let text = serde_yaml::to_string(&yaml_value).unwrap();
        let payload = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        let put = http
            .put(format!("{}/configs", info.api_base))
            .json(&json!({ "payload": payload }))
            .send()
            .await
            .unwrap();
        assert!(put.status().is_success(), "PUT DNS: {}", put.status());
        let save = http
            .post(format!("{}/api/config/save", info.api_base))
            .send()
            .await
            .unwrap();
        assert!(save.status().is_success(), "save config: {}", save.status());
        let saved = std::fs::read_to_string(&config_path).unwrap();
        assert!(saved.contains("1.1.1.1"));

        // A local HTTP subscription: add it through the normal API, then
        // exercise the per-subscription proxy TLS override.
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let subscription_body = "proxies:\n  - name: test-node\n    type: vless\n    server: 127.0.0.1\n    port: 1\n    uuid: 00000000-0000-0000-0000-000000000000\n    tls: false\nproxy-groups:\n  - name: TestProxy\n    type: select\n    proxies: [test-node, DIRECT]\nrules:\n  - MATCH,TestProxy\n";
            let body = subscription_body.to_string();
            tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let mut request = [0u8; 1024];
                    let _ = socket.read(&mut request).await;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/yaml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });

            let client = crate::api::MeowClient::new(info.api_base.clone(), None).unwrap();
            let probe_url = format!("http://{address}/generate_204");
            let delays = client
                .group_delay("Proxy", &probe_url, 2_000)
                .await
                .unwrap();
            assert!(delays.contains_key("DIRECT"), "{delays:?}");
            let delay = client
                .proxy_delay("DIRECT", &probe_url, 2_000)
                .await
                .unwrap();
            assert!(delay <= 2_000);

            client
                .add_subscription(&crate::api::AddSubscription {
                    name: "test-sub".to_string(),
                    url: format!("http://{address}/sub"),
                    interval: Some(3600),
                    proxy: None,
                })
                .await
                .unwrap();
            let subscriptions = client.subscriptions().await.unwrap();
            let added = subscriptions
                .iter()
                .find(|sub| sub.name == "test-sub")
                .unwrap();
            assert_eq!(added.proxy_count, 1, "{subscriptions:?}");

            let tls_of = |path: &std::path::Path| {
                let raw =
                    meow_config::parse_raw_yaml(&std::fs::read_to_string(path).unwrap()).unwrap();
                let proxy = raw
                    .proxies
                    .as_ref()
                    .unwrap()
                    .iter()
                    .find(|proxy| {
                        proxy.get("name").and_then(serde_json::Value::as_str) == Some("test-node")
                    })
                    .cloned()
                    .unwrap();
                (
                    proxy.get("tls").and_then(serde_json::Value::as_bool),
                    proxy
                        .get("skip-cert-verify")
                        .and_then(serde_json::Value::as_bool),
                )
            };
            assert_eq!(tls_of(&config_path), (Some(false), None));

            crate::api::subscription::set_subscription_tls(
                &client,
                &config_path,
                "test-sub",
                crate::api::subscription::ProxyTlsMode::On,
                crate::api::subscription::CertVerifyMode::Skip,
            )
            .await
            .unwrap();
            assert_eq!(tls_of(&config_path), (Some(true), Some(true)));

            // A refresh restores the remote values; the TUI re-applies the
            // overrides on its refresh path.
            client.refresh_subscription("test-sub").await.unwrap();
            assert_eq!(tls_of(&config_path), (Some(false), None));
            crate::api::subscription::set_subscription_tls(
                &client,
                &config_path,
                "test-sub",
                crate::api::subscription::ProxyTlsMode::On,
                crate::api::subscription::CertVerifyMode::Skip,
            )
            .await
            .unwrap();
            assert_eq!(tls_of(&config_path), (Some(true), Some(true)));

            crate::api::subscription::set_subscription_tls(
                &client,
                &config_path,
                "test-sub",
                crate::api::subscription::ProxyTlsMode::Off,
                crate::api::subscription::CertVerifyMode::Verify,
            )
            .await
            .unwrap();
            assert_eq!(tls_of(&config_path), (Some(false), Some(false)));
        }

        kernel.stop();

        // Restarting in-process is what the TUI's `R` key does. Make sure the
        // second generation can bind, rebuild, and serve again.
        let (log_tx, _) = broadcast::channel(32);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut kernel = spawn_kernel(config_path, log_tx, tx);
        let info = loop {
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(CoreEvent::Started(info)) => break info,
                Ok(CoreEvent::Failed(message)) => panic!("restart failed: {message}"),
                Ok(CoreEvent::Stopped) => panic!("restart stopped during startup"),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(e) => panic!("restart event channel: {e}"),
            }
        };
        let version = reqwest::get(format!("{}/version", info.api_base))
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(version.get("version").is_some());
        kernel.stop();
    }
}
