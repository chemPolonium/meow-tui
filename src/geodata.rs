//! GeoIP / ASN / GeoSite data files and their update mechanism.
//!
//! meow-rs resolves these under `meow_common::set_home_dir` (the TUI uses
//! `%APPDATA%\meow-tui`). Its config loader already downloads missing files
//! that a rule references; this module additionally keeps the common files
//! present even when the current rule set does not use them, and provides the
//! TUI's status/update view plus the periodic auto-update loop.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use meow_config::geodata::{download_and_replace, parse_geodata, GeodataEgress};
use meow_config::raw::RawConfig;
use meow_config::GeoDataConfig;
use tracing::{info, warn};

#[derive(Clone, Debug)]
pub struct GeoFile {
    pub label: &'static str,
    pub path: PathBuf,
    pub url: String,
    pub exists: bool,
    pub size: u64,
    pub modified: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct GeoStatus {
    pub files: Vec<GeoFile>,
    pub auto_update: bool,
    pub interval_hours: u32,
}

impl Default for GeoStatus {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            auto_update: true,
            interval_hours: 24,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct UpdateReport {
    pub updated: Vec<String>,
    pub errors: Vec<String>,
}

impl UpdateReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn summary(&self) -> String {
        if !self.errors.is_empty() {
            return format!(
                "GeoData: {} 成功，{} 失败（{}）",
                self.updated.len(),
                self.errors.len(),
                self.errors.first().cloned().unwrap_or_default()
            );
        }
        if self.updated.is_empty() {
            "GeoData 已是最新".to_string()
        } else {
            format!("GeoData 已更新: {}", self.updated.join(", "))
        }
    }
}

struct LoadedGeo {
    geo: GeoDataConfig,
    auto_update: bool,
}

fn load(config_path: &Path) -> LoadedGeo {
    let raw = std::fs::read_to_string(config_path)
        .ok()
        .and_then(|text| meow_config::parse_raw_yaml(&text).ok());
    let geo = raw
        .as_ref()
        .and_then(|raw| parse_geodata(raw).ok())
        .unwrap_or_default();
    // Absent `geodata` / `geo-auto-update` means "on" for the TUI: the point
    // of this module is to make the default databases available. An explicit
    // `false` still disables the periodic refresh.
    let auto_update = raw.as_ref().and_then(explicit_auto_update).unwrap_or(true);
    LoadedGeo { geo, auto_update }
}

fn explicit_auto_update(raw: &RawConfig) -> Option<bool> {
    raw.geodata
        .as_ref()
        .and_then(|geo| geo.auto_update)
        .or(raw.geo_auto_update)
}

fn geoip_path(geo: &GeoDataConfig) -> PathBuf {
    geo.mmdb_path
        .clone()
        .unwrap_or_else(meow_config::default_geoip_path)
}

fn asn_path(geo: &GeoDataConfig) -> PathBuf {
    geo.asn_path
        .clone()
        .unwrap_or_else(meow_config::default_asn_path)
}

fn geosite_path(geo: &GeoDataConfig) -> PathBuf {
    if let Some(path) = &geo.geosite_path {
        return path.clone();
    }
    let dir = meow_config::meow_config_dir();
    if let Some(path) = existing_case_insensitive(&dir, &["geosite.mrs", "geosite.dat"]) {
        return path;
    }
    geosite_update_path(geo)
}

/// Destination for a download. Kept separate from [`geosite_path`] so an
/// existing `geosite.mrs` is never overwritten with the `.dat` payload.
fn geosite_update_path(geo: &GeoDataConfig) -> PathBuf {
    if let Some(path) = &geo.geosite_path {
        return path.clone();
    }
    let dir = meow_config::meow_config_dir();
    if geo.geosite_url.to_ascii_lowercase().ends_with(".mrs") {
        dir.join("geosite.mrs")
    } else {
        dir.join("geosite.dat")
    }
}

fn existing_case_insensitive(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    let files: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.iter().find_map(|want| {
        files
            .iter()
            .find(|name| name.eq_ignore_ascii_case(want))
            .map(|name| dir.join(name))
    })
}

fn file(label: &'static str, path: PathBuf, url: String) -> GeoFile {
    let meta = std::fs::metadata(&path).ok();
    let modified = meta
        .as_ref()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64);
    GeoFile {
        label,
        exists: meta.is_some(),
        size: meta.map(|meta| meta.len()).unwrap_or(0),
        modified,
        path,
        url,
    }
}

pub fn status(config_path: &Path) -> GeoStatus {
    let loaded = load(config_path);
    let geo = &loaded.geo;
    GeoStatus {
        files: vec![
            file(
                "Country.mmdb (GeoIP)",
                geoip_path(geo),
                geo.mmdb_url.clone(),
            ),
            file(
                "GeoLite2-ASN.mmdb (ASN)",
                asn_path(geo),
                geo.asn_url.clone(),
            ),
            file(
                "geosite (GeoSite)",
                geosite_path(geo),
                geo.geosite_url.clone(),
            ),
        ],
        auto_update: loaded.auto_update,
        interval_hours: geo.auto_update_interval.max(1),
    }
}

