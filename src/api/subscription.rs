//! Per-subscription proxy-connection TLS override.
//!
//! Subscription payloads normally carry a `tls:` flag on each proxy. The TUI
//! can follow that flag, or override it for every proxy the subscription
//! contributed. Overrides are written into the raw proxy definitions before
//! `PUT /configs`, so meow-rs builds the adapters with the requested transport.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use meow_config::raw::{RawConfig, RawSubscription, UnknownYamlValue};
use serde_json::Value;

use super::MeowClient;

pub const PROXY_TLS_KEY: &str = "x-meow-tui-proxy-tls";
pub const CERT_VERIFY_KEY: &str = "x-meow-tui-cert-verify";

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProxyTlsMode {
    /// Use each proxy node's own `tls:` field from the subscription payload.
    #[default]
    Follow,
    /// Force `tls: true` for proxies that support a top-level TLS switch.
    On,
    /// Force `tls: false` for proxies that support a top-level TLS switch.
    Off,
}

impl ProxyTlsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ProxyTlsMode::Follow => "follow",
            ProxyTlsMode::On => "on",
            ProxyTlsMode::Off => "off",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProxyTlsMode::Follow => "跟随",
            ProxyTlsMode::On => "开启",
            ProxyTlsMode::Off => "关闭",
        }
    }

    pub fn from_field(value: &str) -> Self {
        match value {
            "开启" | "on" => ProxyTlsMode::On,
            "关闭" | "off" => ProxyTlsMode::Off,
            _ => ProxyTlsMode::Follow,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CertVerifyMode {
    /// Use each proxy node's own `skip-cert-verify:` field.
    #[default]
    Follow,
    /// Force certificate verification.
    Verify,
    /// Skip certificate verification.
    Skip,
}

impl CertVerifyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CertVerifyMode::Follow => "follow",
            CertVerifyMode::Verify => "verify",
            CertVerifyMode::Skip => "skip",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CertVerifyMode::Follow => "跟随",
            CertVerifyMode::Verify => "校验",
            CertVerifyMode::Skip => "跳过",
        }
    }

    pub fn from_field(value: &str) -> Self {
        match value {
            "校验" | "verify" => CertVerifyMode::Verify,
            "跳过" | "skip" => CertVerifyMode::Skip,
            _ => CertVerifyMode::Follow,
        }
    }
}

pub fn mode_from_subscription(sub: &RawSubscription) -> ProxyTlsMode {
    match sub
        .extra
        .get(PROXY_TLS_KEY)
        .and_then(|value| value.0.as_str())
    {
        Some("on") => ProxyTlsMode::On,
        Some("off") => ProxyTlsMode::Off,
        _ => ProxyTlsMode::Follow,
    }
}

fn cert_mode_from_subscription(sub: &RawSubscription) -> CertVerifyMode {
    match sub
        .extra
        .get(CERT_VERIFY_KEY)
        .and_then(|value| value.0.as_str())
    {
        Some("verify") => CertVerifyMode::Verify,
        Some("skip") => CertVerifyMode::Skip,
        _ => CertVerifyMode::Follow,
    }
}

fn set_mode_extra(sub: &mut RawSubscription, mode: ProxyTlsMode) {
    if mode == ProxyTlsMode::Follow {
        sub.extra.remove(PROXY_TLS_KEY);
    } else {
        sub.extra.insert(
            PROXY_TLS_KEY.to_string(),
            UnknownYamlValue(Value::String(mode.as_str().to_string())),
        );
    }
}

