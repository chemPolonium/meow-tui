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
}
