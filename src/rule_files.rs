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

/// Parse a rule file. Accepts either a plain one-rule-per-line list or a YAML
/// document with a `rules:` / `+rules:` sequence (the format used by override
/// snippets), so pasted Clash Party rule blocks work unchanged.
pub fn parse_rules(text: &str) -> Vec<String> {
    if let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(text) {
        match value {
            serde_yaml::Value::Sequence(sequence) => {
                return sequence
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect();
            }
            serde_yaml::Value::Mapping(mapping) => {
                for key in ["+rules", "rules"] {
                    if let Some(serde_yaml::Value::Sequence(sequence)) =
                        mapping.get(serde_yaml::Value::String(key.to_string()))
                    {
                        return sequence
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect();
                    }
                }
                // A YAML mapping without rules is not a rule file; do not
                // reinterpret its keys as rule lines.
                return Vec::new();
            }
            _ => {}
        }
    }
    text.lines()
        .map(str::trim)
        .map(|line| line.strip_prefix("- ").unwrap_or(line))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(ToString::to_string)
        .collect()
}

/// Concatenate enabled files in list order. Returns the rules and the number of
/// enabled files that contributed at least one rule.
pub fn enabled_rules(files: &[RuleFile]) -> (Vec<String>, usize) {
    let mut rules = Vec::new();
    let mut contributing = 0;
    for file in files.iter().filter(|file| file.enabled) {
        let parsed = parse_rules(&file.content);
        if !parsed.is_empty() {
            contributing += 1;
        }
        rules.extend(parsed);
    }
    (rules, contributing)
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
    fn enabled_files_concatenate_in_order() {
        let files = vec![
            RuleFile {
                id: "a".into(),
                name: "A".into(),
                enabled: true,
                content: "DOMAIN,a.com,DIRECT\n".into(),
                updated: None,
            },
            RuleFile {
                id: "b".into(),
                name: "B".into(),
                enabled: false,
                content: "DOMAIN,b.com,DIRECT\n".into(),
                updated: None,
            },
            RuleFile {
                id: "c".into(),
                name: "C".into(),
                enabled: true,
                content: "DOMAIN,c.com,Proxy\n".into(),
                updated: None,
            },
        ];
        let (rules, count) = enabled_rules(&files);
        assert_eq!(rules, vec!["DOMAIN,a.com,DIRECT", "DOMAIN,c.com,Proxy"]);
        assert_eq!(count, 2);
    }
}
