use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// Number of log lines kept in memory for the TUI log view.
pub const LOG_CAPACITY: usize = 1_000;

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub time: String,
    pub level: &'static str,
    pub target: String,
    pub message: String,
}

fn utc_hms(now: SystemTime) -> String {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
        % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        (seconds % 3_600) / 60,
        seconds % 60
    )
}

pub type LogStore = Arc<Mutex<VecDeque<LogEntry>>>;

pub fn new_store() -> LogStore {
    Arc::new(Mutex::new(VecDeque::with_capacity(LOG_CAPACITY)))
}

const LOG_TAIL_BYTES: u64 = 512 * 1024;

fn log_files_in(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("meow-tui.log"))
        })
        .collect();
    // Daily files are named `meow-tui.log.YYYY-MM-DD`; lexical descending
    // is newest-first.
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    files
}

fn log_files() -> Vec<PathBuf> {
    log_files_in(&crate::app_dir().join("logs"))
}

fn parse_log_line(line: &str) -> Option<LogEntry> {
    let line = line.trim_end_matches('\r');
    if line.is_empty() {
        return None;
    }
    let (stamp, rest) = line.split_once(' ')?;
    if !stamp.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let rest = rest.trim_start();
    let (level, rest) = rest.split_once(' ')?;
    let level = match level {
        "TRACE" | "DEBUG" => "DEBUG",
        "INFO" => "INFO",
        "WARN" => "WARN",
        "ERROR" => "ERROR",
        _ => return None,
    };
    let rest = rest.trim_start();
    let (target, message) = rest.split_once(": ").unwrap_or(("meow", rest));
    let time = stamp
        .get(11..19)
        .filter(|value| value.contains(':'))
        .unwrap_or("")
        .to_string();
    Some(LogEntry {
        time,
        level,
        target: target.to_string(),
        message: message.to_string(),
    })
}

fn parse_log_lines(bytes: &[u8]) -> Vec<LogEntry> {
    let text = String::from_utf8_lossy(bytes);
    let mut entries = Vec::new();
    for line in text.lines() {
        if let Some(entry) = parse_log_line(line) {
            entries.push(entry);
        } else if let Some(last) = entries.last_mut() {
            // A wrapped/continuation line belongs to the previous event.
            last.message.push('\n');
            last.message.push_str(line);
        }
    }
    entries
}

fn read_tail(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if start > 0 {
        if let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
            bytes.drain(..=newline);
        }
    }
    Ok(bytes)
}

/// Most recent daemon log entries across the daily files, oldest first.
pub fn recent_daemon_entries(limit: usize) -> Vec<LogEntry> {
    let mut result: Vec<LogEntry> = Vec::new();
    for path in log_files() {
        if result.len() >= limit {
            break;
        }
        if fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0) == 0 {
            continue;
        }
        let Ok(bytes) = read_tail(&path) else {
            continue;
        };
        let entries = parse_log_lines(&bytes);
        let need = limit.saturating_sub(result.len());
        let skip = entries.len().saturating_sub(need);
        let mut older: Vec<LogEntry> = entries.into_iter().skip(skip).collect();
        older.append(&mut result);
        result = older;
    }
    result
}

/// Incremental reader for the daemon's daily log file.
pub struct LogTail {
    dir: PathBuf,
    path: PathBuf,
    offset: u64,
    pending: Vec<u8>,
}

impl LogTail {
    pub fn open() -> Option<Self> {
        let dir = crate::app_dir().join("logs");
        let path = log_files_in(&dir).into_iter().next()?;
        let offset = fs::metadata(&path).ok()?.len();
        Some(Self {
            dir,
            path,
            offset,
            pending: Vec::new(),
        })
    }

    pub fn poll(&mut self) -> Vec<LogEntry> {
        if let Some(newest) = log_files_in(&self.dir).into_iter().next() {
            if newest != self.path {
                self.path = newest;
                self.offset = 0;
                self.pending.clear();
            }
        }
        let len = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        if len < self.offset {
            self.offset = 0;
            self.pending.clear();
        }
        if len == self.offset {
            return Vec::new();
        }
        let Ok(mut file) = fs::File::open(&self.path) else {
            return Vec::new();
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        self.offset = len;
        self.pending.extend_from_slice(&bytes);

        let mut entries = Vec::new();
        while let Some(newline) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=newline).collect();
            let line = &line[..line.len().saturating_sub(1)];
            let text = String::from_utf8_lossy(line);
            if let Some(entry) = parse_log_line(&text) {
                entries.push(entry);
            } else if let Some(last) = entries.last_mut() {
                last.message.push('\n');
                last.message.push_str(&text);
            }
        }
        entries
    }
}

/// A tiny tracing layer that keeps the newest log lines for the TUI.
///
/// meow-api also installs its own `LogBroadcastLayer`; both layers can coexist.
pub struct TuiLogLayer {
    store: LogStore,
}

impl TuiLogLayer {
    pub fn new(store: LogStore) -> Self {
        Self { store }
    }
}

impl<S: Subscriber> Layer<S> for TuiLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        if visitor.message.is_empty() {
            return;
        }

        let level = match *event.metadata().level() {
            tracing::Level::TRACE | tracing::Level::DEBUG => "DEBUG",
            tracing::Level::INFO => "INFO",
            tracing::Level::WARN => "WARN",
            tracing::Level::ERROR => "ERROR",
        };

        let entry = LogEntry {
            time: utc_hms(SystemTime::now()),
            level,
            target: event.metadata().target().to_string(),
            message: visitor.message,
        };

        if let Ok(mut store) = self.store.lock() {
            store.push_back(entry);
            while store.len() > LOG_CAPACITY {
                store.pop_front();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tracing_file_lines() {
        let entry = parse_log_line(
            "2026-12-04T06:38:24.854801Z  INFO meow_tunnel::tcp: 127.0.0.1:50157 --> example.com:443 match DIRECT",
        )
        .unwrap();
        assert_eq!(entry.time, "06:38:24");
        assert_eq!(entry.level, "INFO");
        assert_eq!(entry.target, "meow_tunnel::tcp");
        assert!(entry.message.contains("example.com"));
        assert!(parse_log_line("2026-12-04T06:38:24Z  WARN meow: disk").is_some());
        assert!(parse_log_line("not a tracing line").is_none());
    }

    #[test]
    fn log_tail_reads_appended_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meow-tui.log.2026-12-04");
        fs::write(&path, "2026-12-04T06:38:24Z  INFO meow: first\n").unwrap();
        let mut tail = LogTail {
            dir: dir.path().to_path_buf(),
            path: path.clone(),
            offset: 0,
            pending: Vec::new(),
        };
        let entries = tail.poll();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "first");

        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        use std::io::Write as _;
        writeln!(file, "2026-12-04T06:38:25Z  WARN meow: second").unwrap();
        let entries = tail.poll();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].level, "WARN");
        assert_eq!(entries[0].message, "second");
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: String,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else if self.message.is_empty() {
            self.message = format!("{}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else if self.message.is_empty() {
            self.message = format!("{}={value}", field.name());
        }
    }
}
