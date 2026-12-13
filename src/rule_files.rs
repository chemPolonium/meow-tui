//! Multiple named rule files managed by the TUI.
//!
//! The manifest keeps names, order and enabled flags; the actual rules live in
//! `<app_dir>/rule-files/<id>.txt` so they remain ordinary editable files.
//! Enabled files are concatenated in list order and replace the live rules.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub struct RuleFile {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub content: String,
    pub updated: Option<i64>,
}

impl RuleFile {
    pub fn rule_count(&self) -> usize {
        parse_rules(&self.content).len()
    }
}

#[derive(Serialize, Deserialize)]
struct Meta {
    id: String,
    name: String,
    enabled: bool,
}

pub fn dir() -> PathBuf {
    crate::app_dir().join("rule-files")
}

fn manifest_path() -> PathBuf {
    crate::app_dir().join("rule-files.json")
}

fn content_path(id: &str) -> PathBuf {
    dir().join(format!("{id}.txt"))
}

pub fn load() -> Vec<RuleFile> {
    let Ok(text) = std::fs::read_to_string(manifest_path()) else {
        return Vec::new();
    };
    let Ok(metas) = serde_json::from_str::<Vec<Meta>>(&text) else {
        return Vec::new();
    };
    metas
        .into_iter()
        .map(|meta| {
            let path = content_path(&meta.id);
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            let updated = std::fs::metadata(&path)
                .ok()
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs() as i64);
            RuleFile {
                id: meta.id,
                name: meta.name,
                enabled: meta.enabled,
                content,
                updated,
            }
        })
        .collect()
}

pub fn save_meta(files: &[RuleFile]) -> Result<()> {
    let metas: Vec<Meta> = files
        .iter()
        .map(|file| Meta {
            id: file.id.clone(),
            name: file.name.clone(),
            enabled: file.enabled,
        })
        .collect();
    let text = serde_json::to_string_pretty(&metas)?;
    if let Some(parent) = manifest_path().parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(manifest_path(), text).context("写入规则文件索引失败")
}

pub fn write_content(file: &RuleFile) -> Result<()> {
    std::fs::create_dir_all(dir()).context("创建规则文件目录失败")?;
    std::fs::write(content_path(&file.id), &file.content)
        .with_context(|| format!("写入规则文件「{}」失败", file.name))
}

pub fn remove_content(id: &str) {
    let _ = std::fs::remove_file(content_path(id));
}

pub fn new_id(files: &[RuleFile]) -> String {
    let base = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut candidate = format!("{base:x}");
    let mut suffix = 0;
    while files.iter().any(|file| file.id == candidate) || content_path(&candidate).exists() {
        suffix += 1;
        candidate = format!("{base:x}-{suffix}");
    }
    candidate
}

pub fn validate_name(files: &[RuleFile], name: &str, except: Option<&str>) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("名称不能为空");
    }
    if name.chars().count() > 60 {
        bail!("名称过长（最多 60 个字符）");
    }
    let except = except.unwrap_or("");
    if files
        .iter()
        .any(|file| file.id != except && file.name.eq_ignore_ascii_case(name))
    {
        bail!("规则文件「{name}」已存在");
    }
    Ok(name.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleMode {
    Replace,
    Prepend,
    Append,
}

impl RuleMode {
    pub fn label(self) -> &'static str {
        match self {
            RuleMode::Replace => "替换",
            RuleMode::Prepend => "前置",
            RuleMode::Append => "追加",
        }
    }
}

/// Parse a rule file and its merge mode. YAML `+rules:` prepends, `rules+:`
/// appends, `rules:`/a bare sequence/plain text replaces.
pub fn parse_rule_set(text: &str) -> (RuleMode, Vec<String>) {
    if let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(text) {
        match value {
            serde_yaml::Value::Sequence(sequence) => {
                return (RuleMode::Replace, rule_strings(&sequence));
            }
            serde_yaml::Value::Mapping(mapping) => {
                for (key, mode) in [
                    ("+rules", RuleMode::Prepend),
                    ("rules+", RuleMode::Append),
                    ("rules", RuleMode::Replace),
                ] {
                    if let Some(serde_yaml::Value::Sequence(sequence)) =
                        mapping.get(serde_yaml::Value::String(key.to_string()))
                    {
                        return (mode, rule_strings(sequence));
                    }
                }
                // A YAML mapping without rules is not a rule file; do not
                // reinterpret its keys as rule lines.
                return (RuleMode::Replace, Vec::new());
            }
            _ => {}
        }
    }
    (RuleMode::Replace, line_rules(text))
}

fn rule_strings(sequence: &[serde_yaml::Value]) -> Vec<String> {
    sequence
        .iter()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect()
}

fn line_rules(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .map(|line| line.strip_prefix("- ").unwrap_or(line))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(ToString::to_string)
        .collect()
}

pub fn parse_rules(text: &str) -> Vec<String> {
    parse_rule_set(text).1
}

pub fn rule_mode(text: &str) -> RuleMode {
    parse_rule_set(text).0
}

