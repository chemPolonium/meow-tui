pub mod config_edit;
pub mod subscription;

use std::collections::HashMap;

use anyhow::{anyhow, bail, Context, Result};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use reqwest::{Client, Method};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

fn segment(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

/// Thin async client over the embedded meow-rs REST API.
///
/// The kernel is linked into this process; the HTTP hop is only the control
/// surface (the same one the official web dashboard uses), not a separate
/// daemon.
#[derive(Clone)]
pub struct MeowClient {
    http: Client,
    base: String,
    secret: Option<String>,
}

impl MeowClient {
    pub fn new(base: String, secret: Option<String>) -> Result<Self> {
        let http = Client::builder()
            .user_agent(concat!("meow-tui/", env!("CARGO_PKG_VERSION")))
            .no_proxy()
            .timeout(std::time::Duration::from_secs(90))
            .build()
            .context("创建 HTTP 客户端失败")?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            secret,
        })
    }

    async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let url = format!("{}{}", self.base, path);
        let mut req = self.http.request(method, &url);
        if let Some(secret) = &self.secret {
            req = req.bearer_auth(secret);
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        let response = req
            .send()
            .await
            .with_context(|| format!("请求 {url} 失败"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("HTTP {}: {}", status.as_u16(), abbreviate(&text, 320));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let value = self.request(Method::GET, path, None).await?;
        serde_json::from_value(value).with_context(|| format!("解析 {path} 响应失败"))
    }

    pub async fn configs(&self) -> Result<Value> {
        self.request(Method::GET, "/configs", None).await
    }

    pub async fn subscriptions(&self) -> Result<Vec<Subscription>> {
        self.get_json("/api/subscriptions").await
    }

    pub async fn add_subscription(&self, body: &AddSubscription) -> Result<()> {
        self.request(
            Method::POST,
            "/api/subscriptions",
            Some(serde_json::to_value(body)?),
        )
        .await?;
        Ok(())
    }

    pub async fn delete_subscription(&self, name: &str) -> Result<()> {
        self.request(
            Method::DELETE,
            &format!("/api/subscriptions/{}", segment(name)),
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn refresh_subscription(&self, name: &str) -> Result<Value> {
        self.request(
            Method::POST,
            &format!("/api/subscriptions/{}/refresh", segment(name)),
            None,
        )
        .await
    }

    pub async fn proxy_groups(&self) -> Result<Vec<ProxyGroup>> {
        self.get_json("/api/proxy-groups").await
    }

    pub async fn create_group(&self, body: &GroupBody) -> Result<()> {
        self.request(
            Method::POST,
            "/api/proxy-groups",
            Some(serde_json::to_value(body)?),
        )
        .await?;
        Ok(())
    }

    pub async fn update_group(&self, name: &str, body: &GroupBody) -> Result<()> {
        self.request(
            Method::PUT,
            &format!("/api/proxy-groups/{}", segment(name)),
            Some(serde_json::to_value(body)?),
        )
        .await?;
        Ok(())
    }

    pub async fn delete_group(&self, name: &str) -> Result<()> {
        self.request(
            Method::DELETE,
            &format!("/api/proxy-groups/{}", segment(name)),
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn select_group_member(&self, group: &str, member: &str) -> Result<()> {
        self.request(
            Method::PUT,
            &format!("/api/proxy-groups/{}/select", segment(group)),
            Some(json!({ "name": member })),
        )
        .await?;
        Ok(())
    }

    /// Probe one node through the kernel's own delay endpoint.
    pub async fn proxy_delay(&self, name: &str, url: &str, timeout_ms: u16) -> Result<u16> {
        let path = format!(
            "/proxies/{}/delay?url={}&timeout={timeout_ms}",
            segment(name),
            utf8_percent_encode(url, NON_ALPHANUMERIC)
        );
        let value = self.request(Method::GET, &path, None).await?;
        value
            .get("delay")
            .and_then(Value::as_u64)
            .map(|delay| delay as u16)
            .ok_or_else(|| anyhow!("delay 响应缺少 delay 字段"))
    }

    /// Probe every member of a group through the kernel's group delay
    /// endpoint. Only successful members are returned; timeouts are omitted
    /// by the kernel, matching mihomo.
    pub async fn group_delay(
        &self,
        group: &str,
        url: &str,
        timeout_ms: u16,
    ) -> Result<HashMap<String, u16>> {
        let path = format!(
            "/group/{}/delay?url={}&timeout={timeout_ms}",
            segment(group),
            utf8_percent_encode(url, NON_ALPHANUMERIC)
        );
        let value = self.request(Method::GET, &path, None).await?;
        serde_json::from_value(value).context("解析 group delay 响应失败")
    }

    pub async fn rules(&self) -> Result<Vec<RuleRow>> {
        let response: RulesResponse = self.get_json("/rules").await?;
        Ok(response.rules)
    }

    pub async fn append_rule(&self, rule: &str) -> Result<()> {
        self.request(Method::POST, "/rules/append", Some(json!({ "rule": rule })))
            .await?;
        Ok(())
    }

    pub async fn replace_rules(&self, rules: Vec<String>) -> Result<()> {
        self.request(Method::POST, "/rules", Some(json!({ "rules": rules })))
            .await?;
        Ok(())
    }

    pub async fn update_rule(&self, index: usize, rule: &str) -> Result<()> {
        self.request(
            Method::PUT,
            "/rules",
            Some(json!({ "index": index, "rule": rule })),
        )
        .await?;
        Ok(())
    }

    pub async fn delete_rule(&self, index: usize) -> Result<()> {
        self.request(Method::DELETE, &format!("/rules/{index}"), None)
            .await?;
        Ok(())
    }

    pub async fn reorder_rule(&self, from: usize, to: usize) -> Result<()> {
        self.request(
            Method::POST,
            "/rules/reorder",
            Some(json!({ "from": from, "to": to })),
        )
        .await?;
        Ok(())
    }

    pub async fn disable_rule(&self, index: usize, disabled: bool) -> Result<()> {
        let body = json!({ index.to_string(): disabled });
        self.request(Method::PATCH, "/rules/disable", Some(body))
            .await?;
        Ok(())
    }

    pub async fn connections(&self) -> Result<Connections> {
        self.get_json("/connections").await
    }

    pub async fn close_connection(&self, id: &str) -> Result<()> {
        self.request(
            Method::DELETE,
            &format!("/connections/{}", segment(id)),
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn close_all_connections(&self) -> Result<()> {
        self.request(Method::DELETE, "/connections", None).await?;
        Ok(())
    }

    pub async fn connection_detail(&self, id: &str) -> Result<Value> {
        self.request(Method::GET, &format!("/connections/{}", segment(id)), None)
            .await
    }

    pub async fn proxy_providers(&self) -> Result<Value> {
        self.request(Method::GET, "/providers/proxies", None).await
    }

    pub async fn refresh_proxy_provider(&self, name: &str) -> Result<()> {
        self.request(
            Method::PUT,
            &format!("/providers/proxies/{}", segment(name)),
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn rule_providers(&self) -> Result<Value> {
        self.request(Method::GET, "/providers/rules", None).await
    }

    pub async fn refresh_rule_provider(&self, name: &str) -> Result<()> {
        self.request(
            Method::PUT,
            &format!("/providers/rules/{}", segment(name)),
            None,
        )
        .await?;
        Ok(())
    }

    /// Replace the running configuration with a full YAML document.
    /// meow-rs persists the accepted document to the backing config file.
    pub async fn put_config_yaml(&self, yaml: &str) -> Result<Value> {
        use base64::Engine as _;
        let payload = base64::engine::general_purpose::STANDARD.encode(yaml.as_bytes());
        self.request(Method::PUT, "/configs", Some(json!({ "payload": payload })))
            .await
    }

    pub async fn patch_configs(&self, body: Value) -> Result<()> {
        self.request(Method::PATCH, "/configs", Some(body)).await?;
        Ok(())
    }

    /// Persist the running document to the backing YAML file.
    ///
    /// `PUT /configs` only swaps the live document; meow-rs exposes saving as
    /// a separate endpoint, so the TUI calls it after applying form edits.
    pub async fn save_config(&self) -> Result<()> {
        self.request(Method::POST, "/api/config/save", None).await?;
        Ok(())
    }

    pub async fn flush_dns_cache(&self) -> Result<()> {
        self.request(Method::POST, "/cache/dns/flush", None).await?;
        Ok(())
    }

    pub async fn flush_fakeip(&self) -> Result<()> {
        self.request(Method::POST, "/cache/fakeip/flush", None)
            .await?;
        Ok(())
    }
}

fn abbreviate(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max).collect();
        out.push('…');
        out
    }
}

// ── DTOs ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize)]
pub struct Subscription {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub interval: Option<u64>,
    #[serde(default)]
    pub last_updated: Option<i64>,
    #[serde(default)]
    pub proxy_count: usize,
    #[serde(default)]
    pub group_count: usize,
    #[serde(default)]
    pub rule_count: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct AddSubscription {
    pub name: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ProxyGroup {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type", default)]
    pub group_type: String,
    #[serde(default)]
    pub proxies: Vec<String>,
    #[serde(default)]
    pub now: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub interval: Option<u64>,
    #[serde(default)]
    pub tolerance: Option<u16>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GroupBody {
    pub name: String,
    #[serde(rename = "type")]
    pub group_type: String,
    pub proxies: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tolerance: Option<u16>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RulesResponse {
    #[serde(default)]
    pub rules: Vec<RuleRow>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RuleRow {
    #[serde(default)]
    pub index: usize,
    #[serde(rename = "type", default)]
    pub rule_type: String,
    #[serde(default)]
    pub payload: String,
    #[serde(default)]
    pub proxy: String,
    #[serde(default)]
    pub extra: RuleExtra,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct RuleExtra {
    #[serde(default)]
    pub disabled: bool,
    #[serde(rename = "hitCount", default)]
    pub hit_count: u64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Connections {
    #[serde(rename = "uploadTotal", default)]
    pub upload_total: i64,
    #[serde(rename = "downloadTotal", default)]
    pub download_total: i64,
    #[serde(default)]
    pub memory: u64,
    #[serde(default)]
    pub connections: Vec<Connection>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Connection {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub upload: i64,
    #[serde(default)]
    pub download: i64,
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub chains: Vec<String>,
    #[serde(default)]
    pub rule: String,
    #[serde(rename = "rulePayload", default)]
    pub rule_payload: String,
    #[serde(default)]
    pub metadata: Metadata,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Metadata {
    #[serde(default)]
    pub network: String,
    #[serde(rename = "destinationIP", default)]
    pub destination_ip: Option<String>,
    #[serde(rename = "destinationPort", default)]
    pub destination_port: u16,
    #[serde(default)]
    pub host: String,
}

impl Connection {
    pub fn title(&self) -> String {
        let host = if !self.metadata.host.is_empty() {
            self.metadata.host.clone()
        } else if let Some(ip) = &self.metadata.destination_ip {
            ip.clone()
        } else {
            "(unknown)".to_string()
        };
        if self.metadata.destination_port > 0 {
            format!("{host}:{}", self.metadata.destination_port)
        } else {
            host
        }
    }

    pub fn chain(&self) -> String {
        if self.chains.is_empty() {
            "-".to_string()
        } else {
            self.chains.join(" → ")
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProviderRow {
    pub name: String,
    pub vehicle: String,
    pub count: usize,
    pub updated: String,
    pub detail: String,
}

pub fn proxy_provider_rows(value: &Value) -> Vec<ProviderRow> {
    let mut rows = Vec::new();
    if let Some(map) = value.get("providers").and_then(Value::as_object) {
        for (name, item) in map {
            let proxies = item
                .get("proxies")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            rows.push(ProviderRow {
                name: name.clone(),
                vehicle: item
                    .get("vehicleType")
                    .and_then(Value::as_str)
                    .unwrap_or("-")
                    .to_string(),
                count: proxies,
                updated: item
                    .get("updatedAt")
                    .and_then(Value::as_str)
                    .unwrap_or("-")
                    .to_string(),
                detail: item
                    .get("testUrl")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

pub fn rule_provider_rows(value: &Value) -> Vec<ProviderRow> {
    let mut rows = Vec::new();
    if let Some(map) = value.get("providers").and_then(Value::as_object) {
        for (name, item) in map {
            rows.push(ProviderRow {
                name: name.clone(),
                vehicle: item
                    .get("vehicleType")
                    .and_then(Value::as_str)
                    .unwrap_or("-")
                    .to_string(),
                count: item.get("ruleCount").and_then(Value::as_u64).unwrap_or(0) as usize,
                updated: item
                    .get("updatedAt")
                    .and_then(Value::as_str)
                    .unwrap_or("-")
                    .to_string(),
                detail: format!(
                    "{} / {}",
                    item.get("behavior").and_then(Value::as_str).unwrap_or("-"),
                    item.get("format").and_then(Value::as_str).unwrap_or("-")
                ),
            });
        }
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

/// A small display helper for byte counts.
pub fn human_bytes(bytes: i64) -> String {
    let bytes = bytes.max(0) as f64;
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} {}", units[unit])
    } else {
        format!("{value:.1} {}", units[unit])
    }
}
