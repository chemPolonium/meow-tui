use anyhow::{anyhow, Result};
use serde_yaml::Value;

use crate::api::config_edit::{
    child_map, get_seq_strings, get_str, get_u64, get_value, join_csv, root_map, set_bool, set_csv,
    set_str, set_str_opt, set_u64,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Number,
    Bool,
    Enum(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub value: String,
    pub kind: FieldKind,
    pub hint: String,
}

impl Field {
    pub fn new<V: ToString>(key: &str, label: &str, value: V, kind: FieldKind, hint: &str) -> Self {
        Self {
            key: key.to_string(),
            label: label.to_string(),
            value: value.to_string(),
            kind,
            hint: hint.to_string(),
        }
    }

    pub fn cycle(&mut self, forward: bool) {
        match &self.kind {
            FieldKind::Bool => {
                self.value = if self.value == "true" {
                    "false".to_string()
                } else {
                    "true".to_string()
                };
            }
            FieldKind::Enum(options) => {
                if options.is_empty() {
                    return;
                }
                let current = options
                    .iter()
                    .position(|option| option == &self.value)
                    .unwrap_or(0);
                let next = if forward {
                    (current + 1) % options.len()
                } else {
                    (current + options.len() - 1) % options.len()
                };
                self.value = options[next].clone();
            }
            _ => {}
        }
    }
}

#[derive(Clone, Debug)]
pub struct FormState {
    pub fields: Vec<Field>,
    pub selected: usize,
    /// First visible field row. Mouse-wheel scrolling changes this without
    /// moving the selection.
    pub scroll: usize,
    /// When true, the viewport follows the selected field after keyboard
    /// navigation. Wheel scrolling sets it to false so the page stays put.
    pub follow: bool,
}

impl FormState {
    pub fn new(fields: Vec<Field>) -> Self {
        Self {
            fields,
            selected: 0,
            scroll: 0,
            follow: true,
        }
    }

    pub fn up(&mut self) {
        if self.fields.is_empty() {
            return;
        }
        self.selected = if self.selected == 0 {
            self.fields.len() - 1
        } else {
            self.selected - 1
        };
        self.follow = true;
    }

    pub fn down(&mut self) {
        if self.fields.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % self.fields.len();
        self.follow = true;
    }

    pub fn scroll_by(&mut self, delta: isize, view_height: usize) {
        self.follow = false;
        let max = self.fields.len().saturating_sub(view_height.max(1));
        self.scroll = (self.scroll as isize + delta).clamp(0, max as isize) as usize;
    }

    pub fn value(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|field| field.key == key)
            .map(|field| field.value.as_str())
    }
}

fn field_str(map: &serde_yaml::Mapping, key: &str, default: &str) -> String {
    match get_value(map, key) {
        None | Some(Value::Null) => default.to_string(),
        _ => get_str(map, key),
    }
}