/// Apply enabled files to `base` in list order. Returns the resulting rules, the
/// rules added by prepend/append files (used to recover the base after external
/// edits), and the number of files that contributed rules.
pub fn apply_files(base: &[String], files: &[RuleFile]) -> (Vec<String>, Vec<String>, usize) {
    let mut rules = base.to_vec();
    let mut contributed = Vec::new();
    let mut contributing = 0;
    for file in files.iter().filter(|file| file.enabled) {
        let (mode, parsed) = parse_rule_set(&file.content);
        if parsed.is_empty() {
            continue;
        }
        contributing += 1;
        match mode {
            RuleMode::Replace => {
                rules = parsed;
                contributed.clear();
            }
            RuleMode::Prepend => {
                let mut merged = parsed.clone();
                merged.extend(rules);
                rules = merged;
                contributed.extend(parsed);
            }
            RuleMode::Append => {
                rules.extend(parsed.iter().cloned());
                contributed.extend(parsed);
            }
        }
    }
    (rules, contributed, contributing)
}

pub fn remove_contributed(rules: &mut Vec<String>, contributed: &[String]) {
    for rule in contributed {
        if let Some(index) = rules.iter().position(|item| item == rule) {
            rules.remove(index);
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuleState {
    pub base: Vec<String>,
    pub applied: Vec<String>,
    pub contributed: Vec<String>,
}

fn state_path() -> PathBuf {
    crate::app_dir().join("rule-state.json")
}

pub fn load_state() -> RuleState {
    let Ok(text) = std::fs::read_to_string(state_path()) else {
        return RuleState::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save_state(state: &RuleState) -> Result<()> {
    let text = serde_json::to_string_pretty(state)?;
    if let Some(parent) = state_path().parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(state_path(), text).context("写入规则基线失败")
}

/// Read the current `rules:` sequence from a config file.
pub fn rules_from_config(path: &std::path::Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
        return Vec::new();
    };
    value
        .get("rules")
        .and_then(serde_yaml::Value::as_sequence)
        .map(|sequence| rule_strings(sequence))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_yaml_rule_lines() {
        let text = "# comment\n\nDOMAIN,a.com,DIRECT\n- DOMAIN,b.com,Proxy\n  # indented comment\n";
        assert_eq!(
            parse_rules(text),
            vec!["DOMAIN,a.com,DIRECT", "DOMAIN,b.com,Proxy"]
        );
    }

    #[test]
    fn parses_override_yaml_rule_blocks() {
        let text =
            "# from override\n+rules:\n  - DOMAIN,a.com,DIRECT\n  - DOMAIN-SUFFIX,b.com,Proxy\n";
        assert_eq!(
            parse_rules(text),
            vec!["DOMAIN,a.com,DIRECT", "DOMAIN-SUFFIX,b.com,Proxy"]
        );
    }

    #[test]
    fn ignores_non_rule_yaml_mappings() {
        assert!(parse_rules("dns!:\n  enable: false\n").is_empty());
        assert!(parse_rules("proxies:\n  - {name: demo}\n").is_empty());
    }

    #[test]
    fn detects_prepend_append_and_replace_modes() {
        assert_eq!(
            parse_rule_set("+rules:\n  - DOMAIN,a.com,DIRECT\n"),
            (RuleMode::Prepend, vec!["DOMAIN,a.com,DIRECT".to_string()])
        );
        assert_eq!(
            parse_rule_set("rules+:\n  - DOMAIN,b.com,DIRECT\n").0,
            RuleMode::Append
        );
        assert_eq!(
            parse_rule_set("rules:\n  - DOMAIN,c.com,DIRECT\n").0,
            RuleMode::Replace
        );
        assert_eq!(parse_rule_set("DOMAIN,d.com,DIRECT\n").0, RuleMode::Replace);
    }

    #[test]
    fn applies_prepend_append_and_replace_to_a_base() {
        let base = vec!["MATCH,DIRECT".to_string()];
        let files = vec![
            RuleFile {
                id: "a".into(),
                name: "A".into(),
                enabled: true,
                content: "+rules:\n  - DOMAIN,a.com,DIRECT\n".into(),
                updated: None,
            },
            RuleFile {
                id: "b".into(),
                name: "B".into(),
                enabled: true,
                content: "rules+:\n  - DOMAIN,b.com,Proxy\n".into(),
                updated: None,
            },
            RuleFile {
                id: "c".into(),
                name: "C".into(),
                enabled: false,
                content: "rules:\n  - DOMAIN,c.com,DIRECT\n".into(),
                updated: None,
            },
        ];
        let (rules, contributed, count) = apply_files(&base, &files);
        assert_eq!(
            rules,
            vec!["DOMAIN,a.com,DIRECT", "MATCH,DIRECT", "DOMAIN,b.com,Proxy"]
        );
        assert_eq!(
            contributed,
            vec!["DOMAIN,a.com,DIRECT", "DOMAIN,b.com,Proxy"]
        );
        assert_eq!(count, 2);

        let mut current = rules;
        remove_contributed(&mut current, &contributed);
        assert_eq!(current, base);
    }
}
