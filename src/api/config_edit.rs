use std::path::Path;

use anyhow::{Context, Result};
use serde_yaml::{Mapping, Value};

pub type YamlMap = Mapping;

pub fn load_yaml(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("读取配置文件失败: {}", path.display()))?;
    let value: Value = serde_yaml::from_str(&text)
        .with_context(|| format!("解析 YAML 失败: {}", path.display()))?;
    Ok(value)
}

pub fn yaml_string(value: &Value) -> Result<String> {
    serde_yaml::to_string(value).context("序列化 YAML 失败")
}

pub fn root_map(value: &mut Value) -> &mut YamlMap {
    if !value.is_mapping() {
        *value = Value::Mapping(YamlMap::new());
    }
    value.as_mapping_mut().expect("mapping was just ensured")
}

pub fn child_map<'a>(value: &'a mut Value, key: &str) -> Result<&'a mut YamlMap> {
    let root = root_map(value);
    let entry = root
        .entry(Value::String(key.to_string()))
        .or_insert_with(|| Value::Mapping(YamlMap::new()));
    if !entry.is_mapping() {
        *entry = Value::Mapping(YamlMap::new());
    }
    Ok(entry.as_mapping_mut().expect("mapping was just ensured"))
}

pub fn get_value<'a>(map: &'a YamlMap, key: &str) -> Option<&'a Value> {
    map.get(Value::String(key.to_string()))
}

pub fn get_str(map: &YamlMap, key: &str) -> String {
    match get_value(map, key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(value)) => value.to_string(),
        Some(other) => serde_yaml::to_string(other)
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
    }
}