fn field_bool(map: &serde_yaml::Mapping, key: &str, default: bool) -> bool {
    get_value(map, key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn field_u64(map: &serde_yaml::Mapping, key: &str) -> String {
    get_u64(map, key)
        .map(|value| value.to_string())
        .unwrap_or_default()
}

fn root(value: &Value) -> Option<&serde_yaml::Mapping> {
    value.as_mapping()
}

pub fn kernel_form(yaml: &Value) -> FormState {
    let empty = serde_yaml::Mapping::new();
    let map = root(yaml).unwrap_or(&empty);

    let fields = vec![
        Field::new(
            "mode",
            "运行模式",
            field_str(map, "mode", "rule"),
            FieldKind::Enum(vec!["rule".into(), "global".into(), "direct".into()]),
            "rule：按规则分流；global：全部代理；direct：全部直连",
        ),
        Field::new(
            "log-level",
            "日志级别",
            field_str(map, "log-level", "info"),
            FieldKind::Enum(vec![
                "info".into(),
                "debug".into(),
                "warning".into(),
                "error".into(),
                "silent".into(),
            ]),
            "warning 与 warn 等价",
        ),
        Field::new(
            "mixed-port",
            "混合端口",
            field_u64(map, "mixed-port"),
            FieldKind::Number,
            "HTTP + SOCKS5 共用一个端口；留空表示不启用",
        ),
        Field::new(
            "port",
            "HTTP 端口",
            field_u64(map, "port"),
            FieldKind::Number,
            "仅 HTTP 代理端口",
        ),
        Field::new(
            "socks-port",
            "SOCKS5 端口",
            field_u64(map, "socks-port"),
            FieldKind::Number,
            "仅 SOCKS5 代理端口",
        ),
        Field::new(
            "redir-port",
            "Redir 端口",
            field_u64(map, "redir-port"),
            FieldKind::Number,
            "透明代理 REDIRECT 端口；当前构建只启动 mixed/http/socks",
        ),
        Field::new(
            "tproxy-port",
            "TProxy 端口",
            field_u64(map, "tproxy-port"),
            FieldKind::Number,
            "透明代理 TPROXY 端口；当前构建只启动 mixed/http/socks",
        ),
        Field::new(
            "allow-lan",
            "允许局域网",
            field_bool(map, "allow-lan", false),
            FieldKind::Bool,
            "允许其他设备通过本机代理上网",
        ),
        Field::new(
            "bind-address",
            "绑定地址",
            field_str(map, "bind-address", "0.0.0.0"),
            FieldKind::Text,
            "监听网卡地址",
        ),
        Field::new(
            "external-controller",
            "控制接口",
            field_str(map, "external-controller", ""),
            FieldKind::Text,
            "REST API / Web UI 地址，例如 127.0.0.1:9090",
        ),
        Field::new(
            "ipv6",
            "IPv6",
            field_bool(map, "ipv6", false),
            FieldKind::Bool,
            "允许 AAAA 解析与 IPv6 出站",
        ),
        Field::new(
            "tcp-concurrent",
            "并发拨号",
            field_bool(map, "tcp-concurrent", true),
            FieldKind::Bool,
            "同时尝试多个候选节点，先成功者胜出",
        ),
        Field::new(
            "unified-delay",
            "统一延迟",
            field_bool(map, "unified-delay", false),
            FieldKind::Bool,
            "延迟测试扣除握手时间，展示更接近真实体验",
        ),
        Field::new(
            "routing-mark",
            "路由标记",
            field_u64(map, "routing-mark"),
            FieldKind::Number,
            "Linux 出站 SO_MARK，用于防止回环",
        ),
        Field::new(
            "interface-name",
            "出站网卡",
            field_str(map, "interface-name", ""),
            FieldKind::Text,
            "所有出站套接字绑定到此网卡，留空表示自动",
        ),
        Field::new(
            "global-ua",
            "全局 UA",
            field_str(map, "global-ua", ""),
            FieldKind::Text,
            "订阅、资源与延迟测试使用的 User-Agent",
        ),
        Field::new(
            "find-process-mode",
            "进程查找",
            field_str(map, "find-process-mode", "strict"),
            FieldKind::Enum(vec!["always".into(), "strict".into(), "off".into()]),
            "PROCESS-NAME / PROCESS-PATH 规则使用的查找策略",
        ),
    ];

    FormState::new(fields)
}

pub fn dns_form(yaml: &Value) -> FormState {
    let empty = serde_yaml::Mapping::new();
    let root_map_ref = root(yaml).unwrap_or(&empty);
    let dns = get_value(root_map_ref, "dns")
        .and_then(Value::as_mapping)
        .unwrap_or(&empty);

    let fields = vec![
        Field::new(
            "enable",
            "启用 DNS",
            field_bool(dns, "enable", false),
            FieldKind::Bool,
            "启用 meow-rs 内置 DNS 服务",
        ),
        Field::new(
            "listen",
            "监听地址",
            field_str(dns, "listen", ""),
            FieldKind::Text,
            "例如 127.0.0.1:1053 或 0.0.0.0:53",
        ),
        Field::new(
            "enhanced-mode",
            "增强模式",
            field_str(dns, "enhanced-mode", "normal"),
            FieldKind::Enum(vec!["normal".into(), "fake-ip".into(), "redir-host".into()]),
            "fake-ip 适合透明代理；redir-host 为 DNS 嗅探模式",
        ),
        Field::new(
            "nameserver",
            "主上游",
            join_csv(&get_seq_strings(dns, "nameserver")),
            FieldKind::Text,
            "逗号分隔，例如 223.5.5.5, 119.29.29.29",
        ),
        Field::new(
            "fallback",
            "备用上游",
            join_csv(&get_seq_strings(dns, "fallback")),
            FieldKind::Text,
            "主上游被 fallback-filter 判定污染时使用",
        ),
        Field::new(
            "default-nameserver",
            "引导上游",
            join_csv(&get_seq_strings(dns, "default-nameserver")),
            FieldKind::Text,
            "解析 DoT/DoH 主机名，必须是 IP 地址",
        ),
        Field::new(
            "proxy-server-nameserver",
            "节点域名上游",
            join_csv(&get_seq_strings(dns, "proxy-server-nameserver")),
            FieldKind::Text,
            "专门解析代理节点 server: 的域名",
        ),
        Field::new(
            "fake-ip-range",
            "Fake-IP 网段",
            field_str(dns, "fake-ip-range", "198.18.0.1/16"),
            FieldKind::Text,
            "仅 fake-ip 模式生效",
        ),
        Field::new(
            "fake-ip-filter",
            "Fake-IP 过滤",
            join_csv(&get_seq_strings(dns, "fake-ip-filter")),
            FieldKind::Text,
            "逗号分隔的域名模式；这些域名不分配 Fake-IP",
        ),
        Field::new(
            "fake-ip-filter-mode",
            "过滤模式",
            field_str(dns, "fake-ip-filter-mode", "blacklist"),
            FieldKind::Enum(vec!["blacklist".into(), "whitelist".into()]),
            "blacklist：列表内跳过；whitelist：仅列表内分配",
        ),
        Field::new(
            "use-hosts",
            "使用 hosts",
            field_bool(dns, "use-hosts", true),
            FieldKind::Bool,
            "优先使用顶层 hosts: 映射",
        ),
        Field::new(
            "use-system-hosts",
            "系统 hosts",
            field_bool(dns, "use-system-hosts", true),
            FieldKind::Bool,
            "合并操作系统 hosts 文件",
        ),
        Field::new(
            "store-fake-ip",
            "持久化 Fake-IP",
            field_bool(dns, "store-fake-ip", false),
            FieldKind::Bool,
            "重启后保留同一个域名到 Fake-IP 的映射",
        ),
    ];

    FormState::new(fields)
}

pub fn sniffer_form(yaml: &Value) -> FormState {
    let empty = serde_yaml::Mapping::new();
    let root_ref = root(yaml).unwrap_or(&empty);
    let sniffer = get_value(root_ref, "sniffer")
        .and_then(Value::as_mapping)
        .unwrap_or(&empty);
    let sniff = get_value(sniffer, "sniff")
        .and_then(Value::as_mapping)
        .unwrap_or(&empty);
    let tls = get_value(sniff, "TLS")
        .and_then(Value::as_mapping)
        .unwrap_or(&empty);
    let http = get_value(sniff, "HTTP")
        .and_then(Value::as_mapping)
        .unwrap_or(&empty);

    let fields = vec![
        Field::new(
            "enable",
            "启用嗅探",
            field_bool(sniffer, "enable", false),
            FieldKind::Bool,
            "从 TLS ClientHello / HTTP Host 还原真实域名",
        ),
        Field::new(
            "timeout",
            "等待超时(ms)",
            field_u64(sniffer, "timeout"),
            FieldKind::Number,
            "等待应用层首包的毫秒数，范围 1-60000",
        ),
        Field::new(
            "parse-pure-ip",
            "仅嗅探纯 IP",
            field_bool(sniffer, "parse-pure-ip", true),
            FieldKind::Bool,
            "目标已有域名时不覆盖；关闭后所有流量都尝试嗅探",
        ),
        Field::new(
            "override-destination",
            "覆盖目标",
            field_bool(sniffer, "override-destination", false),
            FieldKind::Bool,
            "用嗅探到的域名替换目标，规则与拨号保持一致",
        ),
        Field::new(
            "tls-ports",
            "TLS 端口",
            join_csv(&get_seq_strings(tls, "ports")),
            FieldKind::Text,
            "逗号分隔，可写范围如 443, 8443, 8000-8100",
        ),
        Field::new(
            "http-ports",
            "HTTP 端口",
            join_csv(&get_seq_strings(http, "ports")),
            FieldKind::Text,
            "逗号分隔，例如 80, 8080",
        ),
        Field::new(
            "force-domain",
            "强制域名",
            join_csv(&get_seq_strings(sniffer, "force-domain")),
            FieldKind::Text,
            "这些目标即使已带域名也采用嗅探结果进行规则匹配",
        ),
        Field::new(
            "skip-domain",
            "跳过域名",
            join_csv(&get_seq_strings(sniffer, "skip-domain")),
            FieldKind::Text,
            "丢弃这些域名模式的嗅探结果",
        ),
    ];

    FormState::new(fields)
}

pub fn geodata_form(yaml: &Value) -> FormState {
    let empty = serde_yaml::Mapping::new();
    let root = root(yaml).unwrap_or(&empty);
    let geodata = get_value(root, "geodata").and_then(Value::as_mapping);
    let urls = geodata
        .and_then(|map| get_value(map, "url"))
        .and_then(Value::as_mapping);
    let geox = get_value(root, "geox-url").and_then(Value::as_mapping);
    let defaults = meow_config::GeoDataConfig::default();
    let url_from = |map: Option<&serde_yaml::Mapping>, key: &str| {
        map.map(|map| get_str(map, key))
            .filter(|value| !value.trim().is_empty())
    };
    let url = |key: &str, default: &str| {
        url_from(urls, key)
            .or_else(|| url_from(geox, key))
            .unwrap_or_else(|| default.to_string())
    };
    let auto_update = geodata
        .and_then(|map| get_value(map, "auto-update"))
        .and_then(Value::as_bool)
        .or_else(|| get_value(root, "geo-auto-update").and_then(Value::as_bool))
        .unwrap_or(true);
    let interval = geodata
        .and_then(|map| get_u64(map, "auto-update-interval"))
        .or_else(|| get_u64(root, "geo-update-interval"))
        .unwrap_or(24);

    FormState::new(vec![
        Field::new(
            "mmdb-url",
            "GeoIP / MMDB",
            url("mmdb", &defaults.mmdb_url),
            FieldKind::Text,
            "Country.mmdb；GEOIP / SRC-GEOIP 使用；留空恢复默认地址",
        ),
        Field::new(
            "geosite-url",
            "GeoSite 数据库",
            url("geosite", &defaults.geosite_url),
            FieldKind::Text,
            "geosite.dat / .mrs；GEOSITE 使用；留空恢复默认地址",
        ),
        Field::new(
            "asn-url",
            "ASN 数据库",
            url("asn", &defaults.asn_url),
            FieldKind::Text,
            "GeoLite2-ASN.mmdb；IP-ASN 使用；留空恢复默认地址",
        ),
        Field::new(
            "mode",
            "数据模式",
            "MMDB",
            FieldKind::Enum(vec!["MMDB".into()]),
            "meow-rs 固定使用 Country MMDB + geosite.dat，不支持 geoip.dat 的 db/dat 切换",
        ),
        Field::new(
            "auto-update",
            "自动更新",
            auto_update,
            FieldKind::Bool,
            "定期检查并下载三个数据库；计划在重启内核后生效",
        ),
        Field::new(
            "update-interval",
            "更新间隔(小时)",
            interval,
            FieldKind::Number,
            "最小 1 小时；默认 24",
        ),
    ])
}

pub fn apply_geodata(yaml: &mut Value, form: &FormState) -> Result<()> {
    let geodata = child_map(yaml, "geodata")?;
    let entry = geodata
        .entry(Value::String("url".into()))
        .or_insert_with(|| Value::Mapping(serde_yaml::Mapping::new()));
    if !entry.is_mapping() {
        *entry = Value::Mapping(serde_yaml::Mapping::new());
    }
    let urls = entry.as_mapping_mut().expect("mapping ensured");
    let defaults = meow_config::GeoDataConfig::default();
    // Always write an explicit nested value. An empty field means "default",
    // and the explicit nested key must also shadow a legacy `geox-url` alias.
    for (key, field, default) in [
        ("mmdb", "mmdb-url", defaults.mmdb_url.as_str()),
        ("geosite", "geosite-url", defaults.geosite_url.as_str()),
        ("asn", "asn-url", defaults.asn_url.as_str()),
    ] {
        let value = field_value(form, field);
        let value = if value.trim().is_empty() {
            default
        } else {
            value.as_str()
        };
        set_str(urls, key, value);
    }
    set_bool(
        geodata,
        "auto-update",
        field_bool_value(form, "auto-update"),
    );
    let interval = parse_u64_opt(&field_value(form, "update-interval"), "更新间隔")?;
    if interval == Some(0) {
        return Err(anyhow!("更新间隔必须至少 1 小时"));
    }
    set_u64(geodata, "auto-update-interval", interval.or(Some(24)));
    Ok(())
}

fn parse_u64_opt(value: &str, label: &str) -> Result<Option<u64>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<u64>()
        .map(Some)
        .map_err(|_| anyhow!("{label} 必须是整数: {value}"))
}

fn field_bool_value(form: &FormState, key: &str) -> bool {
    form.value(key)
        .is_some_and(|value| matches!(value, "true" | "1" | "yes" | "on"))
}

fn field_value(form: &FormState, key: &str) -> String {
    form.value(key).unwrap_or_default().to_string()
}

pub fn apply_kernel(yaml: &mut Value, form: &FormState) -> Result<()> {
    let map = root_map(yaml);
    for field in &form.fields {
        match field.key.as_str() {
            "mode" | "log-level" | "find-process-mode" => {
                set_str(map, &field.key, field.value.trim());
            }
            "external-controller" | "bind-address" | "interface-name" | "global-ua" => {
                set_str_opt(map, &field.key, &field.value);
            }
            "mixed-port" | "port" | "socks-port" | "redir-port" | "tproxy-port"
            | "routing-mark" => {
                let value = parse_u64_opt(&field.value, &field.label)?;
                set_u64(map, &field.key, value);
            }
            "allow-lan" | "ipv6" | "tcp-concurrent" | "unified-delay" => {
                set_bool(map, &field.key, field_bool_value(form, &field.key));
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn apply_dns(yaml: &mut Value, form: &FormState) -> Result<()> {
    let dns = child_map(yaml, "dns")?;
    for field in &form.fields {
        match field.key.as_str() {
            "enable" | "use-hosts" | "use-system-hosts" | "store-fake-ip" => {
                set_bool(dns, &field.key, field_bool_value(form, &field.key));
            }
            "listen" | "fake-ip-range" => {
                set_str_opt(dns, &field.key, &field.value);
            }
            "enhanced-mode" | "fake-ip-filter-mode" => {
                set_str(dns, &field.key, field.value.trim());
            }
            "nameserver"
            | "fallback"
            | "default-nameserver"
            | "proxy-server-nameserver"
            | "fake-ip-filter" => {
                set_csv(dns, &field.key, &field.value);
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn apply_sniffer(yaml: &mut Value, form: &FormState) -> Result<()> {
    let enable = field_bool_value(form, "enable");
    let tls_ports = field_value(form, "tls-ports");
    let http_ports = field_value(form, "http-ports");
    if enable && tls_ports.trim().is_empty() && http_ports.trim().is_empty() {
        return Err(anyhow!("启用嗅探时至少需要配置一个 TLS 或 HTTP 端口"));
    }

    let sniffer = child_map(yaml, "sniffer")?;
    set_bool(sniffer, "enable", enable);
    let timeout = parse_u64_opt(&field_value(form, "timeout"), "等待超时")?;
    set_u64(sniffer, "timeout", timeout);
    set_bool(
        sniffer,
        "parse-pure-ip",
        field_bool_value(form, "parse-pure-ip"),
    );
    set_bool(
        sniffer,
        "override-destination",
        field_bool_value(form, "override-destination"),
    );
    set_csv(sniffer, "force-domain", &field_value(form, "force-domain"));
    set_csv(sniffer, "skip-domain", &field_value(form, "skip-domain"));

    let sniff = child_map(yaml, "sniffer")?
        .entry(serde_yaml::Value::String("sniff".into()))
        .or_insert_with(|| Value::Mapping(serde_yaml::Mapping::new()));
    if !sniff.is_mapping() {
        *sniff = Value::Mapping(serde_yaml::Mapping::new());
    }
    let sniff = sniff.as_mapping_mut().expect("mapping ensured");

    for (protocol, ports) in [("TLS", tls_ports), ("HTTP", http_ports)] {
        let entry = sniff
            .entry(Value::String(protocol.to_string()))
            .or_insert_with(|| Value::Mapping(serde_yaml::Mapping::new()));
        if !entry.is_mapping() {
            *entry = Value::Mapping(serde_yaml::Mapping::new());
        }
        let block = entry.as_mapping_mut().expect("mapping ensured");
        set_csv(block, "ports", &ports);
        if get_value(block, "ports").is_none() {
            sniff.remove(Value::String(protocol.to_string()));
        }
    }
    if sniff.is_empty() {
        let root = root_map(yaml);
        if let Some(sniffer) = root
            .get_mut(Value::String("sniffer".into()))
            .and_then(Value::as_mapping_mut)
        {
            sniffer.remove(Value::String("sniff".into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_form_roundtrip() {
        let yaml: Value = serde_yaml::from_str(
            "mode: rule\nmixed-port: 7890\nallow-lan: false\nlog-level: info\n",
        )
        .unwrap();
        let form = kernel_form(&yaml);
        assert_eq!(form.value("mixed-port"), Some("7890"));
        let mut yaml = yaml;
        let mut form = form;
        form.fields
            .iter_mut()
            .find(|f| f.key == "mixed-port")
            .unwrap()
            .value = "7891".into();
        apply_kernel(&mut yaml, &form).unwrap();
        assert_eq!(
            yaml.as_mapping()
                .unwrap()
                .get(Value::String("mixed-port".into()))
                .unwrap()
                .as_u64(),
            Some(7891)
        );
    }

    #[test]
    fn geodata_form_roundtrip_and_clear_url() {
        let mut yaml: Value = serde_yaml::from_str(
            "geodata:\n  auto-update: false\n  auto-update-interval: 6\n  url:\n    mmdb: https://example.test/country.mmdb\n",
        )
        .unwrap();
        let mut form = geodata_form(&yaml);
        assert_eq!(form.value("auto-update"), Some("false"));
        assert_eq!(form.value("update-interval"), Some("6"));
        assert_eq!(
            form.value("mmdb-url"),
            Some("https://example.test/country.mmdb")
        );
        form.fields
            .iter_mut()
            .find(|field| field.key == "auto-update")
            .unwrap()
            .value = "true".into();
        form.fields
            .iter_mut()
            .find(|field| field.key == "update-interval")
            .unwrap()
            .value = "12".into();
        form.fields
            .iter_mut()
            .find(|field| field.key == "mmdb-url")
            .unwrap()
            .value = String::new();
        apply_geodata(&mut yaml, &form).unwrap();
        let geodata = yaml
            .as_mapping()
            .unwrap()
            .get(Value::String("geodata".into()))
            .and_then(Value::as_mapping)
            .unwrap();
        assert_eq!(
            geodata
                .get(Value::String("auto-update".into()))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            geodata
                .get(Value::String("auto-update-interval".into()))
                .and_then(Value::as_u64),
            Some(12)
        );
        let urls = geodata
            .get(Value::String("url".into()))
            .and_then(Value::as_mapping)
            .unwrap();
        let defaults = meow_config::GeoDataConfig::default();
        assert_eq!(
            urls.get(Value::String("mmdb".into()))
                .and_then(Value::as_str),
            Some(defaults.mmdb_url.as_str())
        );
    }

    #[test]
    fn sniffer_requires_ports() {
        let mut yaml: Value = serde_yaml::from_str("sniffer:\n  enable: true\n").unwrap();
        let form = sniffer_form(&yaml);
        assert!(apply_sniffer(&mut yaml, &form).is_err());
    }
}