async fn update_with(geo: &GeoDataConfig, only_missing: bool) -> UpdateReport {
    let files = [
        file("Country.mmdb", geoip_path(geo), geo.mmdb_url.clone()),
        file("GeoLite2-ASN.mmdb", asn_path(geo), geo.asn_url.clone()),
        file("geosite", geosite_update_path(geo), geo.geosite_url.clone()),
    ];
    let mut report = UpdateReport::default();
    for entry in files {
        if only_missing && entry.exists {
            continue;
        }
        info!("geodata: 更新 {} ← {}", entry.path.display(), entry.url);
        match download_and_replace(&entry.url, &entry.path, &GeodataEgress::Direct).await {
            Ok(()) => report.updated.push(entry.label.to_string()),
            Err(error) => report.errors.push(format!("{}: {error:#}", entry.label)),
        }
    }
    report
}

/// Update all three databases, whether or not they already exist.
pub async fn update_all(config_path: &Path) -> UpdateReport {
    update_with(&load(config_path).geo, false).await
}

/// Start the kernel-lifetime geodata worker.
///
/// Missing files are fetched once at startup; when auto-update is enabled
/// (the default when the key is absent), all files are refreshed every
/// configured interval. The worker lives on the kernel runtime, so it also
/// keeps running under `meow-tui daemon`.
pub fn spawn_auto_update(config_path: PathBuf) {
    // Unit/integration tests must not touch the network or the user's real
    // database directory.
    if cfg!(test) || std::env::var_os("MEOW_TUI_NO_GEODATA_UPDATE").is_some() {
        return;
    }
    let loaded = load(&config_path);
    if !loaded.auto_update {
        return;
    }
    tokio::spawn(async move {
        let initial = update_with(&loaded.geo, true).await;
        if !initial.errors.is_empty() {
            warn!("geodata: 初次下载失败: {}", initial.summary());
        } else if !initial.updated.is_empty() {
            info!("geodata: 初次下载完成: {}", initial.updated.join(", "));
        }
        let interval = Duration::from_secs(
            u64::from(loaded.geo.auto_update_interval.max(1)).saturating_mul(3_600),
        );
        // A failed first fetch (blocked CDN, boot-time network race) retries
        // every five minutes; a successful scheduled pass returns to the
        // configured interval.
        let mut delay = if initial.errors.is_empty() {
            interval
        } else {
            Duration::from_secs(300)
        };
        loop {
            tokio::time::sleep(delay).await;
            let report = update_with(&loaded.geo, false).await;
            if report.errors.is_empty() {
                info!("geodata: 自动更新完成: {}", report.updated.join(", "));
                delay = interval;
            } else {
                warn!("geodata: 自动更新失败: {}", report.summary());
                delay = Duration::from_secs(300);
            }
        }
    });
}

pub fn print_status(config_path: &Path) -> Result<()> {
    let geo = status(config_path);
    println!(
        "GeoData 自动更新: {}{}",
        if geo.auto_update { "开启" } else { "关闭" },
        if geo.auto_update {
            format!("（{} 小时）", geo.interval_hours)
        } else {
            String::new()
        }
    );
    for file in &geo.files {
        println!(
            "  {:<24} {:<6} {:>10}  {}",
            file.label,
            if file.exists { "已安装" } else { "缺失" },
            if file.exists {
                crate::api::human_bytes(file.size as i64)
            } else {
                "—".to_string()
            },
            file.path.display()
        );
        println!("    URL: {}", file.url);
        if let Some(modified) = file.modified {
            println!("    更新: {}", relative_time(modified));
        }
    }
    Ok(())
}

pub fn update_cli(config_path: &Path) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let report = runtime.block_on(update_all(config_path));
    println!("{}", report.summary());
    for error in &report.errors {
        eprintln!("  - {error}");
    }
    if report.is_ok() {
        Ok(())
    } else {
        bail!("部分 GeoData 更新失败")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_update_defaults_on_and_explicit_false_wins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, "mode: rule\n").unwrap();
        assert!(status(&path).auto_update);

        std::fs::write(&path, "geodata:\n  auto-update: false\n").unwrap();
        assert!(!status(&path).auto_update);

        std::fs::write(&path, "geo-auto-update: true\ngeo-update-interval: 6\n").unwrap();
        let status = status(&path);
        assert!(status.auto_update);
        assert_eq!(status.interval_hours, 6);
    }

    #[test]
    fn update_report_summary_mentions_failures() {
        let mut report = UpdateReport::default();
        report.updated.push("Country.mmdb".into());
        report.errors.push("geosite: timeout".into());
        assert!(!report.is_ok());
        assert!(report.summary().contains("1 成功"));
        assert!(report.summary().contains("timeout"));
    }
}

fn relative_time(seconds: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let delta = (now - seconds).max(0);
    if delta < 60 {
        "刚刚".to_string()
    } else if delta < 3_600 {
        format!("{} 分钟前", delta / 60)
    } else if delta < 86_400 {
        format!("{} 小时前", delta / 3_600)
    } else {
        format!("{} 天前", delta / 86_400)
    }
}