fn set_cert_extra(sub: &mut RawSubscription, mode: CertVerifyMode) {
    if mode == CertVerifyMode::Follow {
        sub.extra.remove(CERT_VERIFY_KEY);
    } else {
        sub.extra.insert(
            CERT_VERIFY_KEY.to_string(),
            UnknownYamlValue(Value::String(mode.as_str().to_string())),
        );
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubscriptionMeta {
    pub proxy_tls: ProxyTlsMode,
    pub cert_verify: CertVerifyMode,
}

/// Snapshot the TLS controls of every configured subscription.
pub fn subscription_meta(raw: &RawConfig) -> BTreeMap<String, SubscriptionMeta> {
    raw.subscriptions
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|sub| {
            (
                sub.name.clone(),
                SubscriptionMeta {
                    proxy_tls: mode_from_subscription(sub),
                    cert_verify: cert_mode_from_subscription(sub),
                },
            )
        })
        .collect()
}

/// Protocols with a top-level `tls:` boolean that meow-rs honors. Protocols
/// that are TLS-only (trojan/anytls/hysteria2) and protocols without a TLS
/// layer (ss/snell) are left untouched.
fn supports_tls_toggle(proxy_type: &str) -> bool {
    matches!(proxy_type, "http" | "socks5" | "vless" | "vmess")
}

fn supports_cert_toggle(proxy_type: &str) -> bool {
    matches!(
        proxy_type,
        "http" | "socks5" | "vless" | "vmess" | "trojan" | "anytls" | "hysteria2"
    )
}

fn apply_tls_overrides(
    raw: &mut RawConfig,
    name: &str,
    proxy_tls: ProxyTlsMode,
    cert_verify: CertVerifyMode,
) {
    if proxy_tls == ProxyTlsMode::Follow && cert_verify == CertVerifyMode::Follow {
        return;
    }
    let Some(subscription) = raw
        .subscriptions
        .as_deref()
        .and_then(|subscriptions| subscriptions.iter().find(|sub| sub.name == name))
    else {
        return;
    };
    let names: HashSet<String> = subscription.applied_proxies.iter().cloned().collect();
    let Some(proxies) = raw.proxies.as_mut() else {
        return;
    };
    for proxy in proxies {
        let Some(proxy_name) = proxy.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !names.contains(proxy_name) {
            continue;
        }
        let proxy_type = proxy
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();

        if proxy_tls != ProxyTlsMode::Follow && supports_tls_toggle(&proxy_type) {
            proxy.insert(
                "tls".to_string(),
                Value::Bool(proxy_tls == ProxyTlsMode::On),
            );
        }
        if cert_verify != CertVerifyMode::Follow && supports_cert_toggle(&proxy_type) {
            proxy.insert(
                "skip-cert-verify".to_string(),
                Value::Bool(cert_verify == CertVerifyMode::Skip),
            );
        }
    }
}

async fn load_raw(client: &MeowClient, config_path: &Path) -> Result<RawConfig> {
    // Flush live changes so the candidate is not built on an older file.
    client.save_config().await.context("保存当前运行配置失败")?;
    let text = tokio::fs::read_to_string(config_path)
        .await
        .with_context(|| format!("读取配置失败: {}", config_path.display()))?;
    meow_config::parse_raw_yaml(&text).context("解析当前配置失败")
}

async fn apply_raw(client: &MeowClient, raw: &RawConfig) -> Result<()> {
    // Send the candidate as a `PUT /configs` payload instead of a scratch file
    // path. meow 0.31 restricts `path` to its safe roots (home / `SAFE_PATHS`)
    // and only exempts the startup config itself, so a sibling scratch file was
    // rejected whenever the config lived outside the meow home. The kernel still
    // resolves relative resources against its startup config path, so payload
    // and path builds are equivalent here.
    let yaml = serde_yaml::to_string(raw).context("序列化订阅配置失败")?;
    client
        .put_config_yaml(&yaml)
        .await
        .context("内核拒绝订阅配置")?;
    client.save_config().await.context("保存订阅配置失败")?;
    Ok(())
}

/// Set (or clear) the proxy TLS override for one subscription.
///
/// The subscription URL is unchanged, so meow's `PUT /configs` inherits the
/// live `applied-*` contribution sets. Switching back to `Follow` only removes
/// the override marker; callers normally refresh the subscription afterwards
/// so the remote `tls:` values are restored.
pub async fn set_subscription_tls(
    client: &MeowClient,
    config_path: &Path,
    name: &str,
    proxy_tls: ProxyTlsMode,
    cert_verify: CertVerifyMode,
) -> Result<()> {
    let mut raw = load_raw(client, config_path).await?;
    let subscription = raw
        .subscriptions
        .as_mut()
        .and_then(|subscriptions| subscriptions.iter_mut().find(|sub| sub.name == name))
        .ok_or_else(|| anyhow!("订阅不存在: {name}"))?;
    set_mode_extra(subscription, proxy_tls);
    set_cert_extra(subscription, cert_verify);
    apply_tls_overrides(&mut raw, name, proxy_tls, cert_verify);
    apply_raw(client, &raw).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_values_map_to_modes() {
        assert_eq!(ProxyTlsMode::from_field("开启"), ProxyTlsMode::On);
        assert_eq!(ProxyTlsMode::from_field("关闭"), ProxyTlsMode::Off);
        assert_eq!(ProxyTlsMode::from_field("跟随"), ProxyTlsMode::Follow);
        assert_eq!(CertVerifyMode::from_field("跳过"), CertVerifyMode::Skip);
        assert_eq!(CertVerifyMode::from_field("校验"), CertVerifyMode::Verify);
        assert_eq!(CertVerifyMode::from_field("跟随"), CertVerifyMode::Follow);
    }

    #[test]
    fn mode_roundtrips_through_subscription_extra() {
        let mut raw = meow_config::parse_raw_yaml(
            "subscriptions:\n  - name: demo\n    url: https://example.com/sub\n",
        )
        .unwrap();
        {
            let sub = raw.subscriptions.as_mut().unwrap().get_mut(0).unwrap();
            assert_eq!(mode_from_subscription(sub), ProxyTlsMode::Follow);
            assert_eq!(cert_mode_from_subscription(sub), CertVerifyMode::Follow);
            set_mode_extra(sub, ProxyTlsMode::On);
            set_cert_extra(sub, CertVerifyMode::Skip);
            assert_eq!(mode_from_subscription(sub), ProxyTlsMode::On);
            assert_eq!(cert_mode_from_subscription(sub), CertVerifyMode::Skip);
        }
        let meta = subscription_meta(&raw);
        assert_eq!(meta.get("demo").unwrap().proxy_tls, ProxyTlsMode::On);
        assert_eq!(meta.get("demo").unwrap().cert_verify, CertVerifyMode::Skip);
        {
            let sub = raw.subscriptions.as_mut().unwrap().get_mut(0).unwrap();
            set_mode_extra(sub, ProxyTlsMode::Follow);
            set_cert_extra(sub, CertVerifyMode::Follow);
            assert_eq!(mode_from_subscription(sub), ProxyTlsMode::Follow);
            assert_eq!(cert_mode_from_subscription(sub), CertVerifyMode::Follow);
        }
    }

    #[test]
    fn override_only_touches_subscription_proxies_that_support_tls() {
        let mut raw = meow_config::parse_raw_yaml(
            "proxies:\n  - {name: a, type: vless, server: x, port: 1}\n  - {name: b, type: ss, server: x, port: 2}\n  - {name: c, type: trojan, server: x, port: 3, password: p}\n  - {name: d, type: anytls, server: x, port: 4, password: p}\nsubscriptions:\n  - name: demo\n    url: https://example.com/sub\n    applied-proxies: [a, b, c, d]\n",
        )
        .unwrap();
        apply_tls_overrides(&mut raw, "demo", ProxyTlsMode::On, CertVerifyMode::Follow);
        let proxies = raw.proxies.as_ref().unwrap();
        assert_eq!(proxies[0].get("tls"), Some(&Value::Bool(true)));
        assert!(proxies[1].get("tls").is_none());
        assert!(proxies[2].get("tls").is_none());
        // AnyTLS is TLS-only: transport TLS is not toggled, but its cert
        // verification is.
        assert!(proxies[3].get("tls").is_none());

        apply_tls_overrides(&mut raw, "demo", ProxyTlsMode::Off, CertVerifyMode::Skip);
        let proxies = raw.proxies.as_ref().unwrap();
        assert_eq!(proxies[0].get("tls"), Some(&Value::Bool(false)));
        assert_eq!(proxies[0].get("skip-cert-verify"), Some(&Value::Bool(true)));
        assert!(proxies[1].get("skip-cert-verify").is_none());
        assert_eq!(proxies[2].get("skip-cert-verify"), Some(&Value::Bool(true)));
        assert_eq!(proxies[3].get("skip-cert-verify"), Some(&Value::Bool(true)));
    }
}