pub fn get_u64(map: &YamlMap, key: &str) -> Option<u64> {
    get_value(map, key).and_then(|v| match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverrideMode {
    Merge,
    Force,
    Prepend,
    Append,
}

fn parse_override_key(key: &str) -> Result<(&str, OverrideMode)> {
    if key.is_empty() {
        anyhow::bail!("覆写键不能为空");
    }
    if let Some(name) = key.strip_suffix('!') {
        if name.is_empty() {
            anyhow::bail!("覆写键 '{key}' 缺少名称");
        }
        if name.starts_with('+') || name.ends_with('+') {
            anyhow::bail!("覆写键 '{key}' 不能同时使用 '+' 和 '!'");
        }
        return Ok((name, OverrideMode::Force));
    }
    if let Some(name) = key.strip_prefix('+') {
        if name.is_empty() || name.ends_with('+') {
            anyhow::bail!("覆写键 '{key}' 的 '+' 位置无效");
        }
        return Ok((name, OverrideMode::Prepend));
    }
    if let Some(name) = key.strip_suffix('+') {
        if name.is_empty() {
            anyhow::bail!("覆写键 '{key}' 缺少名称");
        }
        return Ok((name, OverrideMode::Append));
    }
    Ok((key, OverrideMode::Merge))
}

/// Deep-merge an override document into `base` using mihomo Party's override
/// conventions:
///
/// - `key:` replaces a scalar/sequence or recursively merges two mappings;
/// - `key!:` replaces the whole value instead of merging mappings;
/// - `+key:` prepends the overlay sequence to the existing sequence;
/// - `key+:` appends the overlay sequence to the existing sequence.
///
/// Returns the top-level override keys that were applied.
pub fn merge_override(base: &mut Value, overlay: &Value) -> Result<Vec<String>> {
    let overlay_map = overlay
        .as_mapping()
        .ok_or_else(|| anyhow::anyhow!("覆写内容必须是 YAML 映射（key: value）"))?;
    if overlay_map.is_empty() {
        anyhow::bail!("覆写内容为空");
    }
    let base_map = base
        .as_mapping_mut()
        .ok_or_else(|| anyhow::anyhow!("当前配置的根节点不是映射"))?;
    let mut applied = Vec::new();
    merge_mapping(base_map, overlay_map, "", &mut applied)?;
    Ok(applied)
}

fn merge_mapping(
    target: &mut Mapping,
    overlay: &Mapping,
    path: &str,
    applied: &mut Vec<String>,
) -> Result<()> {
    for (key, value) in overlay {
        let raw = key
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("{path}覆写键必须是字符串"))?;
        let (name, mode) = parse_override_key(raw)?;
        let full = format!("{path}{name}");
        if path.is_empty() {
            applied.push(raw.to_string());
        }
        match mode {
            OverrideMode::Merge => {
                if let Some(existing) = target.get_mut(Value::String(name.to_string())) {
                    if let (Value::Mapping(target_map), Value::Mapping(overlay_map)) =
                        (&mut *existing, value)
                    {
                        merge_mapping(target_map, overlay_map, &format!("{full}."), applied)?;
                        continue;
                    }
                }
                target.insert(Value::String(name.to_string()), value.clone());
            }
            OverrideMode::Force => {
                target.insert(Value::String(name.to_string()), value.clone());
            }
            OverrideMode::Prepend | OverrideMode::Append => {
                let overlay_seq = value
                    .as_sequence()
                    .ok_or_else(|| anyhow::anyhow!("覆写键 '{raw}' 的值必须是数组"))?;
                match target.get_mut(Value::String(name.to_string())) {
                    Some(Value::Sequence(seq)) => {
                        let mut merged = Vec::with_capacity(seq.len() + overlay_seq.len());
                        if mode == OverrideMode::Prepend {
                            merged.extend(overlay_seq.iter().cloned());
                            merged.extend(seq.iter().cloned());
                        } else {
                            merged.extend(seq.iter().cloned());
                            merged.extend(overlay_seq.iter().cloned());
                        }
                        *seq = merged;
                    }
                    Some(existing) if existing.is_null() => {
                        *existing = Value::Sequence(overlay_seq.clone());
                    }
                    Some(_) => {
                        anyhow::bail!("配置中的 '{full}' 不是数组，不能使用 '{raw}'");
                    }
                    None => {
                        target.insert(
                            Value::String(name.to_string()),
                            Value::Sequence(overlay_seq.clone()),
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn get_seq_strings(map: &YamlMap, key: &str) -> Vec<String> {
    match get_value(map, key) {
        Some(Value::Sequence(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                other => serde_yaml::to_string(other)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default(),
            })
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

pub fn set_str(map: &mut YamlMap, key: &str, value: &str) {
    map.insert(
        Value::String(key.to_string()),
        Value::String(value.to_string()),
    );
}

pub fn set_str_opt(map: &mut YamlMap, key: &str, value: &str) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        map.remove(Value::String(key.to_string()));
    } else {
        set_str(map, key, trimmed);
    }
}

pub fn set_bool(map: &mut YamlMap, key: &str, value: bool) {
    map.insert(Value::String(key.to_string()), Value::Bool(value));
}

pub fn set_u64(map: &mut YamlMap, key: &str, value: Option<u64>) {
    match value {
        Some(value) => {
            map.insert(Value::String(key.to_string()), Value::Number(value.into()));
        }
        None => {
            map.remove(Value::String(key.to_string()));
        }
    }
}

/// Set a sequence from a comma-separated value. Numeric-looking items stay
/// numeric so `ports: [443, 8443]` round-trips naturally; ranges such as
/// `8080-8880` stay strings, which meow-rs accepts.
pub fn set_csv(map: &mut YamlMap, key: &str, value: &str) {
    let items: Vec<Value> = value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| {
            item.parse::<u64>()
                .map(|number| Value::Number(number.into()))
                .unwrap_or_else(|_| Value::String(item.to_string()))
        })
        .collect();
    if items.is_empty() {
        map.remove(Value::String(key.to_string()));
    } else {
        map.insert(Value::String(key.to_string()), Value::Sequence(items));
    }
}

pub fn join_csv(items: &[String]) -> String {
    items.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_sets_numbers_and_ranges() {
        let mut value = Value::Mapping(YamlMap::new());
        let map = root_map(&mut value);
        set_csv(map, "ports", "443, 8443, 8000-8100");
        let items = get_seq_strings(map, "ports");
        assert_eq!(items, vec!["443", "8443", "8000-8100"]);
        let raw = get_value(map, "ports").unwrap().as_sequence().unwrap();
        assert!(matches!(raw[0], Value::Number(_)));
        assert!(matches!(raw[2], Value::String(_)));
    }

    #[test]
    fn empty_csv_removes_key() {
        let mut value = Value::Mapping(YamlMap::new());
        let map = root_map(&mut value);
        set_csv(map, "ports", "  ,  ");
        assert!(get_value(map, "ports").is_none());
    }

    #[test]
    fn override_deep_merges_and_edits_sequences() {
        let mut base: Value = serde_yaml::from_str(
            "rules:\n  - MATCH,DIRECT\ndns:\n  enable: true\n  nameserver: [1.1.1.1]\nproxies: []\n",
        )
        .unwrap();
        let overlay: Value = serde_yaml::from_str(
            "+rules:\n  - DOMAIN-SUFFIX,example.com,DIRECT\ndns:\n  enable: false\nproxies:\n  - {name: demo, type: direct}\n",
        )
        .unwrap();
        let applied = merge_override(&mut base, &overlay).unwrap();
        assert!(applied.contains(&"+rules".to_string()));
        assert!(applied.contains(&"dns".to_string()));
        assert!(applied.contains(&"proxies".to_string()));

        let rules = base.get("rules").unwrap().as_sequence().unwrap();
        assert_eq!(rules[1].as_str(), Some("MATCH,DIRECT"));
        assert_eq!(rules[0].as_str(), Some("DOMAIN-SUFFIX,example.com,DIRECT"));
        let dns = base.get("dns").unwrap().as_mapping().unwrap();
        assert_eq!(get_value(dns, "enable"), Some(&Value::Bool(false)));
        assert_eq!(
            get_value(dns, "nameserver")
                .unwrap()
                .as_sequence()
                .unwrap()
                .len(),
            1
        );
        let proxies = base.get("proxies").unwrap().as_sequence().unwrap();
        assert_eq!(proxies.len(), 1);

        let append: Value = serde_yaml::from_str("rules+:\n  - MATCH,REJECT\n").unwrap();
        merge_override(&mut base, &append).unwrap();
        let rules = base.get("rules").unwrap().as_sequence().unwrap();
        assert_eq!(rules[2].as_str(), Some("MATCH,REJECT"));
    }

    #[test]
    fn override_bang_replaces_whole_mapping() {
        let mut base: Value =
            serde_yaml::from_str("dns:\n  enable: true\n  nameserver: [1.1.1.1]\n").unwrap();
        let overlay: Value = serde_yaml::from_str("dns!:\n  enable: false\n").unwrap();
        merge_override(&mut base, &overlay).unwrap();
        let dns = base.get("dns").unwrap().as_mapping().unwrap();
        assert_eq!(dns.len(), 1);
        assert_eq!(get_value(dns, "enable"), Some(&Value::Bool(false)));
    }

    #[test]
    fn override_rejects_non_sequence_append_target() {
        let mut base: Value = serde_yaml::from_str("rules: MATCH,DIRECT\n").unwrap();
        let overlay: Value = serde_yaml::from_str("+rules:\n  - MATCH,REJECT\n").unwrap();
        assert!(merge_override(&mut base, &overlay).is_err());
    }
}
