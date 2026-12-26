pub mod modal;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use crossterm::event::EventStream;
use crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use futures::StreamExt;
use meow_api::log_stream::LogMessage;
use ratatui::layout::Rect;
use ratatui::widgets::TableState;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc};

use crate::api::config_edit::{load_yaml, yaml_string};
use crate::api::subscription::{CertVerifyMode, ProxyTlsMode, SubscriptionMeta};
use crate::api::{
    human_bytes, proxy_provider_rows, rule_provider_rows, AddSubscription, Connection, Connections,
    GroupBody, MeowClient, ProviderRow, ProxyGroup, RuleRow, Subscription,
};
use crate::core::log::{LogEntry, LogStore, TuiLogLayer, LOG_CAPACITY};
use crate::core::{self, CoreEvent, Kernel, KernelInfo, ListenerInfo};
use crate::form::{
    apply_dns, apply_geodata, apply_kernel, apply_sniffer, dns_form, geodata_form, kernel_form,
    sniffer_form, Field, FieldKind, FormState,
};
use crate::rule_files;
use crate::ui;

pub use modal::{
    ConfirmAction, ConfirmModal, FormAction, FormModal, InfoModal, Modal, RuleFilesModal,
    YamlEditorModal,
};

const DEFAULT_DELAY_URL: &str = "http://www.gstatic.com/generate_204";
const DELAY_TIMEOUT_MS: u16 = 5_000;
const GROUP_MIN_CELL_WIDTH: usize = 24;

pub fn group_columns_for_width(width: usize) -> usize {
    (width / GROUP_MIN_CELL_WIDTH).clamp(1, 6)
}

pub fn group_allows_manual_selection(group_type: &str) -> bool {
    group_type.eq_ignore_ascii_case("select")
}

fn is_legacy_default_group(group: &ProxyGroup) -> bool {
    group.name == "Proxy"
        && group.group_type.eq_ignore_ascii_case("select")
        && group.proxies.len() == 1
        && group.proxies[0].eq_ignore_ascii_case("DIRECT")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Subscriptions,
    Groups,
    Rules,
    Resources,
    Connections,
    Kernel,
    Dns,
    Sniffer,
    Logs,
}

impl Tab {
    pub const ALL: [Tab; 10] = [
        Tab::Overview,
        Tab::Subscriptions,
        Tab::Groups,
        Tab::Rules,
        Tab::Resources,
        Tab::Connections,
        Tab::Kernel,
        Tab::Dns,
        Tab::Sniffer,
        Tab::Logs,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Overview => "概览",
            Tab::Subscriptions => "订阅",
            Tab::Groups => "代理组",
            Tab::Rules => "规则",
            Tab::Resources => "资源",
            Tab::Connections => "连接",
            Tab::Kernel => "内核",
            Tab::Dns => "DNS",
            Tab::Sniffer => "嗅探",
            Tab::Logs => "日志",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0)
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or(Tab::Overview)
    }
}

#[derive(Clone, Debug)]
pub enum CoreState {
    Starting,
    Running {
        api_base: String,
        secret: Option<String>,
        listeners: Vec<ListenerInfo>,
    },
    Failed(String),
    Stopped,
}

impl CoreState {
    pub fn is_running(&self) -> bool {
        matches!(self, CoreState::Running { .. })
    }

    pub fn label(&self) -> &'static str {
        match self {
            CoreState::Starting => "启动中",
            CoreState::Running { .. } => "运行中",
            CoreState::Failed(_) => "启动失败",
            CoreState::Stopped => "已停止",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Overview {
    pub mode: String,
    pub log_level: String,
    pub mixed_port: u16,
    pub http_port: u16,
    pub socks_port: u16,
    pub tproxy_port: u16,
    pub allow_lan: bool,
    pub controller: String,
    pub sniffing: bool,
    pub upload_total: i64,
    pub download_total: i64,
    pub up_speed: f64,
    pub down_speed: f64,
    pub memory: u64,
    pub conn_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupRow {
    Group { name: String },
    Member { group: String, member: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnSort {
    Server,
    Download,
    Upload,
    Time,
    Target,
}

impl ConnSort {
    pub fn label(self) -> &'static str {
        match self {
            ConnSort::Server => "默认",
            ConnSort::Download => "下载↓",
            ConnSort::Upload => "上传↓",
            ConnSort::Time => "时间↓",
            ConnSort::Target => "目标↑",
        }
    }

    pub fn next(self) -> Self {
        match self {
            ConnSort::Server => ConnSort::Download,
            ConnSort::Download => ConnSort::Upload,
            ConnSort::Upload => ConnSort::Time,
            ConnSort::Time => ConnSort::Target,
            ConnSort::Target => ConnSort::Server,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevelFilter {
    All,
    Info,
    Warn,
    Error,
}

impl LogLevelFilter {
    pub fn label(self) -> &'static str {
        match self {
            LogLevelFilter::All => "全部",
            LogLevelFilter::Info => "INFO+",
            LogLevelFilter::Warn => "WARN+",
            LogLevelFilter::Error => "ERROR",
        }
    }

    pub fn next(self) -> Self {
        match self {
            LogLevelFilter::All => LogLevelFilter::Info,
            LogLevelFilter::Info => LogLevelFilter::Warn,
            LogLevelFilter::Warn => LogLevelFilter::Error,
            LogLevelFilter::Error => LogLevelFilter::All,
        }
    }

    pub fn matches(self, level: &str) -> bool {
        match self {
            LogLevelFilter::All => true,
            LogLevelFilter::Info => matches!(level, "INFO" | "WARN" | "ERROR"),
            LogLevelFilter::Warn => matches!(level, "WARN" | "ERROR"),
            LogLevelFilter::Error => level == "ERROR",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelayState {
    Testing,
    Ok(u16),
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Ok,
    Err,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub at: Instant,
}

pub enum Event {
    Configs(Value),
    Subscriptions(Vec<Subscription>),
    Groups(Vec<ProxyGroup>),
    Rules(Vec<RuleRow>),
    ProxyProviders(Vec<ProviderRow>),
    RuleProviders(Vec<ProviderRow>),
    Connections(Connections),
    Detail(String),
    GroupDelay {
        members: Vec<String>,
        results: HashMap<String, u16>,
    },
    NodeDelay {
        node: String,
        delay: Option<u16>,
        error: Option<String>,
    },
    DelayError {
        members: Vec<String>,
        error: String,
    },
    SubscriptionsRefreshed {
        ok: usize,
        total: usize,
        errors: Vec<String>,
    },
    GeoDataUpdated(crate::geodata::UpdateReport),
    Success(String),
    Saved,
    Error(String),
    KernelReady(u64, Kernel),
    DaemonStarted(Result<crate::daemon::DaemonState, String>),
    DaemonStartedForRestart(DaemonRestartOutcome),
    DaemonStopped(Result<(), String>),
    AutostartChanged(Result<bool, String>),
}

/// Result of stopping and restarting the attached background daemon.
pub enum DaemonRestartOutcome {
    Restarted(crate::daemon::DaemonState),
    /// The old daemon stopped, but starting the replacement failed.
    StartFailed(String),
    /// Stopping the old daemon failed; `still_running` is the old daemon if
    /// it is still healthy enough to keep using.
    StopFailed {
        error: String,
        still_running: Option<crate::daemon::DaemonState>,
    },
}

pub struct App {
    pub tab: Tab,
    pub should_quit: bool,
    pub screen: Rect,
    pub toast: Option<Toast>,
    pub config_path: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub log_store: LogStore,
    pub log_tx: broadcast::Sender<LogMessage>,

    core_tx: std_mpsc::Sender<CoreEvent>,
    core_rx: std_mpsc::Receiver<CoreEvent>,
    pub kernel: Option<Kernel>,
    pub core: CoreState,
    pub daemon_attached: bool,
    pub daemon_state: Option<crate::daemon::DaemonState>,
    pub daemon_busy: bool,
    pub autostart: bool,
    daemon_switching: bool,
    pub client: Option<MeowClient>,

    event_tx: mpsc::UnboundedSender<Event>,
    event_rx: mpsc::UnboundedReceiver<Event>,
    pub modal: Option<Modal>,

    pub subscriptions: Vec<Subscription>,
    pub sub_state: TableState,
    pub sub_filter: String,
    pub subscription_meta: HashMap<String, SubscriptionMeta>,

    pub groups: Vec<ProxyGroup>,
    pub group_state: TableState,
    pub group_filter: String,
    pub sort_members_by_delay: bool,
    pub expanded_groups: HashSet<String>,
    pub group_scroll: usize,
    pub group_view_height: usize,
    pub group_view_width: usize,
    pub group_view_x: usize,
    pub group_columns: usize,
    pub list_view_height: usize,
    groups_initialized: bool,
    pub delays: HashMap<String, DelayState>,

    pub rules: Vec<RuleRow>,
    pub rule_state: TableState,
    pub rule_filter: String,

    pub proxy_providers: Vec<ProviderRow>,
    pub proxy_provider_state: TableState,
    pub rule_providers: Vec<ProviderRow>,
    pub rule_provider_state: TableState,
    pub resource_section: usize,
    pub geodata: crate::geodata::GeoStatus,
    pub geodata_busy: bool,

    pub connections: Connections,
    pub conn_state: TableState,
    pub conn_filter: String,
    pub conn_sort: ConnSort,

    pub log_filter: String,
    pub log_level: LogLevelFilter,

    pub kernel_form: FormState,
    pub dns_form: FormState,
    pub sniffer_form: FormState,
    pub geodata_form: FormState,
    inline_edit: Option<InlineEdit>,
    pub settings_dirty: bool,
    dirty_pages: HashSet<SettingsPage>,
    settings_save_pending: Option<SettingsPage>,

    pub overview: Overview,
    pub log_scroll: usize,
    pub log_paused: bool,
    pub log_snapshot: Option<Vec<LogEntry>>,
    log_tail: Option<crate::core::log::LogTail>,
    last_log_poll: Instant,
    pub started_at: Instant,
    /// Monotonic UI tick (one step per ~180 ms) used for marquee scrolling.
    pub ui_tick: u64,
    /// Which settings row the current marquee belongs to, and the tick when it
    /// was selected, so a new row starts its description from the beginning.
    pub hint_key: (u8, usize),
    pub hint_epoch: u64,

    last_conn_fetch: Instant,
    last_config_fetch: Instant,
    last_list_fetch: Instant,
    last_sub_scan: Instant,
    last_geodata_fetch: Instant,
    sub_last_attempt: HashMap<String, i64>,
    conn_inflight: bool,
    config_inflight: bool,
    restarting: bool,
    /// Bumped for every kernel spawn so a delayed `KernelReady` from an older
    /// restart can never install itself over the current kernel.
    kernel_gen: u64,
    traffic_prev: Option<(Instant, i64, i64)>,
    pub traffic_up: VecDeque<u64>,
    pub traffic_down: VecDeque<u64>,
}

impl App {
    pub fn new(
        config_path: PathBuf,
        home_dir: Option<PathBuf>,
        log_store: LogStore,
        log_tx: broadcast::Sender<LogMessage>,
    ) -> Self {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (core_tx, core_rx) = std_mpsc::channel();

        if let Some(state) = crate::daemon::running_state() {
            let config_path = PathBuf::from(&state.config);
            let core = CoreState::Running {
                api_base: state.api_base.clone(),
                secret: state.secret.clone(),
                listeners: state.listeners.clone(),
            };
            let mut app = Self::build(
                config_path,
                home_dir,
                log_store,
                log_tx,
                event_tx,
                event_rx,
                core_tx,
                core_rx,
                None,
                core,
            );
            app.daemon_attached = true;
            if let Some(home) = state.home.as_ref() {
                app.home_dir = Some(PathBuf::from(home));
            }
            app.daemon_state = Some(state.clone());
            app.client = MeowClient::new(state.api_base.clone(), state.secret.clone()).ok();
            app.autostart = crate::daemon::autostart_installed();
            app.started_at = instant_from_epoch(state.started_at);
            app.load_daemon_logs();
            app.toast_ok(format!("已连接到后台内核 · {}", state.api_base));
            app.reload_forms();
            app.refresh_all();
            return app;
        }

        let kernel = core::spawn_kernel(config_path.clone(), log_tx.clone(), core_tx.clone());
        let mut app = Self::build(
            config_path,
            home_dir,
            log_store,
            log_tx,
            event_tx,
            event_rx,
            core_tx,
            core_rx,
            Some(kernel),
            CoreState::Starting,
        );
        app.autostart = crate::daemon::autostart_installed();
        app
    }

    #[cfg(test)]
    pub fn for_test(config_path: PathBuf) -> Self {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (core_tx, core_rx) = std_mpsc::channel();
        let (log_tx, _) = broadcast::channel(32);
        let log_store = crate::core::log::new_store();
        let mut app = Self::build(
            config_path,
            None,
            log_store,
            log_tx,
            event_tx,
            event_rx,
            core_tx,
            core_rx,
            None,
            CoreState::Stopped,
        );
        app.seed_demo();
        app
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        config_path: PathBuf,
        home_dir: Option<PathBuf>,
        log_store: LogStore,
        log_tx: broadcast::Sender<LogMessage>,
        event_tx: mpsc::UnboundedSender<Event>,
        event_rx: mpsc::UnboundedReceiver<Event>,
        core_tx: std_mpsc::Sender<CoreEvent>,
        core_rx: std_mpsc::Receiver<CoreEvent>,
        kernel: Option<Kernel>,
        core: CoreState,
    ) -> Self {
        let yaml = load_yaml(&config_path)
            .unwrap_or_else(|_| serde_yaml::Value::Mapping(serde_yaml::Mapping::new()));
        let geodata = crate::geodata::status(&config_path);

        let now = Instant::now();
        Self {
            tab: Tab::Overview,
            should_quit: false,
            screen: Rect::new(0, 0, 0, 0),
            toast: Some(Toast {
                text: "正在启动内嵌 meow-rs 内核…".into(),
                kind: ToastKind::Info,
                at: now,
            }),
            config_path,
            home_dir,
            log_store,
            log_tx,
            core_tx,
            core_rx,
            kernel,
            core,
            daemon_attached: false,
            daemon_state: None,
            daemon_busy: false,
            autostart: false,
            daemon_switching: false,
            client: None,
            event_tx,
            event_rx,
            modal: None,
            subscriptions: Vec::new(),
            sub_state: table_state(0),
            sub_filter: String::new(),
            subscription_meta: HashMap::new(),
            groups: Vec::new(),
            group_state: table_state(0),
            group_filter: String::new(),
            sort_members_by_delay: false,
            expanded_groups: HashSet::new(),
            group_scroll: 0,
            group_view_height: 0,
            group_view_width: 79,
            group_view_x: 1,
            group_columns: 1,
            list_view_height: 0,
            groups_initialized: false,
            delays: HashMap::new(),
            rules: Vec::new(),
            rule_state: table_state(0),
            rule_filter: String::new(),
            proxy_providers: Vec::new(),
            proxy_provider_state: table_state(0),
            rule_providers: Vec::new(),
            rule_provider_state: table_state(0),
            resource_section: 0,
            geodata,
            geodata_busy: false,
            connections: Connections::default(),
            conn_state: table_state(0),
            conn_filter: String::new(),
            conn_sort: ConnSort::Server,
            log_filter: String::new(),
            log_level: LogLevelFilter::All,
            kernel_form: kernel_form(&yaml),
            dns_form: dns_form(&yaml),
            sniffer_form: sniffer_form(&yaml),
            geodata_form: geodata_form(&yaml),
            inline_edit: None,
            settings_dirty: false,
            dirty_pages: HashSet::new(),
            settings_save_pending: None,
            overview: Overview {
                mode: "—".into(),
                log_level: "—".into(),
                controller: "—".into(),
                ..Default::default()
            },
            log_scroll: 0,
            log_paused: false,
            log_snapshot: None,
            log_tail: None,
            last_log_poll: now - Duration::from_secs(10),
            started_at: now,
            ui_tick: 0,
            hint_key: (u8::MAX, 0),
            hint_epoch: 0,
            last_conn_fetch: now - Duration::from_secs(10),
            last_config_fetch: now - Duration::from_secs(10),
            last_list_fetch: now - Duration::from_secs(10),
            last_sub_scan: now - Duration::from_secs(15),
            last_geodata_fetch: now - Duration::from_secs(10),
            sub_last_attempt: HashMap::new(),
            conn_inflight: false,
            config_inflight: false,
            restarting: false,
            kernel_gen: 0,
            traffic_prev: None,
            traffic_up: VecDeque::with_capacity(90),
            traffic_down: VecDeque::with_capacity(90),
        }
    }

    pub async fn run(mut self) -> Result<()> {
        let mut terminal = ui::init_terminal()?;
        let mut events = EventStream::new();
        let mut ticker = tokio::time::interval(Duration::from_millis(180));

        let result = self.run_loop(&mut terminal, &mut events, &mut ticker).await;
        ui::restore_terminal(&mut terminal)?;
        self.shutdown().await;
        result
    }

    async fn run_loop(
        &mut self,
        terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
        events: &mut EventStream,
        ticker: &mut tokio::time::Interval,
    ) -> Result<()> {
        loop {
            terminal.draw(|frame| ui::draw(frame, self))?;

            tokio::select! {
                _ = ticker.tick() => {}
                maybe = events.next() => {
                    match maybe {
                        Some(Ok(TermEvent::Key(key))) if key.kind != KeyEventKind::Release => {
                            self.handle_key(key);
                        }
                        Some(Ok(TermEvent::Mouse(mouse))) => {
                            self.handle_mouse(mouse);
                        }
                        Some(Ok(TermEvent::Paste(text))) => {
                            self.handle_paste(text);
                        }
                        Some(Ok(TermEvent::Resize(_, _))) => {}
                        Some(Ok(_)) => {}
                        Some(Err(e)) => self.toast_err(format!("终端事件错误: {e}")),
                        None => break,
                    }
                }
            }

            self.on_tick();
            if self.should_quit {
                break;
            }
        }
        Ok(())
    }

    async fn shutdown(&mut self) {
        if let Some(mut kernel) = self.kernel.take() {
            let _ = tokio::task::spawn_blocking(move || kernel.stop()).await;
        }
    }

    fn spawn_request<F>(&self, future: F)
    where
        F: std::future::Future<Output = Event> + Send + 'static,
    {
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(future.await);
        });
    }

    fn on_tick(&mut self) {
        self.ui_tick = self.ui_tick.wrapping_add(1);
        while let Ok(event) = self.core_rx.try_recv() {
            self.handle_core_event(event);
        }
        while let Ok(event) = self.event_rx.try_recv() {
            self.handle_event(event);
        }
        if let Some(toast) = &self.toast {
            if toast.at.elapsed() > Duration::from_secs(8) {
                self.toast = None;
            }
        }
        self.poll_daemon_logs();
        self.auto_refresh();
    }

    /// Seed the in-memory log view from the daemon's daily log file and start
    /// following appended lines. The TUI process has its own tracing store;
    /// daemon logs live in another process and are only visible through this
    /// file.
    fn load_daemon_logs(&mut self) {
        let entries = crate::core::log::recent_daemon_entries(LOG_CAPACITY);
        if let Ok(mut store) = self.log_store.lock() {
            // When switching from the embedded kernel or restarting the
            // daemon, replace the in-memory view with the daemon's latest
            // file-backed entries instead of appending a duplicated history.
            store.clear();
            for entry in entries {
                store.push_back(entry);
                while store.len() > LOG_CAPACITY {
                    store.pop_front();
                }
            }
        }
        self.log_tail = crate::core::log::LogTail::open();
        self.last_log_poll = Instant::now();
    }

    fn poll_daemon_logs(&mut self) {
        if self.last_log_poll.elapsed() < Duration::from_millis(350) {
            return;
        }
        self.last_log_poll = Instant::now();
        let Some(tail) = self.log_tail.as_mut() else {
            return;
        };
        let entries = tail.poll();
        if entries.is_empty() {
            return;
        }
        if let Ok(mut store) = self.log_store.lock() {
            for entry in entries {
                store.push_back(entry);
                while store.len() > LOG_CAPACITY {
                    store.pop_front();
                }
            }
        }
    }

    fn handle_core_event(&mut self, event: CoreEvent) {
        match event {
            CoreEvent::Started(info) => self.on_kernel_started(info),
            CoreEvent::Failed(message) => {
                self.restarting = false;
                self.core = CoreState::Failed(message.clone());
                self.toast_err(format!("内核启动失败: {message}"));
            }
            CoreEvent::Stopped => {
                if matches!(self.core, CoreState::Failed(_)) || self.daemon_switching {
                    return;
                }
                if !self.core.is_running() {
                    self.core = if self.restarting {
                        CoreState::Starting
                    } else {
                        CoreState::Stopped
                    };
                }
            }
        }
    }

    fn on_kernel_started(&mut self, info: KernelInfo) {
        self.reset_traffic();
        self.log_tail = None;
        self.daemon_attached = false;
        self.daemon_state = None;
        self.daemon_switching = false;
        if !crate::daemon::listeners_ready(&info.listeners) {
            let details = info
                .listeners
                .iter()
                .filter(|listener| !listener.bound)
                .map(|listener| format!("{} {}:{}", listener.name, listener.listen, listener.port))
                .collect::<Vec<_>>()
                .join(", ");
            let message = if details.is_empty() {
                "没有可用监听器".to_string()
            } else {
                format!("监听端口启动失败（可能被其他代理占用）: {details}")
            };
            self.core = CoreState::Failed(message.clone());
            self.client = None;
            self.restarting = false;
            self.toast_err(message);
            if let Some(mut kernel) = self.kernel.take() {
                let _ = tokio::task::spawn_blocking(move || kernel.stop());
            }
            return;
        }
        let client = MeowClient::new(info.api_base.clone(), info.secret.clone()).ok();
        self.client = client;
        self.core = CoreState::Running {
            api_base: info.api_base.clone(),
            secret: info.secret.clone(),
            listeners: info.listeners.clone(),
        };
        self.restarting = false;
        self.started_at = Instant::now();
        self.toast_ok(format!("meow-rs 内核已启动 · {}", info.api_base));
        self.reload_forms();
        self.refresh_all();
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Configs(value) => {
                self.config_inflight = false;
                self.apply_configs(&value);
                if self.modal.is_none() && self.inline_edit.is_none() && !self.settings_dirty {
                    self.reload_forms();
                }
            }
            Event::Subscriptions(items) => {
                self.subscriptions = items;
                let len = self.filtered_subscriptions().len();
                clamp_table(&mut self.sub_state, len);
            }
            Event::Groups(items) => {
                let mut items = items;
                // Older meow-tui default configs shipped a `Proxy` select
                // group containing only DIRECT. Once a subscription adds real
                // groups it is just visual noise, so hide it while other
                // groups exist. The config itself is left untouched.
                if items.len() > 1 {
                    items.retain(|group| !is_legacy_default_group(group));
                }
                self.groups = items;
                if !self.groups_initialized {
                    if let Some(name) = self
                        .filtered_groups()
                        .first()
                        .map(|group| group.name.clone())
                    {
                        self.expanded_groups.insert(name);
                        self.groups_initialized = true;
                    }
                }
                let len = self.group_rows().len();
                clamp_table(&mut self.group_state, len);
                let height = self.group_view_height.max(1);
                self.group_scroll = self.group_scroll.min(len.saturating_sub(height));
            }
            Event::Rules(items) => {
                self.rules = items;
                let len = self.filtered_rules().len();
                clamp_table(&mut self.rule_state, len);
            }
            Event::ProxyProviders(items) => {
                self.proxy_providers = items;
                clamp_table(&mut self.proxy_provider_state, self.proxy_providers.len());
            }
            Event::RuleProviders(items) => {
                self.rule_providers = items;
                clamp_table(&mut self.rule_provider_state, self.rule_providers.len());
            }
            Event::Connections(connections) => {
                self.conn_inflight = false;
                self.update_traffic(connections.upload_total, connections.download_total);
                self.overview.upload_total = connections.upload_total;
                self.overview.download_total = connections.download_total;
                self.overview.memory = connections.memory;
                self.overview.conn_count = connections.connections.len();
                self.connections = connections;
                let filtered = self.filtered_connections().len();
                clamp_table(&mut self.conn_state, filtered);
            }
            Event::Detail(body) => {
                self.modal = Some(Modal::Info(InfoModal {
                    title: "连接详情".into(),
                    body,
                    scroll: 0,
                }));
            }
            Event::GroupDelay { members, results } => {
                let total = members.len();
                let mut ok = 0;
                for member in members {
                    if let Some(delay) = results.get(&member).copied() {
                        self.delays.insert(member, DelayState::Ok(delay));
                        ok += 1;
                    } else {
                        self.delays.insert(member, DelayState::Failed);
                    }
                }
                self.toast_ok(format!("测速完成：{ok}/{total} 个节点可用"));
            }
            Event::NodeDelay { node, delay, error } => match delay {
                Some(delay) => {
                    self.delays.insert(node.clone(), DelayState::Ok(delay));
                    self.toast_ok(format!("「{node}」延迟 {delay} ms"));
                }
                None => {
                    self.delays.insert(node.clone(), DelayState::Failed);
                    self.toast_err(format!(
                        "「{node}」测速失败{}",
                        error.map(|error| format!(": {error}")).unwrap_or_default()
                    ));
                }
            },
            Event::DelayError { members, error } => {
                for member in members {
                    self.delays.insert(member, DelayState::Failed);
                }
                self.toast_err(format!("组测速失败: {error}"));
            }
            Event::SubscriptionsRefreshed { ok, total, errors } => {
                if errors.is_empty() {
                    self.toast_ok(format!("已刷新全部订阅：{ok}/{total} 成功"));
                } else {
                    self.toast_err(format!(
                        "订阅刷新：{ok}/{total} 成功，{} 个失败（{}）",
                        errors.len(),
                        errors.first().cloned().unwrap_or_default()
                    ));
                }
                self.refresh_all();
            }
            Event::GeoDataUpdated(report) => {
                self.geodata_busy = false;
                self.geodata = crate::geodata::status(&self.config_path);
                if report.is_ok() {
                    self.toast_ok(format!("{}；重启内核后重新加载数据库", report.summary()));
                } else {
                    self.toast_err(report.summary());
                }
            }
            Event::Success(message) => {
                if let Some(page) = self.settings_save_pending.take() {
                    self.dirty_pages.remove(&page);
                    self.settings_dirty = !self.dirty_pages.is_empty();
                }
                self.toast_ok(message);
                // meow-rs' group/rule mutations only swap the live document;
                // persist it so the next restart sees the same state. The
                // subscription endpoints already save, so this is a no-op
                // (or a rewrite of the same document) for them.
                if let Some(client) = self.client.clone() {
                    let tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        match client.save_config().await {
                            Ok(()) => {
                                let _ = tx.send(Event::Saved);
                            }
                            Err(e) => {
                                let _ = tx.send(Event::Error(format!(
                                    "运行状态已变更，但保存配置失败: {e:#}"
                                )));
                            }
                        }
                    });
                }
                self.refresh_all();
            }
            Event::Saved => {
                if !self.settings_dirty && self.inline_edit.is_none() && self.modal.is_none() {
                    self.reload_forms();
                }
                self.refresh_all();
            }
            Event::Error(message) => {
                self.conn_inflight = false;
                self.config_inflight = false;
                self.settings_save_pending = None;
                self.toast_err(message);
            }
            Event::KernelReady(generation, kernel) => {
                if generation != self.kernel_gen {
                    // A newer restart has already been requested; dropping the
                    // handle signals its kernel thread to stop.
                    return;
                }
                self.kernel = Some(kernel);
                // The kernel thread can report `Started` before this event is
                // processed. Never push an already-running kernel back to
                // "starting" — that used to leave the UI stuck on 启动中.
                if !self.core.is_running() {
                    self.core = CoreState::Starting;
                    self.client = None;
                    self.toast_info("内核重启中…");
                }
            }
            Event::DaemonStarted(Ok(state)) => {
                self.reset_traffic();
                self.daemon_busy = false;
                self.daemon_switching = false;
                self.restarting = false;
                self.daemon_attached = true;
                self.client = MeowClient::new(state.api_base.clone(), state.secret.clone()).ok();
                self.core = CoreState::Running {
                    api_base: state.api_base.clone(),
                    secret: state.secret.clone(),
                    listeners: state.listeners.clone(),
                };
                self.daemon_state = Some(state.clone());
                self.started_at = instant_from_epoch(state.started_at);
                self.load_daemon_logs();
                self.toast_ok(format!("已切换到后台内核 · {}", state.api_base));
                self.reload_forms();
                self.refresh_all();
            }
            Event::DaemonStarted(Err(error)) => {
                self.daemon_busy = false;
                self.daemon_switching = false;
                self.log_tail = None;
                self.daemon_attached = false;
                self.daemon_state = None;
                self.client = None;
                self.core = CoreState::Stopped;
                self.restart_kernel();
                self.toast_err(format!("后台内核启动失败，已切回内嵌模式: {error}"));
            }
            Event::DaemonStartedForRestart(outcome) => match outcome {
                DaemonRestartOutcome::Restarted(state) => {
                    self.reset_traffic();
                    self.daemon_busy = false;
                    self.daemon_switching = false;
                    self.restarting = false;
                    self.daemon_attached = true;
                    self.daemon_state = Some(state.clone());
                    self.client =
                        MeowClient::new(state.api_base.clone(), state.secret.clone()).ok();
                    self.core = CoreState::Running {
                        api_base: state.api_base.clone(),
                        secret: state.secret.clone(),
                        listeners: state.listeners.clone(),
                    };
                    self.started_at = instant_from_epoch(state.started_at);
                    self.load_daemon_logs();
                    self.toast_ok(format!("后台内核已重启 · {}", state.api_base));
                    self.reload_forms();
                    self.refresh_all();
                }
                DaemonRestartOutcome::StartFailed(error) => {
                    self.daemon_busy = false;
                    self.daemon_switching = false;
                    self.log_tail = None;
                    self.daemon_attached = false;
                    self.daemon_state = None;
                    self.client = None;
                    self.core = CoreState::Stopped;
                    self.restart_kernel();
                    self.toast_err(format!("后台内核重启失败，已切回内嵌模式: {error}"));
                }
                DaemonRestartOutcome::StopFailed {
                    error,
                    still_running,
                } => match still_running {
                    Some(state) => {
                        self.daemon_busy = false;
                        self.daemon_switching = false;
                        self.restarting = false;
                        self.daemon_attached = true;
                        self.client =
                            MeowClient::new(state.api_base.clone(), state.secret.clone()).ok();
                        self.core = CoreState::Running {
                            api_base: state.api_base.clone(),
                            secret: state.secret.clone(),
                            listeners: state.listeners.clone(),
                        };
                        self.daemon_state = Some(state);
                        self.toast_err(format!("重启后台内核失败，仍连接原后台内核: {error}"));
                    }
                    None => {
                        self.daemon_busy = false;
                        self.daemon_switching = false;
                        self.log_tail = None;
                        self.daemon_attached = false;
                        self.daemon_state = None;
                        self.client = None;
                        self.core = CoreState::Stopped;
                        self.restart_kernel();
                        self.toast_err(format!("停止后台内核失败，已切回内嵌模式: {error}"));
                    }
                },
            },
            Event::DaemonStopped(Ok(())) => {
                self.daemon_busy = false;
                self.log_tail = None;
                self.daemon_attached = false;
                self.daemon_state = None;
                self.client = None;
                self.core = CoreState::Stopped;
                self.restart_kernel();
                self.toast_info("后台内核已停止，已切回内嵌模式");
            }
            Event::DaemonStopped(Err(error)) => {
                self.daemon_busy = false;
                self.toast_err(format!("停止后台内核失败: {error}"));
            }
            Event::AutostartChanged(Ok(installed)) => {
                self.daemon_busy = false;
                self.autostart = installed;
                if installed {
                    self.toast_ok("已注册登录自启动；下次登录会自动启动后台内核");
                } else {
                    self.toast_ok("已移除登录自启动");
                }
            }
            Event::AutostartChanged(Err(error)) => {
                self.daemon_busy = false;
                self.toast_err(format!("更新自启动设置失败: {error}"));
            }
        }
    }

    fn apply_configs(&mut self, value: &Value) {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let number = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0) as u16;
        let boolean = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);

        self.overview.mode = text("mode");
        self.overview.log_level = text("log-level");
        self.overview.mixed_port = number("mixed-port");
        self.overview.http_port = number("port");
        self.overview.socks_port = number("socks-port");
        self.overview.tproxy_port = number("tproxy-port");
        self.overview.allow_lan = boolean("allow-lan");
        self.overview.controller = text("external-controller");
        self.overview.sniffing = boolean("sniffing");
    }

    fn reload_forms(&mut self) {
        let Ok(yaml) = load_yaml(&self.config_path) else {
            return;
        };
        let kernel_selected = self.kernel_form.selected;
        let dns_selected = self.dns_form.selected;
        let sniffer_selected = self.sniffer_form.selected;
        let geodata_selected = self.geodata_form.selected;
        let kernel_view = (self.kernel_form.scroll, self.kernel_form.follow);
        let dns_view = (self.dns_form.scroll, self.dns_form.follow);
        let sniffer_view = (self.sniffer_form.scroll, self.sniffer_form.follow);
        let geodata_view = (self.geodata_form.scroll, self.geodata_form.follow);
        self.kernel_form = kernel_form(&yaml);
        self.dns_form = dns_form(&yaml);
        self.sniffer_form = sniffer_form(&yaml);
        self.geodata_form = geodata_form(&yaml);
        restore_selection(&mut self.kernel_form, kernel_selected);
        restore_selection(&mut self.dns_form, dns_selected);
        restore_selection(&mut self.sniffer_form, sniffer_selected);
        restore_selection(&mut self.geodata_form, geodata_selected);
        self.kernel_form.scroll = kernel_view.0;
        self.kernel_form.follow = kernel_view.1;
        self.dns_form.scroll = dns_view.0;
        self.dns_form.follow = dns_view.1;
        self.sniffer_form.scroll = sniffer_view.0;
        self.sniffer_form.follow = sniffer_view.1;
        self.geodata_form.scroll = geodata_view.0;
        self.geodata_form.follow = geodata_view.1;
        self.reload_subscription_meta();
    }

    fn reload_subscription_meta(&mut self) {
        let Ok(text) = std::fs::read_to_string(&self.config_path) else {
            return;
        };
        let Ok(raw) = meow_config::parse_raw_yaml(&text) else {
            return;
        };
        self.subscription_meta = crate::api::subscription::subscription_meta(&raw)
            .into_iter()
            .collect();
    }

    pub fn filtered_subscriptions(&self) -> Vec<&Subscription> {
        let filter = self.sub_filter.trim().to_lowercase();
        self.subscriptions
            .iter()
            .filter(|subscription| {
                filter.is_empty()
                    || subscription.name.to_lowercase().contains(&filter)
                    || subscription.url.to_lowercase().contains(&filter)
            })
            .collect()
    }

    pub fn selected_subscription(&self) -> Option<&Subscription> {
        self.sub_state
            .selected()
            .and_then(|index| self.filtered_subscriptions().get(index).copied())
    }

    pub fn filtered_groups(&self) -> Vec<&ProxyGroup> {
        let filter = self.group_filter.trim().to_lowercase();
        self.groups
            .iter()
            .filter(|group| {
                filter.is_empty()
                    || group.name.to_lowercase().contains(&filter)
                    || group.group_type.to_lowercase().contains(&filter)
                    || group
                        .now
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&filter)
                    || group
                        .proxies
                        .iter()
                        .any(|member| member.to_lowercase().contains(&filter))
            })
            .collect()
    }

    pub fn group_rows(&self) -> Vec<GroupRow> {
        let mut rows = Vec::new();
        for group in self.filtered_groups() {
            rows.push(GroupRow::Group {
                name: group.name.clone(),
            });
            if self.expanded_groups.contains(&group.name) {
                for member in self.ordered_group_members(group) {
                    rows.push(GroupRow::Member {
                        group: group.name.clone(),
                        member,
                    });
                }
            }
        }
        rows
    }

    pub fn group_visual_rows(&self) -> Vec<Vec<usize>> {
        let rows = self.group_rows();
        let columns = self.group_columns.max(1);
        let mut visual = Vec::new();
        let mut index = 0;
        while index < rows.len() {
            match &rows[index] {
                GroupRow::Group { .. } => {
                    visual.push(vec![index]);
                    index += 1;
                }
                GroupRow::Member { group, .. } => {
                    let group_name = group.clone();
                    let mut chunk = Vec::new();
                    while index < rows.len() && chunk.len() < columns {
                        match &rows[index] {
                            GroupRow::Member { group, .. } if group == &group_name => {
                                chunk.push(index);
                                index += 1;
                            }
                            _ => break,
                        }
                    }
                    visual.push(chunk);
                }
            }
        }
        visual
    }

    pub fn selected_group_row(&self) -> Option<GroupRow> {
        self.group_state
            .selected()
            .and_then(|index| self.group_rows().get(index).cloned())
    }

    pub fn selected_group(&self) -> Option<&ProxyGroup> {
        let name = match self.selected_group_row()? {
            GroupRow::Group { name } => name,
            GroupRow::Member { group, .. } => group,
        };
        self.groups.iter().find(|group| group.name == name)
    }

    pub fn ordered_group_members(&self, group: &ProxyGroup) -> Vec<String> {
        let mut members = group.proxies.clone();
        if self.sort_members_by_delay {
            members.sort_by_key(|member| match self.delays.get(member) {
                Some(DelayState::Ok(ms)) => (0, *ms),
                Some(DelayState::Testing) => (1, 0),
                Some(DelayState::Failed) => (3, 0),
                None => (2, 0),
            });
        }
        members
    }

    pub fn filtered_rules(&self) -> Vec<&RuleRow> {
        let filter = self.rule_filter.trim().to_lowercase();
        self.rules
            .iter()
            .filter(|rule| {
                filter.is_empty()
                    || rule.rule_type.to_lowercase().contains(&filter)
                    || rule.payload.to_lowercase().contains(&filter)
                    || rule.proxy.to_lowercase().contains(&filter)
            })
            .collect()
    }

    pub fn selected_rule(&self) -> Option<&RuleRow> {
        self.rule_state
            .selected()
            .and_then(|index| self.filtered_rules().get(index).copied())
    }

    pub fn filtered_log_entries(&self) -> Vec<LogEntry> {
        let filter = self.log_filter.trim().to_lowercase();
        let Ok(store) = self.log_store.lock() else {
            return Vec::new();
        };
        store
            .iter()
            .filter(|entry| {
                self.log_level.matches(entry.level)
                    && (filter.is_empty()
                        || entry.message.to_lowercase().contains(&filter)
                        || entry.target.to_lowercase().contains(&filter))
            })
            .cloned()
            .collect()
    }

    pub fn filtered_connections(&self) -> Vec<&Connection> {
        let filter = self.conn_filter.trim().to_lowercase();
        let mut items: Vec<&Connection> = self
            .connections
            .connections
            .iter()
            .filter(|connection| {
                filter.is_empty()
                    || connection.title().to_lowercase().contains(&filter)
                    || connection.chain().to_lowercase().contains(&filter)
                    || connection.rule.to_lowercase().contains(&filter)
                    || connection.metadata.host.to_lowercase().contains(&filter)
            })
            .collect();
        match self.conn_sort {
            ConnSort::Server => {}
            ConnSort::Download => items.sort_by(|a, b| b.download.cmp(&a.download)),
            ConnSort::Upload => items.sort_by(|a, b| b.upload.cmp(&a.upload)),
            ConnSort::Time => items.sort_by(|a, b| b.start.cmp(&a.start)),
            ConnSort::Target => items.sort_by(|a, b| a.title().cmp(&b.title())),
        }
        items
    }

    pub fn selected_connection(&self) -> Option<&Connection> {
        let filtered = self.filtered_connections();
        self.conn_state
            .selected()
            .and_then(|index| filtered.get(index).copied())
    }

    fn reset_traffic(&mut self) {
        self.traffic_prev = None;
        self.traffic_up.clear();
        self.traffic_down.clear();
        self.overview.up_speed = 0.0;
        self.overview.down_speed = 0.0;
    }

    fn update_traffic(&mut self, upload: i64, download: i64) {
        let now = Instant::now();
        let Some((at, previous_upload, previous_download)) = self.traffic_prev else {
            self.traffic_prev = Some((now, upload, download));
            return;
        };
        let seconds = now.duration_since(at).as_secs_f64();
        if seconds < 0.25 {
            return;
        }
        let upload_speed = (upload - previous_upload).max(0) as f64 / seconds;
        let download_speed = (download - previous_download).max(0) as f64 / seconds;
        self.overview.up_speed = upload_speed;
        self.overview.down_speed = download_speed;
        self.traffic_up.push_back(upload_speed.round() as u64);
        self.traffic_down.push_back(download_speed.round() as u64);
        while self.traffic_up.len() > 90 {
            self.traffic_up.pop_front();
        }
        while self.traffic_down.len() > 90 {
            self.traffic_down.pop_front();
        }
        self.traffic_prev = Some((now, upload, download));
    }

    fn auto_refresh(&mut self) {
        if self.tab == Tab::Resources
            && self.resource_section == 0
            && self.last_geodata_fetch.elapsed() >= Duration::from_secs(5)
        {
            self.last_geodata_fetch = Instant::now();
            self.geodata = crate::geodata::status(&self.config_path);
        }
        if !self.core.is_running() || self.client.is_none() {
            return;
        }
        let interval = if matches!(self.tab, Tab::Overview | Tab::Connections) {
            Duration::from_millis(800)
        } else {
            Duration::from_millis(2_200)
        };
        if !self.conn_inflight && self.last_conn_fetch.elapsed() >= interval {
            self.fetch_connections();
        }
        if !self.config_inflight && self.last_config_fetch.elapsed() >= Duration::from_secs(6) {
            self.fetch_configs();
        }
        if self.last_list_fetch.elapsed() >= Duration::from_secs(20) {
            self.fetch_lists();
        }
        if self.last_sub_scan.elapsed() >= Duration::from_secs(15) {
            self.last_sub_scan = Instant::now();
            self.auto_refresh_subscriptions();
        }
    }

    fn auto_refresh_subscriptions(&mut self) {
        let now = crate::api::subscription::now_secs();
        let due: Vec<(String, SubscriptionMeta)> = self
            .subscriptions
            .iter()
            .filter_map(|subscription| {
                let interval = subscription.interval.unwrap_or(0);
                if interval < 15 {
                    return None;
                }
                let last_updated = subscription.last_updated.unwrap_or(0);
                if last_updated > 0 && now - last_updated < interval as i64 {
                    return None;
                }
                let last_attempt = self
                    .sub_last_attempt
                    .get(&subscription.name)
                    .copied()
                    .unwrap_or(0);
                if last_attempt > 0 && now - last_attempt < interval as i64 {
                    return None;
                }
                let meta = self
                    .subscription_meta
                    .get(&subscription.name)
                    .copied()
                    .unwrap_or_default();
                Some((subscription.name.clone(), meta))
            })
            .collect();

        for (name, meta) in due {
            self.sub_last_attempt.insert(name.clone(), now);
            self.spawn_subscription_refresh(name, meta);
        }
    }

    fn spawn_subscription_refresh(&mut self, name: String, meta: SubscriptionMeta) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let config_path = self.config_path.clone();
        self.spawn_request(async move {
            match client.refresh_subscription(&name).await {
                Ok(_) => {
                    if meta.proxy_tls == ProxyTlsMode::Follow
                        && meta.cert_verify == CertVerifyMode::Follow
                    {
                        Event::Success(format!("订阅「{name}」已刷新"))
                    } else {
                        match crate::api::subscription::set_subscription_tls(
                            &client,
                            &config_path,
                            &name,
                            meta.proxy_tls,
                            meta.cert_verify,
                        )
                        .await
                        {
                            Ok(()) => Event::Success(format!(
                                "订阅「{name}」已刷新（代理TLS: {} / 证书: {}）",
                                meta.proxy_tls.label(),
                                meta.cert_verify.label()
                            )),
                            Err(e) => Event::Error(format!(
                                "订阅「{name}」已刷新，但重新应用 TLS 设置失败: {e:#}"
                            )),
                        }
                    }
                }
                Err(e) => Event::Error(format!("刷新订阅「{name}」失败: {e:#}")),
            }
        });
    }

    pub fn refresh_all(&mut self) {
        self.geodata = crate::geodata::status(&self.config_path);
        self.fetch_configs();
        self.fetch_connections();
        self.fetch_lists();
    }

    pub fn refresh_current(&mut self) {
        match self.tab {
            Tab::Overview => {
                self.fetch_configs();
                self.fetch_connections();
            }
            Tab::Subscriptions => self.fetch_subscriptions(),
            Tab::Groups => self.fetch_groups(),
            Tab::Rules => self.fetch_rules(),
            Tab::Resources => {
                self.last_geodata_fetch = Instant::now();
                self.geodata = crate::geodata::status(&self.config_path);
                self.fetch_providers();
            }
            Tab::Connections => self.fetch_connections(),
            Tab::Kernel => {
                self.autostart = crate::daemon::autostart_installed();
                self.fetch_configs();
            }
            Tab::Dns | Tab::Sniffer => self.fetch_configs(),
            Tab::Logs => {}
        }
    }

    fn fetch_lists(&mut self) {
        self.last_list_fetch = Instant::now();
        self.fetch_subscriptions();
        self.fetch_groups();
        self.fetch_rules();
        self.fetch_providers();
    }

    fn fetch_configs(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.config_inflight = true;
        self.last_config_fetch = Instant::now();
        self.spawn_request(async move {
            match client.configs().await {
                Ok(value) => Event::Configs(value),
                Err(e) => Event::Error(format!("读取内核设置失败: {e:#}")),
            }
        });
    }

    fn fetch_connections(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.conn_inflight = true;
        self.last_conn_fetch = Instant::now();
        self.spawn_request(async move {
            match client.connections().await {
                Ok(value) => Event::Connections(value),
                Err(e) => Event::Error(format!("读取连接失败: {e:#}")),
            }
        });
    }

    fn fetch_subscriptions(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn_request(async move {
            match client.subscriptions().await {
                Ok(items) => Event::Subscriptions(items),
                Err(e) => Event::Error(format!("读取订阅失败: {e:#}")),
            }
        });
    }

    fn fetch_groups(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn_request(async move {
            match client.proxy_groups().await {
                Ok(items) => Event::Groups(items),
                Err(e) => Event::Error(format!("读取代理组失败: {e:#}")),
            }
        });
    }

    fn fetch_rules(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn_request(async move {
            match client.rules().await {
                Ok(items) => Event::Rules(items),
                Err(e) => Event::Error(format!("读取规则失败: {e:#}")),
            }
        });
    }

    fn fetch_providers(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let proxy_client = client.clone();
        self.spawn_request(async move {
            match proxy_client.proxy_providers().await {
                Ok(value) => Event::ProxyProviders(proxy_provider_rows(&value)),
                Err(e) => Event::Error(format!("读取代理资源失败: {e:#}")),
            }
        });
        self.spawn_request(async move {
            match client.rule_providers().await {
                Ok(value) => Event::RuleProviders(rule_provider_rows(&value)),
                Err(e) => Event::Error(format!("读取规则资源失败: {e:#}")),
            }
        });
    }

    pub fn toast_info(&mut self, message: impl Into<String>) {
        self.toast = Some(Toast {
            text: message.into(),
            kind: ToastKind::Info,
            at: Instant::now(),
        });
    }

    pub fn toast_ok(&mut self, message: impl Into<String>) {
        self.toast = Some(Toast {
            text: message.into(),
            kind: ToastKind::Ok,
            at: Instant::now(),
        });
    }

    pub fn toast_err(&mut self, message: impl Into<String>) {
        self.toast = Some(Toast {
            text: message.into(),
            kind: ToastKind::Err,
            at: Instant::now(),
        });
    }

    fn mark_settings_dirty(&mut self, page: SettingsPage) {
        self.dirty_pages.insert(page);
        self.settings_dirty = true;
    }

    fn settings_form(&self, page: SettingsPage) -> &FormState {
        match page {
            SettingsPage::Kernel => &self.kernel_form,
            SettingsPage::Dns => &self.dns_form,
            SettingsPage::Sniffer => &self.sniffer_form,
            SettingsPage::GeoData => &self.geodata_form,
        }
    }

    fn settings_form_mut(&mut self, page: SettingsPage) -> &mut FormState {
        match page {
            SettingsPage::Kernel => &mut self.kernel_form,
            SettingsPage::Dns => &mut self.dns_form,
            SettingsPage::Sniffer => &mut self.sniffer_form,
            SettingsPage::GeoData => &mut self.geodata_form,
        }
    }

    pub fn current_settings_dirty(&self) -> bool {
        settings_page_for_tab(self.tab).is_some_and(|page| self.dirty_pages.contains(&page))
    }

    pub fn inline_edit_value(&self) -> Option<(usize, String, String)> {
        let editor = self.inline_edit.as_ref()?;
        if settings_page_for_tab(self.tab)? != editor.page {
            return None;
        }
        let (before, after) = editor.edit.split();
        Some((editor.index, before, after))
    }

    fn start_setting_edit(&mut self, page: SettingsPage) {
        let (index, kind, value) = {
            let form = self.settings_form(page);
            let Some(field) = form.fields.get(form.selected) else {
                return;
            };
            (form.selected, field.kind.clone(), field.value.clone())
        };
        match kind {
            FieldKind::Bool | FieldKind::Enum(_) => {
                if let Some(field) = self.settings_form_mut(page).fields.get_mut(index) {
                    field.cycle(true);
                }
                self.mark_settings_dirty(page);
            }
            _ => {
                self.inline_edit = Some(InlineEdit {
                    page,
                    index,
                    edit: modal::TextEdit::new(&value),
                });
            }
        }
    }

    fn cycle_setting(&mut self, page: SettingsPage, forward: bool) {
        let mut changed = false;
        {
            let form = self.settings_form_mut(page);
            if let Some(field) = form.fields.get_mut(form.selected) {
                if matches!(field.kind, FieldKind::Bool | FieldKind::Enum(_)) {
                    field.cycle(forward);
                    changed = true;
                }
            }
        }
        if changed {
            self.mark_settings_dirty(page);
        }
    }

    fn apply_inline_edit(&mut self, editor: InlineEdit) {
        let value = editor.edit.value();
        let page = editor.page;
        let form = self.settings_form_mut(page);
        if let Some(field) = form.fields.get_mut(editor.index) {
            if field.value != value {
                field.value = value;
                self.mark_settings_dirty(page);
            }
        }
    }

    fn move_setting_selection(&mut self, page: SettingsPage, forward: bool) {
        let form = self.settings_form_mut(page);
        if forward {
            form.down();
        } else {
            form.up();
        }
    }

    fn handle_inline_edit_key(&mut self, key: KeyEvent) {
        let Some(mut editor) = self.inline_edit.take() else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c')) {
            self.apply_inline_edit(editor);
            self.request_quit();
            return;
        }
        if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            let page = editor.page;
            self.apply_inline_edit(editor);
            self.save_settings_page(page);
            return;
        }
        match key.code {
            KeyCode::Esc => {}
            KeyCode::Enter => self.apply_inline_edit(editor),
            KeyCode::Tab | KeyCode::Down => {
                let page = editor.page;
                self.apply_inline_edit(editor);
                self.move_setting_selection(page, true);
            }
            KeyCode::BackTab | KeyCode::Up => {
                let page = editor.page;
                self.apply_inline_edit(editor);
                self.move_setting_selection(page, false);
            }
            KeyCode::Left => {
                editor.edit.left();
                self.inline_edit = Some(editor);
            }
            KeyCode::Right => {
                editor.edit.right();
                self.inline_edit = Some(editor);
            }
            KeyCode::Home => {
                editor.edit.home();
                self.inline_edit = Some(editor);
            }
            KeyCode::End => {
                editor.edit.end();
                self.inline_edit = Some(editor);
            }
            KeyCode::Backspace => {
                editor.edit.backspace();
                self.inline_edit = Some(editor);
            }
            KeyCode::Delete => {
                editor.edit.delete();
                self.inline_edit = Some(editor);
            }
            KeyCode::Char(c) if !ctrl => {
                editor.edit.insert(c);
                self.inline_edit = Some(editor);
            }
            _ => self.inline_edit = Some(editor),
        }
    }

    fn save_settings_page(&mut self, page: SettingsPage) {
        let state = {
            let form = self.settings_form(page);
            FormState {
                fields: form.fields.clone(),
                selected: form.selected,
                scroll: form.scroll,
                follow: form.follow,
            }
        };
        if let Err(error) = self.save_settings_state(&state, page) {
            self.toast_err(format!("保存设置失败: {error:#}"));
        }
    }

    // ── Input ────────────────────────────────────────────────────────

    fn request_quit(&mut self) {
        if let Some(editor) = self.inline_edit.take() {
            self.apply_inline_edit(editor);
        }
        if self.settings_dirty {
            self.modal = Some(Modal::Confirm(ConfirmModal {
                title: "退出".into(),
                message: "有未保存的设置修改，退出后这些修改会丢失。确定退出吗？".into(),
                action: ConfirmAction::Quit,
            }));
        } else {
            self.should_quit = true;
        }
    }

    fn handle_paste(&mut self, text: String) {
        if let Some(Modal::YamlEditor(editor)) = &mut self.modal {
            editor.insert_text(&text);
            return;
        }
        if let Some(Modal::Form(form)) = &mut self.modal {
            if form.editing {
                for ch in text.chars().filter(|ch| *ch != '\r' && *ch != '\n') {
                    form.edit.insert(ch);
                }
            }
            return;
        }
        if let Some(editor) = &mut self.inline_edit {
            for ch in text.chars().filter(|ch| *ch != '\r' && *ch != '\n') {
                editor.edit.insert(ch);
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if self.modal.is_some() {
            self.handle_modal_key(key);
            return;
        }
        if self.inline_edit.is_some() {
            self.handle_inline_edit_key(key);
            return;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            if let Some(page) = settings_page_for_tab(self.tab) {
                self.save_settings_page(page);
            }
            return;
        }
        match key.code {
            KeyCode::Char('c') if ctrl => {
                self.request_quit();
                return;
            }
            KeyCode::Char('q') => {
                self.request_quit();
                return;
            }
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Info(help_modal()));
                return;
            }
            KeyCode::Tab => {
                self.tab = Tab::from_index((self.tab.index() + 1) % Tab::ALL.len());
                self.refresh_current();
                return;
            }
            KeyCode::BackTab => {
                let index = self.tab.index();
                self.tab = Tab::from_index((index + Tab::ALL.len() - 1) % Tab::ALL.len());
                self.refresh_current();
                return;
            }
            KeyCode::Char(ch @ '1'..='9') => {
                let index = ch as usize - '1' as usize;
                self.tab = Tab::from_index(index);
                self.refresh_current();
                return;
            }
            KeyCode::Char('0') => {
                self.tab = Tab::Logs;
                return;
            }
            KeyCode::Char('R') => {
                self.confirm_restart();
                return;
            }
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.confirm_restart();
                return;
            }
            KeyCode::Char('r') => {
                self.refresh_current();
                self.toast_info("正在刷新…");
                return;
            }
            _ => {}
        }

        match self.tab {
            Tab::Overview => self.handle_overview_key(key),
            Tab::Subscriptions => self.handle_subscriptions_key(key),
            Tab::Groups => self.handle_groups_key(key),
            Tab::Rules => self.handle_rules_key(key),
            Tab::Resources => self.handle_resources_key(key),
            Tab::Connections => self.handle_connections_key(key),
            Tab::Kernel => self.handle_settings_key(key, SettingsPage::Kernel),
            Tab::Dns => self.handle_settings_key(key, SettingsPage::Dns),
            Tab::Sniffer => self.handle_settings_key(key, SettingsPage::Sniffer),
            Tab::Logs => self.handle_logs_key(key),
        }
        if matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Home
                | KeyCode::End
        ) {
            self.ensure_current_list_visible();
        }
    }

    fn ensure_current_list_visible(&mut self) {
        let height = self.list_view_height.max(1);
        match self.tab {
            Tab::Subscriptions => {
                let len = self.filtered_subscriptions().len();
                ensure_table_visible(&mut self.sub_state, len, height);
            }
            Tab::Groups => self.ensure_group_selection_visible(),
            Tab::Rules => {
                let len = self.filtered_rules().len();
                ensure_table_visible(&mut self.rule_state, len, height);
            }
            Tab::Connections => {
                let len = self.filtered_connections().len();
                ensure_table_visible(&mut self.conn_state, len, height);
            }
            Tab::Resources => match self.resource_section {
                1 => ensure_table_visible(
                    &mut self.proxy_provider_state,
                    self.proxy_providers.len(),
                    height,
                ),
                2 => ensure_table_visible(
                    &mut self.rule_provider_state,
                    self.rule_providers.len(),
                    height,
                ),
                _ => {}
            },
            _ => {}
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.handle_scroll(-1),
            MouseEventKind::ScrollDown => self.handle_scroll(1),
            MouseEventKind::Down(MouseButton::Left) => self.handle_click(mouse.column, mouse.row),
            _ => {}
        }
    }

    fn handle_scroll(&mut self, direction: isize) {
        if let Some(editor) = self.inline_edit.take() {
            self.apply_inline_edit(editor);
        }
        if let Some(modal) = &mut self.modal {
            match modal {
                Modal::Form(form) => {
                    if form.editing {
                        form.commit_edit();
                    }
                    form.scroll_by(direction * 3);
                }
                Modal::Info(info) => {
                    if direction < 0 {
                        info.scroll = info.scroll.saturating_sub(3);
                    } else {
                        info.scroll = info.scroll.saturating_add(3);
                    }
                }
                Modal::YamlEditor(editor) => {
                    editor.scroll_by(direction * 3);
                }
                Modal::RuleFiles(manager) => {
                    manager.scroll_by(direction * 3);
                }
                _ => {}
            }
            return;
        }

        let height = self.list_view_height;
        match self.tab {
            Tab::Subscriptions => {
                let len = self.filtered_subscriptions().len();
                scroll_table(&mut self.sub_state, len, direction * 3, height);
            }
            Tab::Groups => self.scroll_groups(direction * 3),
            Tab::Rules => {
                let len = self.filtered_rules().len();
                scroll_table(&mut self.rule_state, len, direction * 3, height);
            }
            Tab::Resources => match self.resource_section {
                1 => scroll_table(
                    &mut self.proxy_provider_state,
                    self.proxy_providers.len(),
                    direction * 3,
                    height,
                ),
                2 => scroll_table(
                    &mut self.rule_provider_state,
                    self.rule_providers.len(),
                    direction * 3,
                    height,
                ),
                _ => {}
            },
            Tab::Connections => {
                let len = self.filtered_connections().len();
                scroll_table(&mut self.conn_state, len, direction * 3, height);
            }
            Tab::Kernel => {
                self.kernel_form
                    .scroll_by(direction * 3, self.list_view_height);
            }
            Tab::Dns => {
                self.dns_form
                    .scroll_by(direction * 3, self.list_view_height);
            }
            Tab::Sniffer => {
                self.sniffer_form
                    .scroll_by(direction * 3, self.list_view_height);
            }
            Tab::Logs => {
                if direction < 0 {
                    self.log_scroll = self.log_scroll.saturating_add(3);
                } else {
                    self.log_scroll = self.log_scroll.saturating_sub(3);
                }
            }
            Tab::Overview => {}
        }
    }

    fn handle_click(&mut self, column: u16, row: u16) {
        if self.modal.is_some() {
            return;
        }
        if let Some(editor) = self.inline_edit.take() {
            self.apply_inline_edit(editor);
        }
        if let Some(tab) = crate::ui::tab_at(self.screen, column, row) {
            if self.tab != tab {
                self.tab = tab;
                self.refresh_current();
            }
            return;
        }
        crate::ui::click_body(self, column, row);
    }

    fn handle_overview_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('m') {
            self.cycle_mode();
        }
    }

    fn cycle_mode(&mut self) {
        let next = match self.overview.mode.as_str() {
            "rule" => "global",
            "global" => "direct",
            _ => "rule",
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let mode = next.to_string();
        self.toast_info(format!("正在切换模式为 {mode}…"));
        self.spawn_request(async move {
            match client
                .patch_configs(serde_json::json!({ "mode": mode }))
                .await
            {
                Ok(()) => Event::Success(format!("运行模式已切换为 {mode}")),
                Err(e) => Event::Error(format!("切换模式失败: {e:#}")),
            }
        });
    }

    fn handle_subscriptions_key(&mut self, key: KeyEvent) {
        let len = self.filtered_subscriptions().len();
        match key.code {
            KeyCode::Up => move_table_visible(&mut self.sub_state, len, -1, self.list_view_height),
            KeyCode::Down => move_table_visible(&mut self.sub_state, len, 1, self.list_view_height),
            KeyCode::PageUp => {
                let page = self.list_view_height.max(1) as isize;
                scroll_table(&mut self.sub_state, len, -page, self.list_view_height);
            }
            KeyCode::PageDown => {
                let page = self.list_view_height.max(1) as isize;
                scroll_table(&mut self.sub_state, len, page, self.list_view_height);
            }
            KeyCode::Home => {
                select_table(&mut self.sub_state, 0, len);
                ensure_table_visible(&mut self.sub_state, len, self.list_view_height);
            }
            KeyCode::End => {
                end_table(&mut self.sub_state, len);
                ensure_table_visible(&mut self.sub_state, len, self.list_view_height);
            }
            KeyCode::Char('a') => self.modal = Some(Modal::Form(add_subscription_modal())),
            KeyCode::Char('f') => {
                self.modal = Some(Modal::Form(filter_modal(
                    "过滤订阅",
                    &self.sub_filter,
                    FormAction::FilterSubscriptions,
                )));
            }
            KeyCode::Char('c') => {
                self.sub_filter.clear();
                let filtered = self.filtered_subscriptions().len();
                clamp_table(&mut self.sub_state, filtered);
                ensure_table_visible(&mut self.sub_state, filtered, self.list_view_height);
                self.toast_info("已清除订阅过滤器");
            }
            KeyCode::Char('u') => self.refresh_all_subscriptions(),
            KeyCode::Char('d') => {
                if let Some(sub) = self.selected_subscription() {
                    self.modal = Some(Modal::Confirm(ConfirmModal {
                        title: "删除订阅".into(),
                        message: format!(
                            "确定删除订阅「{}」？其导入的节点、组和规则也会被移除。",
                            sub.name
                        ),
                        action: ConfirmAction::DeleteSubscription(sub.name.clone()),
                    }));
                }
            }
            KeyCode::Enter => {
                if let Some(sub) = self.selected_subscription() {
                    let name = sub.name.clone();
                    let meta = self
                        .subscription_meta
                        .get(&name)
                        .copied()
                        .unwrap_or_default();
                    self.sub_last_attempt
                        .insert(name.clone(), crate::api::subscription::now_secs());
                    self.toast_info(format!("正在刷新订阅「{name}」…"));
                    self.spawn_subscription_refresh(name, meta);
                }
            }
            KeyCode::Char('t') => {
                if let Some(sub) = self.selected_subscription() {
                    let name = sub.name.clone();
                    self.open_subscription_tls(name);
                }
            }
            _ => {}
        }
    }

    fn refresh_all_subscriptions(&mut self) {
        let Some(client) = self.client.clone() else {
            self.toast_err("内核尚未就绪");
            return;
        };
        let items: Vec<(String, SubscriptionMeta)> = self
            .subscriptions
            .iter()
            .map(|subscription| {
                (
                    subscription.name.clone(),
                    self.subscription_meta
                        .get(&subscription.name)
                        .copied()
                        .unwrap_or_default(),
                )
            })
            .collect();
        if items.is_empty() {
            self.toast_info("当前没有可刷新的订阅");
            return;
        }
        let count = items.len();
        let now = crate::api::subscription::now_secs();
        for (name, _) in &items {
            self.sub_last_attempt.insert(name.clone(), now);
        }
        let config_path = self.config_path.clone();
        self.toast_info(format!("正在刷新全部 {count} 个订阅…"));
        self.spawn_request(async move {
            let mut ok = 0;
            let mut errors = Vec::new();
            for (name, meta) in items {
                match client.refresh_subscription(&name).await {
                    Ok(_) => {
                        if (meta.proxy_tls != ProxyTlsMode::Follow
                            || meta.cert_verify != CertVerifyMode::Follow)
                            && crate::api::subscription::set_subscription_tls(
                                &client,
                                &config_path,
                                &name,
                                meta.proxy_tls,
                                meta.cert_verify,
                            )
                            .await
                            .is_err()
                        {
                            errors.push(format!("{name}: 重新应用 TLS 设置失败"));
                        } else {
                            ok += 1;
                        }
                    }
                    Err(e) => errors.push(format!("{name}: {e:#}")),
                }
            }
            Event::SubscriptionsRefreshed {
                ok,
                total: count,
                errors,
            }
        });
    }

    fn open_subscription_tls(&mut self, name: String) {
        let meta = self
            .subscription_meta
            .get(&name)
            .copied()
            .unwrap_or_default();
        self.modal = Some(Modal::Form(FormModal::new(
            format!("订阅 TLS · {name}"),
            vec![
                Field::new(
                    "proxy-tls",
                    "代理TLS",
                    meta.proxy_tls.label(),
                    FieldKind::Enum(vec!["跟随".into(), "开启".into(), "关闭".into()]),
                    "传输层 TLS；仅 HTTP/SOCKS5/VLESS/VMess 有可切换的 tls 字段",
                ),
                Field::new(
                    "cert-verify",
                    "证书校验",
                    meta.cert_verify.label(),
                    FieldKind::Enum(vec!["跟随".into(), "校验".into(), "跳过".into()]),
                    "连接代理服务器时是否验证 TLS 证书；AnyTLS/Trojan/Hysteria2 等 TLS-only 协议主要用这个",
                ),
            ],
            FormAction::SubscriptionTls(name),
            "Ctrl+S 应用；切换“跟随”会先刷新订阅恢复原始值",
        )));
    }

    fn handle_groups_key(&mut self, key: KeyEvent) {
        let len = self.group_rows().len();
        match key.code {
            KeyCode::Up => {
                move_table(&mut self.group_state, len, -1);
                self.ensure_group_selection_visible();
            }
            KeyCode::Down => {
                move_table(&mut self.group_state, len, 1);
                self.ensure_group_selection_visible();
            }
            KeyCode::PageUp => {
                let page = self.group_view_height.max(1) as isize;
                self.scroll_groups(-page);
            }
            KeyCode::PageDown => {
                let page = self.group_view_height.max(1) as isize;
                self.scroll_groups(page);
            }
            KeyCode::Home => {
                select_table(&mut self.group_state, 0, len);
                self.ensure_group_selection_visible();
            }
            KeyCode::End => {
                end_table(&mut self.group_state, len);
                self.ensure_group_selection_visible();
            }
            KeyCode::Left => self.collapse_selected_group(),
            KeyCode::Right => self.expand_selected_group(),
            KeyCode::Char('f') => {
                self.modal = Some(Modal::Form(filter_modal(
                    "过滤代理组",
                    &self.group_filter,
                    FormAction::FilterGroups,
                )));
            }
            KeyCode::Char('c') => {
                self.group_filter.clear();
                self.expand_first_visible_group();
                self.group_scroll = 0;
                let rows = self.group_rows().len();
                select_table(&mut self.group_state, 0, rows);
                self.toast_info("已清除代理组过滤器");
            }
            KeyCode::Char('s') => {
                self.sort_members_by_delay = !self.sort_members_by_delay;
                let len = self.group_rows().len();
                clamp_table(&mut self.group_state, len);
                self.toast_info(if self.sort_members_by_delay {
                    "成员已按延迟排序"
                } else {
                    "成员已恢复配置顺序"
                });
            }
            KeyCode::Enter => self.activate_selected_group(),
            KeyCode::Char('a') => self.modal = Some(Modal::Form(group_modal(None))),
            KeyCode::Char('e') => {
                if let Some(group) = self.selected_group() {
                    self.modal = Some(Modal::Form(group_modal(Some(group))));
                }
            }
            KeyCode::Char('d') => {
                if let Some(group) = self.selected_group() {
                    let name = group.name.clone();
                    self.modal = Some(Modal::Confirm(ConfirmModal {
                        title: "删除代理组".into(),
                        message: format!("确定删除代理组「{name}」？引用它的规则也会被移除。"),
                        action: ConfirmAction::DeleteGroup(name),
                    }));
                }
            }
            KeyCode::Char('t') if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.test_current_node_delay()
            }
            KeyCode::Char('T') => self.test_current_node_delay(),
            KeyCode::Char('t') => self.test_group_delay(),
            _ => {}
        }
    }

    fn activate_selected_group(&mut self) {
        match self.selected_group_row() {
            Some(GroupRow::Group { name }) => self.toggle_group_expansion(name),
            Some(GroupRow::Member { group, member }) => {
                self.select_group_member(group, member);
            }
            None => {}
        }
    }

    pub fn toggle_group_expansion(&mut self, name: String) {
        if self.expanded_groups.remove(&name) {
            let len = self.group_rows().len();
            clamp_table(&mut self.group_state, len);
            self.ensure_group_selection_visible();
        } else {
            self.expand_group(name);
        }
    }

    pub fn expand_group(&mut self, name: String) {
        self.expanded_groups.insert(name);
        let len = self.group_rows().len();
        clamp_table(&mut self.group_state, len);
        self.ensure_group_selection_visible();
    }

    pub fn scroll_groups(&mut self, delta: isize) {
        let rows = self.group_visual_rows().len();
        let height = self.group_view_height.max(1);
        let max = rows.saturating_sub(height);
        let next = (self.group_scroll as isize + delta).clamp(0, max as isize) as usize;
        self.group_scroll = next;
    }

    fn ensure_group_selection_visible(&mut self) {
        let Some(selected) = self.group_state.selected() else {
            return;
        };
        let visual = self.group_visual_rows();
        let Some(row) = visual.iter().position(|items| items.contains(&selected)) else {
            return;
        };
        let height = self.group_view_height.max(1);
        if row < self.group_scroll {
            self.group_scroll = row;
        } else if row >= self.group_scroll.saturating_add(height) {
            self.group_scroll = row + 1 - height;
        }
        self.group_scroll = self.group_scroll.min(visual.len().saturating_sub(height));
    }

    fn collapse_selected_group(&mut self) {
        let name = match self.selected_group_row() {
            Some(GroupRow::Group { name }) => name,
            Some(GroupRow::Member { group, .. }) => group,
            None => return,
        };
        self.expanded_groups.remove(&name);
        if let Some(index) = self
            .group_rows()
            .iter()
            .position(|row| matches!(row, GroupRow::Group { name: current } if *current == name))
        {
            self.group_state.select(Some(index));
        }
        let len = self.group_rows().len();
        clamp_table(&mut self.group_state, len);
        self.ensure_group_selection_visible();
    }

    fn expand_selected_group(&mut self) {
        let name = match self.selected_group_row() {
            Some(GroupRow::Group { name }) => name,
            Some(GroupRow::Member { group, .. }) => group,
            None => return,
        };
        self.expanded_groups.insert(name);
        let len = self.group_rows().len();
        clamp_table(&mut self.group_state, len);
        self.ensure_group_selection_visible();
    }

    fn expand_first_visible_group(&mut self) {
        let first = self
            .filtered_groups()
            .first()
            .map(|group| group.name.clone());
        if let Some(name) = first {
            self.expanded_groups.insert(name);
        }
    }

    pub fn select_group_member(&mut self, group: String, member: String) {
        let Some(group_type) = self
            .groups
            .iter()
            .find(|item| item.name == group)
            .map(|item| item.group_type.clone())
        else {
            return;
        };
        if !group_allows_manual_selection(&group_type) {
            let mechanism = match group_type.to_ascii_lowercase().as_str() {
                "url-test" => "自动选择延迟最低的节点",
                "fallback" => "按顺序使用第一个可用节点",
                "load-balance" => "按负载自动分配",
                "relay" => "按链式顺序转发",
                _ => "自动选择",
            };
            self.toast_info(format!(
                "「{group}」是 {group_type} 自动组（{mechanism}），不能手动指定；按 e 改成 select 后可手动选择"
            ));
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast_err("内核尚未就绪");
            return;
        };
        self.toast_info(format!("正在切换「{group}」→「{member}」…"));
        self.spawn_request(async move {
            match client.select_group_member(&group, &member).await {
                Ok(()) => Event::Success(format!("「{group}」已切换到「{member}」")),
                Err(e) => Event::Error(format!("切换代理失败: {e:#}")),
            }
        });
    }

    fn test_group_delay(&mut self) {
        let Some(group) = self.selected_group().cloned() else {
            return;
        };
        if group.proxies.is_empty() {
            self.toast_info("该代理组没有成员");
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let members = group.proxies.clone();
        for member in &members {
            self.delays.insert(member.clone(), DelayState::Testing);
        }
        let url = group
            .url
            .clone()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_DELAY_URL.to_string());
        let name = group.name.clone();
        self.toast_info(format!("正在测速「{name}」的 {} 个节点…", members.len()));
        self.spawn_request(async move {
            match client.group_delay(&name, &url, DELAY_TIMEOUT_MS).await {
                Ok(results) => Event::GroupDelay { members, results },
                Err(e) => Event::DelayError {
                    members,
                    error: format!("{e:#}"),
                },
            }
        });
    }

    fn test_current_node_delay(&mut self) {
        let Some(group) = self.selected_group().cloned() else {
            return;
        };
        let selected_member = match self.selected_group_row() {
            Some(GroupRow::Member { member, .. }) => Some(member),
            _ => None,
        };
        let Some(node) = selected_member
            .or_else(|| group.now.clone())
            .or_else(|| group.proxies.first().cloned())
        else {
            self.toast_info("该代理组没有当前节点");
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let url = group
            .url
            .clone()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_DELAY_URL.to_string());
        self.delays.insert(node.clone(), DelayState::Testing);
        self.toast_info(format!("正在测速节点「{node}」…"));
        self.spawn_request(async move {
            match client.proxy_delay(&node, &url, DELAY_TIMEOUT_MS).await {
                Ok(delay) => Event::NodeDelay {
                    node,
                    delay: Some(delay),
                    error: None,
                },
                Err(e) => Event::NodeDelay {
                    node,
                    delay: None,
                    error: Some(format!("{e:#}")),
                },
            }
        });
    }

    fn handle_rules_key(&mut self, key: KeyEvent) {
        let len = self.filtered_rules().len();
        match key.code {
            KeyCode::Up => move_table_visible(&mut self.rule_state, len, -1, self.list_view_height),
            KeyCode::Down => {
                move_table_visible(&mut self.rule_state, len, 1, self.list_view_height)
            }
            KeyCode::PageUp => {
                let page = self.list_view_height.max(1) as isize;
                scroll_table(&mut self.rule_state, len, -page, self.list_view_height);
            }
            KeyCode::PageDown => {
                let page = self.list_view_height.max(1) as isize;
                scroll_table(&mut self.rule_state, len, page, self.list_view_height);
            }
            KeyCode::Home => {
                select_table(&mut self.rule_state, 0, len);
                ensure_table_visible(&mut self.rule_state, len, self.list_view_height);
            }
            KeyCode::End => {
                end_table(&mut self.rule_state, len);
                ensure_table_visible(&mut self.rule_state, len, self.list_view_height);
            }
            KeyCode::Char('f') => {
                self.modal = Some(Modal::Form(filter_modal(
                    "过滤规则",
                    &self.rule_filter,
                    FormAction::FilterRules,
                )));
            }
            KeyCode::Char('c') => {
                self.rule_filter.clear();
                let filtered = self.filtered_rules().len();
                clamp_table(&mut self.rule_state, filtered);
                ensure_table_visible(&mut self.rule_state, filtered, self.list_view_height);
                self.toast_info("已清除规则过滤器");
            }
            KeyCode::Char('a') => self.modal = Some(Modal::Form(rule_modal(None, None))),
            KeyCode::Char('o') => self.open_rule_files(),
            KeyCode::Char('e') => {
                let modal = self.selected_rule().map(|rule| {
                    let raw = self.raw_rule_line(rule);
                    Modal::Form(rule_modal(Some(rule), raw))
                });
                if let Some(modal) = modal {
                    self.modal = Some(modal);
                }
            }
            KeyCode::Char('d') => {
                if let Some(rule) = self.selected_rule() {
                    self.modal = Some(Modal::Confirm(ConfirmModal {
                        title: "删除规则".into(),
                        message: format!(
                            "确定删除规则 #{}「{},{},{}」？",
                            rule.index, rule.rule_type, rule.payload, rule.proxy
                        ),
                        action: ConfirmAction::DeleteRule(rule.index),
                    }));
                }
            }
            KeyCode::Char('J') => {
                if let Some(rule) = self.selected_rule() {
                    let from = rule.index;
                    let to = (from + 1).min(self.rules.len().saturating_sub(1));
                    if from != to {
                        self.reorder_rule(from, to);
                    }
                }
            }
            KeyCode::Char('K') => {
                if let Some(rule) = self.selected_rule() {
                    let from = rule.index;
                    let to = from.saturating_sub(1);
                    if from != to {
                        self.reorder_rule(from, to);
                    }
                }
            }
            KeyCode::Char(' ') => {
                if let Some(rule) = self.selected_rule() {
                    let index = rule.index;
                    let disabled = !rule.extra.disabled;
                    if let Some(client) = self.client.clone() {
                        self.spawn_request(async move {
                            match client.disable_rule(index, disabled).await {
                                Ok(()) => Event::Success(if disabled {
                                    format!("规则 #{index} 已禁用")
                                } else {
                                    format!("规则 #{index} 已启用")
                                }),
                                Err(e) => Event::Error(format!("切换规则失败: {e:#}")),
                            }
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_resources_key(&mut self, key: KeyEvent) {
        let view_height = self.list_view_height;
        match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                self.resource_section = (self.resource_section + 2) % 3;
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.resource_section = (self.resource_section + 1) % 3;
            }
            KeyCode::Char('g') => self.resource_section = 0,
            KeyCode::Char('e') if self.resource_section == 0 => self.open_geodata_settings(),
            KeyCode::Char('u') if self.resource_section == 0 => self.update_geodata(),
            KeyCode::Up => match self.resource_section {
                1 => move_table_visible(
                    &mut self.proxy_provider_state,
                    self.proxy_providers.len(),
                    -1,
                    view_height,
                ),
                2 => move_table_visible(
                    &mut self.rule_provider_state,
                    self.rule_providers.len(),
                    -1,
                    view_height,
                ),
                _ => {}
            },
            KeyCode::Down => match self.resource_section {
                1 => move_table_visible(
                    &mut self.proxy_provider_state,
                    self.proxy_providers.len(),
                    1,
                    view_height,
                ),
                2 => move_table_visible(
                    &mut self.rule_provider_state,
                    self.rule_providers.len(),
                    1,
                    view_height,
                ),
                _ => {}
            },
            KeyCode::PageUp => match self.resource_section {
                1 => {
                    let page = view_height.max(1) as isize;
                    scroll_table(
                        &mut self.proxy_provider_state,
                        self.proxy_providers.len(),
                        -page,
                        view_height,
                    );
                }
                2 => {
                    let page = view_height.max(1) as isize;
                    scroll_table(
                        &mut self.rule_provider_state,
                        self.rule_providers.len(),
                        -page,
                        view_height,
                    );
                }
                _ => {}
            },
            KeyCode::PageDown => match self.resource_section {
                1 => {
                    let page = view_height.max(1) as isize;
                    scroll_table(
                        &mut self.proxy_provider_state,
                        self.proxy_providers.len(),
                        page,
                        view_height,
                    );
                }
                2 => {
                    let page = view_height.max(1) as isize;
                    scroll_table(
                        &mut self.rule_provider_state,
                        self.rule_providers.len(),
                        page,
                        view_height,
                    );
                }
                _ => {}
            },
            KeyCode::Enter if self.resource_section == 0 => self.update_geodata(),
            KeyCode::Enter => {
                if self.resource_section == 1 {
                    if let Some(provider) = self
                        .proxy_provider_state
                        .selected()
                        .and_then(|index| self.proxy_providers.get(index))
                    {
                        let name = provider.name.clone();
                        let client = self.client.clone();
                        if let Some(client) = client {
                            self.toast_info(format!("正在刷新代理资源「{name}」…"));
                            self.spawn_request(async move {
                                match client.refresh_proxy_provider(&name).await {
                                    Ok(()) => Event::Success(format!("代理资源「{name}」已刷新")),
                                    Err(e) => Event::Error(format!("刷新代理资源失败: {e:#}")),
                                }
                            });
                        }
                    }
                } else if let Some(provider) = self
                    .rule_provider_state
                    .selected()
                    .and_then(|index| self.rule_providers.get(index))
                {
                    let name = provider.name.clone();
                    if let Some(client) = self.client.clone() {
                        self.toast_info(format!("正在刷新规则资源「{name}」…"));
                        self.spawn_request(async move {
                            match client.refresh_rule_provider(&name).await {
                                Ok(()) => Event::Success(format!("规则资源「{name}」已刷新")),
                                Err(e) => Event::Error(format!("刷新规则资源失败: {e:#}")),
                            }
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn open_geodata_settings(&mut self) {
        self.reload_forms();
        self.modal = Some(Modal::Form(FormModal::from_state(
            "外部资源 / GeoData 设置",
            &self.geodata_form,
            FormAction::SaveGeoData,
            "Ctrl+S 保存；meow-rs 固定使用 Country MMDB + geosite.dat，不支持 geoip.dat 的 db/dat 切换",
        )));
    }

    fn update_geodata(&mut self) {
        if self.geodata_busy {
            self.toast_info("GeoData 正在更新，请稍候…");
            return;
        }
        self.geodata_busy = true;
        self.toast_info("正在更新 GeoIP / ASN / GeoSite…");
        let config_path = self.config_path.clone();
        self.spawn_request(async move {
            Event::GeoDataUpdated(crate::geodata::update_all(&config_path).await)
        });
    }

    fn handle_connections_key(&mut self, key: KeyEvent) {
        let len = self.filtered_connections().len();
        match key.code {
            KeyCode::Up => move_table_visible(&mut self.conn_state, len, -1, self.list_view_height),
            KeyCode::Down => {
                move_table_visible(&mut self.conn_state, len, 1, self.list_view_height)
            }
            KeyCode::PageUp => {
                let page = self.list_view_height.max(1) as isize;
                scroll_table(&mut self.conn_state, len, -page, self.list_view_height);
            }
            KeyCode::PageDown => {
                let page = self.list_view_height.max(1) as isize;
                scroll_table(&mut self.conn_state, len, page, self.list_view_height);
            }
            KeyCode::Home => {
                select_table(&mut self.conn_state, 0, len);
                ensure_table_visible(&mut self.conn_state, len, self.list_view_height);
            }
            KeyCode::End => {
                end_table(&mut self.conn_state, len);
                ensure_table_visible(&mut self.conn_state, len, self.list_view_height);
            }
            KeyCode::Char('d') => {
                if let Some(connection) = self.selected_connection() {
                    self.modal = Some(Modal::Confirm(ConfirmModal {
                        title: "关闭连接".into(),
                        message: format!("确定关闭连接「{}」？", connection.title()),
                        action: ConfirmAction::CloseConnection(connection.id.clone()),
                    }));
                }
            }
            KeyCode::Char('D') => {
                self.modal = Some(Modal::Confirm(ConfirmModal {
                    title: "关闭全部连接".into(),
                    message: format!(
                        "确定关闭当前全部 {} 个连接？",
                        self.connections.connections.len()
                    ),
                    action: ConfirmAction::CloseAllConnections,
                }));
            }
            KeyCode::Char('f') => {
                self.modal = Some(Modal::Form(FormModal::new(
                    "过滤连接",
                    vec![Field::new(
                        "filter",
                        "关键字",
                        self.conn_filter.clone(),
                        FieldKind::Text,
                        "匹配主机、代理链或规则",
                    )],
                    FormAction::FilterConnections,
                    "Ctrl+S 应用",
                )));
            }
            KeyCode::Char('c') => {
                self.conn_filter.clear();
                let filtered = self.filtered_connections().len();
                clamp_table(&mut self.conn_state, filtered);
                ensure_table_visible(&mut self.conn_state, filtered, self.list_view_height);
                self.toast_info("已清除连接过滤器");
            }
            KeyCode::Char('s') => {
                self.conn_sort = self.conn_sort.next();
                let filtered = self.filtered_connections().len();
                clamp_table(&mut self.conn_state, filtered);
                let height = self.list_view_height.max(1);
                ensure_table_visible(&mut self.conn_state, filtered, height);
                self.toast_info(format!("连接排序: {}", self.conn_sort.label()));
            }
            KeyCode::Enter => {
                if let Some(connection) = self.selected_connection() {
                    let id = connection.id.clone();
                    if let Some(client) = self.client.clone() {
                        self.spawn_request(async move {
                            match client.connection_detail(&id).await {
                                Ok(value) => Event::Detail(pretty_json(&value)),
                                Err(e) => Event::Error(format!("读取连接详情失败: {e:#}")),
                            }
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_settings_key(&mut self, key: KeyEvent, page: SettingsPage) {
        if page == SettingsPage::Kernel {
            match key.code {
                KeyCode::Char('b') => {
                    self.start_background();
                    return;
                }
                KeyCode::Char('x') => {
                    self.stop_background();
                    return;
                }
                KeyCode::Char('a') => {
                    self.toggle_autostart();
                    return;
                }
                _ => {}
            }
        }
        if page == SettingsPage::Dns {
            match key.code {
                KeyCode::Char('f') => {
                    if let Some(client) = self.client.clone() {
                        self.toast_info("正在清空 DNS 缓存…");
                        self.spawn_request(async move {
                            match client.flush_dns_cache().await {
                                Ok(()) => Event::Success("DNS 缓存已清空".into()),
                                Err(e) => Event::Error(format!("清空 DNS 缓存失败: {e:#}")),
                            }
                        });
                    }
                    return;
                }
                KeyCode::Char('F') => {
                    if let Some(client) = self.client.clone() {
                        self.toast_info("正在清空 Fake-IP 映射…");
                        self.spawn_request(async move {
                            match client.flush_fakeip().await {
                                Ok(()) => Event::Success("Fake-IP 映射已清空".into()),
                                Err(e) => Event::Error(format!("清空 Fake-IP 失败: {e:#}")),
                            }
                        });
                    }
                    return;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Up => self.move_setting_selection(page, false),
            KeyCode::Down => self.move_setting_selection(page, true),
            KeyCode::PageUp => {
                let height = self.list_view_height.max(1);
                self.settings_form_mut(page)
                    .scroll_by(-(height as isize), height);
            }
            KeyCode::PageDown => {
                let height = self.list_view_height.max(1);
                self.settings_form_mut(page)
                    .scroll_by(height as isize, height);
            }
            KeyCode::Left => self.cycle_setting(page, false),
            KeyCode::Right => self.cycle_setting(page, true),
            KeyCode::Enter | KeyCode::Char('e') => self.start_setting_edit(page),
            KeyCode::Char(' ') => self.cycle_setting(page, true),
            _ => {}
        }
    }

    fn unpause_logs(&mut self) {
        self.log_paused = false;
        self.log_snapshot = None;
    }

    fn handle_logs_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.log_scroll = self.log_scroll.saturating_add(1),
            KeyCode::Down => self.log_scroll = self.log_scroll.saturating_sub(1),
            KeyCode::PageUp => {
                self.log_scroll = self.log_scroll.saturating_add(self.list_view_height.max(1));
            }
            KeyCode::PageDown => {
                self.log_scroll = self.log_scroll.saturating_sub(self.list_view_height.max(1));
            }
            KeyCode::Char('g') | KeyCode::Home => self.log_scroll = usize::MAX / 2,
            KeyCode::Char('G') | KeyCode::End => self.log_scroll = 0,
            KeyCode::Char('p') => {
                self.log_scroll = 0;
                if self.log_paused {
                    self.unpause_logs();
                    self.toast_info("日志已恢复跟随");
                } else {
                    self.log_snapshot = Some(self.filtered_log_entries());
                    self.log_paused = true;
                    self.toast_info("日志已暂停，按 p 恢复");
                }
            }
            KeyCode::Char('f') => {
                self.modal = Some(Modal::Form(filter_modal(
                    "过滤日志",
                    &self.log_filter,
                    FormAction::FilterLogs,
                )));
            }
            KeyCode::Char('c') => {
                self.log_filter.clear();
                self.log_scroll = 0;
                self.unpause_logs();
                self.toast_info("已清除日志过滤器");
            }
            KeyCode::Char('l') => {
                self.log_level = self.log_level.next();
                self.log_scroll = 0;
                self.unpause_logs();
                self.toast_info(format!("日志级别: {}", self.log_level.label()));
            }
            KeyCode::Char('C') => {
                if let Ok(mut store) = self.log_store.lock() {
                    store.clear();
                }
                self.log_scroll = 0;
                self.unpause_logs();
                self.toast_info("日志已清空");
            }
            _ => {}
        }
    }

    fn raw_rule_line(&self, rule: &RuleRow) -> Option<String> {
        let yaml = load_yaml(&self.config_path).ok()?;
        let lines = yaml.get("rules")?.as_sequence()?;
        let line = lines.get(rule.index)?.as_str()?.to_string();
        let matches_target = rule.proxy.is_empty() || line.contains(&rule.proxy);
        let matches_payload = rule.payload.is_empty() || line.contains(&rule.payload);
        (matches_target && matches_payload).then_some(line)
    }

    fn reorder_rule(&mut self, from: usize, to: usize) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn_request(async move {
            match client.reorder_rule(from, to).await {
                Ok(()) => Event::Success(format!("规则 {from} 已移动到 {to}")),
                Err(e) => Event::Error(format!("移动规则失败: {e:#}")),
            }
        });
    }

    // ── Modals ───────────────────────────────────────────────────────

    fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let keep = match &mut modal {
            Modal::Form(form) => self.handle_form_key(form, key),
            Modal::YamlEditor(editor) => self.handle_yaml_editor_key(editor, key),
            Modal::RuleFiles(manager) => self.handle_rule_files_key(manager, key),
            Modal::Confirm(confirm) => match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    self.execute_confirm(&confirm.action);
                    false
                }
                KeyCode::Esc | KeyCode::Char('n') => false,
                _ => true,
            },
            Modal::Info(info) => match key.code {
                KeyCode::Up => {
                    info.scroll = info.scroll.saturating_sub(1);
                    true
                }
                KeyCode::Down => {
                    info.scroll = info.scroll.saturating_add(1);
                    true
                }
                KeyCode::PageUp => {
                    info.scroll = info.scroll.saturating_sub(10);
                    true
                }
                KeyCode::PageDown => {
                    info.scroll = info.scroll.saturating_add(10);
                    true
                }
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => false,
                _ => true,
            },
        };

        if keep {
            self.modal = Some(modal);
        }
    }

    fn handle_form_key(&mut self, form: &mut FormModal, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            form.commit_edit();
            return self.submit_form(form);
        }

        if form.editing {
            match key.code {
                KeyCode::Esc => form.cancel_edit(),
                KeyCode::Enter => {
                    form.commit_edit();
                    if matches!(
                        &form.action,
                        FormAction::FilterSubscriptions
                            | FormAction::FilterGroups
                            | FormAction::FilterRules
                            | FormAction::FilterConnections
                            | FormAction::FilterLogs
                    ) {
                        return self.submit_form(form);
                    }
                    form.down();
                }
                KeyCode::Tab => {
                    form.commit_edit();
                    form.down();
                }
                KeyCode::BackTab => {
                    form.commit_edit();
                    form.up();
                }
                KeyCode::Up => {
                    form.commit_edit();
                    form.up();
                }
                KeyCode::Down => {
                    form.commit_edit();
                    form.down();
                }
                KeyCode::Left => form.edit.left(),
                KeyCode::Right => form.edit.right(),
                KeyCode::Home => form.edit.home(),
                KeyCode::End => form.edit.end(),
                KeyCode::Backspace => form.edit.backspace(),
                KeyCode::Delete => form.edit.delete(),
                KeyCode::Char(c) if !ctrl => form.edit.insert(c),
                _ => {}
            }
            return true;
        }

        match key.code {
            KeyCode::Esc => return false,
            KeyCode::Up => form.up(),
            KeyCode::Down => form.down(),
            KeyCode::PageUp => {
                let page = form.view_height.max(1) as isize;
                form.scroll_by(-page);
            }
            KeyCode::PageDown => {
                let page = form.view_height.max(1) as isize;
                form.scroll_by(page);
            }
            KeyCode::Left => {
                if let Some(field) = form.selected_field_mut() {
                    field.cycle(false);
                }
            }
            KeyCode::Right => {
                if let Some(field) = form.selected_field_mut() {
                    field.cycle(true);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let kind = form.selected_field().map(|field| field.kind.clone());
                match kind {
                    Some(FieldKind::Bool) | Some(FieldKind::Enum(_)) => {
                        if let Some(field) = form.selected_field_mut() {
                            field.cycle(true);
                        }
                    }
                    Some(_) => form.begin_edit(),
                    None => {}
                }
            }
            KeyCode::Char('e') => form.begin_edit(),
            _ => {}
        }
        true
    }

    fn submit_form(&mut self, form: &mut FormModal) -> bool {
        form.error = None;
        match form.action.clone() {
            FormAction::AddSubscription => self.submit_add_subscription(form),
            FormAction::AddGroup => self.submit_group(form, None),
            FormAction::EditGroup(name) => self.submit_group(form, Some(name)),
            FormAction::AddRule => self.submit_rule(form, None),
            FormAction::EditRule(index) => self.submit_rule(form, Some(index)),
            FormAction::SubscriptionTls(name) => self.submit_subscription_tls(form, &name),
            FormAction::SaveGeoData => self.submit_save(form, SettingsPage::GeoData),
            FormAction::AddRuleFile => self.submit_add_rule_file(form),
            FormAction::RenameRuleFile(id) => self.submit_rename_rule_file(form, &id),
            FormAction::FilterSubscriptions => {
                self.sub_filter = form.value("filter");
                let filtered = self.filtered_subscriptions().len();
                clamp_table(&mut self.sub_state, filtered);
                let height = self.list_view_height.max(1);
                ensure_table_visible(&mut self.sub_state, filtered, height);
                self.toast_info(if self.sub_filter.trim().is_empty() {
                    "已清除订阅过滤器".to_string()
                } else {
                    format!("订阅过滤: {}（{} 项）", self.sub_filter, filtered)
                });
                false
            }
            FormAction::FilterGroups => {
                self.group_filter = form.value("filter");
                self.expand_first_visible_group();
                self.group_scroll = 0;
                let filtered = self.filtered_groups().len();
                let rows = self.group_rows().len();
                select_table(&mut self.group_state, 0, rows);
                self.toast_info(if self.group_filter.trim().is_empty() {
                    "已清除代理组过滤器".to_string()
                } else {
                    format!("代理组过滤: {}（{} 项）", self.group_filter, filtered)
                });
                false
            }
            FormAction::FilterRules => {
                self.rule_filter = form.value("filter");
                let filtered = self.filtered_rules().len();
                clamp_table(&mut self.rule_state, filtered);
                let height = self.list_view_height.max(1);
                ensure_table_visible(&mut self.rule_state, filtered, height);
                self.toast_info(if self.rule_filter.trim().is_empty() {
                    "已清除规则过滤器".to_string()
                } else {
                    format!("规则过滤: {}（{} 条）", self.rule_filter, filtered)
                });
                false
            }
            FormAction::FilterConnections => {
                self.conn_filter = form.value("filter");
                let filtered = self.filtered_connections().len();
                clamp_table(&mut self.conn_state, filtered);
                let height = self.list_view_height.max(1);
                ensure_table_visible(&mut self.conn_state, filtered, height);
                self.toast_info(if self.conn_filter.trim().is_empty() {
                    "已清除连接过滤器".to_string()
                } else {
                    format!("已应用连接过滤器: {}", self.conn_filter)
                });
                false
            }
            FormAction::FilterLogs => {
                self.log_filter = form.value("filter");
                self.log_scroll = 0;
                self.unpause_logs();
                self.toast_info(if self.log_filter.trim().is_empty() {
                    "已清除日志过滤器".to_string()
                } else {
                    format!("日志过滤: {}", self.log_filter)
                });
                false
            }
        }
    }

    fn submit_add_subscription(&mut self, form: &mut FormModal) -> bool {
        let name = form.value("name").trim().to_string();
        let url = form.value("url").trim().to_string();
        if name.is_empty() || url.is_empty() {
            form.error = Some("名称和订阅 URL 不能为空".into());
            return true;
        }
        let interval = match parse_optional_u64(&form.value("interval"), "自动刷新间隔") {
            Ok(value) => value,
            Err(e) => {
                form.error = Some(format!("{e:#}"));
                return true;
            }
        };
        let proxy = {
            let value = form.value("proxy").trim().to_string();
            (!value.is_empty()).then_some(value)
        };
        let proxy_tls = ProxyTlsMode::from_field(&form.value("proxy-tls"));
        let cert_verify = CertVerifyMode::from_field(&form.value("cert-verify"));
        let body = AddSubscription {
            name: name.clone(),
            url,
            interval,
            proxy,
        };
        if let Some(client) = self.client.clone() {
            let config_path = self.config_path.clone();
            self.toast_info(format!("正在添加订阅「{name}」…"));
            self.spawn_request(async move {
                match client.add_subscription(&body).await {
                    Ok(()) => {
                        if proxy_tls == ProxyTlsMode::Follow
                            && cert_verify == CertVerifyMode::Follow
                        {
                            Event::Success(format!("订阅「{name}」已添加（TLS 跟随订阅）"))
                        } else {
                            match crate::api::subscription::set_subscription_tls(
                                &client,
                                &config_path,
                                &name,
                                proxy_tls,
                                cert_verify,
                            )
                            .await
                            {
                                Ok(()) => Event::Success(format!(
                                    "订阅「{name}」已添加（代理TLS: {} / 证书: {}）",
                                    proxy_tls.label(),
                                    cert_verify.label()
                                )),
                                Err(e) => Event::Error(format!(
                                    "订阅「{name}」已添加，但 TLS 设置失败: {e:#}"
                                )),
                            }
                        }
                    }
                    Err(e) => Event::Error(format!("添加订阅失败: {e:#}")),
                }
            });
        }
        false
    }

    fn submit_subscription_tls(&mut self, form: &mut FormModal, name: &str) -> bool {
        let proxy_tls = ProxyTlsMode::from_field(&form.value("proxy-tls"));
        let cert_verify = CertVerifyMode::from_field(&form.value("cert-verify"));
        let Some(client) = self.client.clone() else {
            form.error = Some("内核尚未就绪".into());
            return true;
        };
        let config_path = self.config_path.clone();
        let name = name.to_string();
        let previous = self
            .subscription_meta
            .get(&name)
            .copied()
            .unwrap_or_default();
        // Only a dimension switching back to "follow" needs a refresh to
        // recover the subscription's original values. On -> Off (or Follow ->
        // Skip, etc.) can be applied to the current proxies directly.
        let needs_refresh = (previous.proxy_tls != ProxyTlsMode::Follow
            && proxy_tls == ProxyTlsMode::Follow)
            || (previous.cert_verify != CertVerifyMode::Follow
                && cert_verify == CertVerifyMode::Follow);
        if let Some(meta) = self.subscription_meta.get_mut(&name) {
            meta.proxy_tls = proxy_tls;
            meta.cert_verify = cert_verify;
        }
        self.toast_info(format!(
            "正在{}订阅「{name}」TLS 设置（代理: {} / 证书: {}）…",
            if needs_refresh {
                "刷新并应用"
            } else {
                "应用"
            },
            proxy_tls.label(),
            cert_verify.label()
        ));
        self.spawn_request(async move {
            let result = async {
                if needs_refresh {
                    client.refresh_subscription(&name).await?;
                }
                crate::api::subscription::set_subscription_tls(
                    &client,
                    &config_path,
                    &name,
                    proxy_tls,
                    cert_verify,
                )
                .await
            }
            .await;
            match result {
                Ok(()) => Event::Success(format!(
                    "订阅「{name}」TLS 已更新（代理: {} / 证书: {}）",
                    proxy_tls.label(),
                    cert_verify.label()
                )),
                Err(e) => Event::Error(format!("更新订阅 TLS 失败: {e:#}")),
            }
        });
        false
    }

    fn submit_group(&mut self, form: &mut FormModal, edit: Option<String>) -> bool {
        let name = form.value("name").trim().to_string();
        if name.is_empty() {
            form.error = Some("代理组名称不能为空".into());
            return true;
        }
        if let Some(old_name) = &edit {
            if &name != old_name {
                form.error = Some("暂不支持重命名代理组，请新建后删除旧组".into());
                return true;
            }
        }
        let members: Vec<String> = form
            .value("members")
            .split(',')
            .map(str::trim)
            .filter(|member| !member.is_empty())
            .map(ToString::to_string)
            .collect();
        if members.is_empty() {
            form.error = Some("至少需要一个成员，例如 DIRECT 或节点名".into());
            return true;
        }
        let interval = match parse_optional_u64(&form.value("interval"), "健康检查间隔") {
            Ok(value) => value,
            Err(e) => {
                form.error = Some(format!("{e:#}"));
                return true;
            }
        };
        let tolerance = match parse_optional_u16(&form.value("tolerance"), "容差") {
            Ok(value) => value,
            Err(e) => {
                form.error = Some(format!("{e:#}"));
                return true;
            }
        };
        let url = {
            let value = form.value("url").trim().to_string();
            (!value.is_empty()).then_some(value)
        };
        let body = GroupBody {
            name: name.clone(),
            group_type: form.value("type"),
            proxies: members,
            url,
            interval,
            tolerance,
        };
        if let Some(client) = self.client.clone() {
            let action = edit.map(|old| (old, body.clone()));
            self.toast_info(format!("正在保存代理组「{name}」…"));
            self.spawn_request(async move {
                let result = if let Some((old, body)) = action {
                    client.update_group(&old, &body).await
                } else {
                    client.create_group(&body).await
                };
                match result {
                    Ok(()) => Event::Success(format!("代理组「{name}」已保存")),
                    Err(e) => Event::Error(format!("保存代理组失败: {e:#}")),
                }
            });
        }
        false
    }

    fn submit_rule(&mut self, form: &mut FormModal, edit: Option<usize>) -> bool {
        let rule = form.value("rule").trim().to_string();
        if rule.is_empty() {
            form.error = Some("规则内容不能为空".into());
            return true;
        }
        if let Some(client) = self.client.clone() {
            let rule_for_task = rule.clone();
            self.spawn_request(async move {
                let result = if let Some(index) = edit {
                    client.update_rule(index, &rule_for_task).await
                } else {
                    client.append_rule(&rule_for_task).await
                };
                match result {
                    Ok(()) => Event::Success(if edit.is_some() {
                        "规则已更新".into()
                    } else {
                        "规则已添加".into()
                    }),
                    Err(e) => Event::Error(format!("保存规则失败: {e:#}")),
                }
            });
        }
        false
    }

    fn open_rule_files(&mut self) {
        self.modal = Some(Modal::RuleFiles(RuleFilesModal::new(rule_files::load())));
    }

    fn open_rule_file_editor(&mut self, id: &str) {
        let files = rule_files::load();
        let Some(file) = files.iter().find(|file| file.id == id) else {
            self.toast_err("规则文件不存在");
            return;
        };
        let mut editor = YamlEditorModal::new(
            format!("编辑规则文件 · {}", file.name),
            file.content.clone(),
        );
        editor.rule_file_id = Some(file.id.clone());
        self.modal = Some(Modal::YamlEditor(editor));
    }

    fn apply_rule_files(&mut self) {
        let files = rule_files::load();
        let state = rule_files::load_state();
        let current = rule_files::rules_from_config(&self.config_path);
        let base = if state.base.is_empty() && state.applied.is_empty() {
            // First managed apply: the current rules are the baseline.
            current.clone()
        } else if current != state.applied {
            // Rules were edited outside the manager. Remove the rules this
            // manager contributed last time to recover the baseline.
            let mut base = current.clone();
            rule_files::remove_contributed(&mut base, &state.contributed);
            base
        } else {
            state.base.clone()
        };
        let (rules, contributed, contributing) = rule_files::apply_files(&base, &files);
        if rules.is_empty() {
            self.toast_err(if files.iter().any(|file| file.enabled) {
                "启用的规则文件没有有效规则，且没有可恢复的基线规则"
            } else {
                "没有启用的规则文件，且没有可恢复的基线规则"
            });
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast_err("内核未运行，无法应用规则文件");
            return;
        };
        let count = rules.len();
        let state = rule_files::RuleState {
            base,
            applied: rules.clone(),
            contributed,
        };
        self.toast_info(if contributing == 0 {
            format!("正在恢复基线规则（{count} 条）…")
        } else {
            format!("正在应用 {contributing} 个规则文件（{count} 条规则）…")
        });
        self.spawn_request(async move {
            match client.replace_rules(rules).await {
                Ok(()) => match rule_files::save_state(&state) {
                    Ok(()) => Event::Success(format!("规则已应用：{count} 条")),
                    Err(error) => Event::Error(format!("规则已应用，但保存基线失败: {error:#}")),
                },
                Err(error) => Event::Error(format!("应用规则文件失败: {error:#}")),
            }
        });
    }

    fn save_rule_file_editor(&mut self, editor: &mut YamlEditorModal) -> bool {
        let Some(id) = editor.rule_file_id.clone() else {
            editor.error = Some("没有目标规则文件".into());
            return true;
        };
        let mut files = rule_files::load();
        let Some(index) = files.iter().position(|file| file.id == id) else {
            editor.error = Some("规则文件不存在".into());
            return true;
        };
        files[index].content = editor.text();
        if let Err(error) = rule_files::write_content(&files[index]) {
            editor.error = Some(format!("{error:#}"));
            return true;
        }
        let enabled = files[index].enabled;
        self.open_rule_files();
        if enabled && files.iter().any(|file| file.enabled) {
            self.apply_rule_files();
        }
        false
    }

    fn toggle_rule_file(&mut self, manager: &mut RuleFilesModal) {
        let Some(file) = manager.files.get_mut(manager.selected) else {
            return;
        };
        file.enabled = !file.enabled;
        if let Err(error) = rule_files::save_meta(&manager.files) {
            manager.error = Some(format!("{error:#}"));
            return;
        }
        manager.error = None;
        self.apply_rule_files();
    }

    fn move_rule_file(&mut self, manager: &mut RuleFilesModal, down: bool) {
        let index = manager.selected;
        let Some(target) = (if down {
            index.checked_add(1)
        } else {
            index.checked_sub(1)
        }) else {
            return;
        };
        if target >= manager.files.len() || index >= manager.files.len() {
            return;
        }
        manager.files.swap(index, target);
        manager.selected = target;
        manager.follow = true;
        if let Err(error) = rule_files::save_meta(&manager.files) {
            manager.error = Some(format!("{error:#}"));
            return;
        }
        manager.error = None;
        if manager.files.iter().any(|file| file.enabled) {
            self.apply_rule_files();
        }
    }

    fn handle_rule_files_key(&mut self, manager: &mut RuleFilesModal, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => false,
            KeyCode::Up => {
                manager.up();
                true
            }
            KeyCode::Down => {
                manager.down();
                true
            }
            KeyCode::PageUp => {
                let page = manager.view_height.max(1) as isize;
                manager.scroll_by(-page);
                true
            }
            KeyCode::PageDown => {
                let page = manager.view_height.max(1) as isize;
                manager.scroll_by(page);
                true
            }
            KeyCode::Char(' ') => {
                self.toggle_rule_file(manager);
                true
            }
            KeyCode::Char('b') => {
                let base = rule_files::rules_from_config(&self.config_path);
                if base.is_empty() {
                    manager.error = Some("当前配置没有规则，无法建立基线".into());
                    return true;
                }
                let state = rule_files::RuleState {
                    base: base.clone(),
                    applied: base,
                    contributed: Vec::new(),
                };
                match rule_files::save_state(&state) {
                    Ok(()) => {
                        manager.error = None;
                        self.toast_info("已将当前规则设为基线");
                    }
                    Err(error) => manager.error = Some(format!("{error:#}")),
                }
                true
            }
            KeyCode::Char('a') => {
                self.modal = Some(Modal::Form(rule_file_name_modal(
                    "新建规则文件",
                    FormAction::AddRuleFile,
                    "",
                )));
                false
            }
            KeyCode::Char('e') | KeyCode::Enter => {
                if let Some(file) = manager.selected_file() {
                    let id = file.id.clone();
                    self.open_rule_file_editor(&id);
                }
                false
            }
            KeyCode::Char('r') => {
                if let Some(file) = manager.selected_file() {
                    self.modal = Some(Modal::Form(rule_file_name_modal(
                        "重命名规则文件",
                        FormAction::RenameRuleFile(file.id.clone()),
                        &file.name.clone(),
                    )));
                }
                false
            }
            KeyCode::Char('d') => {
                if let Some(file) = manager.selected_file() {
                    self.modal = Some(Modal::Confirm(ConfirmModal {
                        title: "删除规则文件".into(),
                        message: format!("确定删除规则文件「{}」？", file.name),
                        action: ConfirmAction::DeleteRuleFile(file.id.clone()),
                    }));
                }
                false
            }
            KeyCode::Char('J') => {
                self.move_rule_file(manager, true);
                true
            }
            KeyCode::Char('K') => {
                self.move_rule_file(manager, false);
                true
            }
            _ => true,
        }
    }

    fn submit_add_rule_file(&mut self, form: &mut FormModal) -> bool {
        let mut files = rule_files::load();
        let name = match rule_files::validate_name(&files, &form.value("name"), None) {
            Ok(name) => name,
            Err(error) => {
                form.error = Some(format!("{error:#}"));
                return true;
            }
        };
        let file = rule_files::RuleFile {
            id: rule_files::new_id(&files),
            name,
            enabled: false,
            content: String::new(),
            updated: None,
        };
        if let Err(error) = rule_files::write_content(&file) {
            form.error = Some(format!("{error:#}"));
            return true;
        }
        files.push(file);
        if let Err(error) = rule_files::save_meta(&files) {
            form.error = Some(format!("{error:#}"));
            return true;
        }
        self.open_rule_files();
        false
    }

    fn submit_rename_rule_file(&mut self, form: &mut FormModal, id: &str) -> bool {
        let mut files = rule_files::load();
        let Some(index) = files.iter().position(|file| file.id == id) else {
            form.error = Some("规则文件不存在".into());
            return true;
        };
        let name = match rule_files::validate_name(&files, &form.value("name"), Some(id)) {
            Ok(name) => name,
            Err(error) => {
                form.error = Some(format!("{error:#}"));
                return true;
            }
        };
        files[index].name = name;
        if let Err(error) = rule_files::save_meta(&files) {
            form.error = Some(format!("{error:#}"));
            return true;
        }
        self.open_rule_files();
        false
    }

    fn handle_yaml_editor_key(&mut self, editor: &mut YamlEditorModal, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            if editor.rule_file_id.is_some() {
                return self.save_rule_file_editor(editor);
            }
            editor.error = Some("没有目标规则文件；请从规则文件管理器打开编辑".into());
            return true;
        }
        match key.code {
            KeyCode::Esc => false,
            KeyCode::Enter => {
                editor.newline();
                true
            }
            KeyCode::Tab | KeyCode::BackTab => {
                editor.insert_tab();
                true
            }
            KeyCode::Backspace => {
                editor.backspace();
                true
            }
            KeyCode::Delete => {
                editor.delete();
                true
            }
            KeyCode::Left => {
                editor.left();
                true
            }
            KeyCode::Right => {
                editor.right();
                true
            }
            KeyCode::Up => {
                editor.up();
                true
            }
            KeyCode::Down => {
                editor.down();
                true
            }
            KeyCode::Home => {
                editor.home();
                true
            }
            KeyCode::End => {
                editor.end();
                true
            }
            KeyCode::PageUp => {
                let page = editor.view_height.max(1) as isize;
                editor.scroll_by(-page);
                true
            }
            KeyCode::PageDown => {
                let page = editor.view_height.max(1) as isize;
                editor.scroll_by(page);
                true
            }
            KeyCode::Char(ch) if !ctrl && !alt => {
                editor.insert_char(ch);
                true
            }
            _ => true,
        }
    }

    fn submit_save(&mut self, form: &mut FormModal, page: SettingsPage) -> bool {
        let state = FormState {
            fields: form.fields.clone(),
            selected: form.selected,
            scroll: 0,
            follow: true,
        };
        match self.save_settings_state(&state, page) {
            Ok(()) => false,
            Err(error) => {
                form.error = Some(format!("{error:#}"));
                true
            }
        }
    }

    fn save_settings_state(&mut self, state: &FormState, page: SettingsPage) -> Result<()> {
        let mut yaml = load_yaml(&self.config_path)?;
        match page {
            SettingsPage::Kernel => apply_kernel(&mut yaml, state)?,
            SettingsPage::Dns => apply_dns(&mut yaml, state)?,
            SettingsPage::Sniffer => apply_sniffer(&mut yaml, state)?,
            SettingsPage::GeoData => apply_geodata(&mut yaml, state)?,
        }
        let text = yaml_string(&yaml)?;
        let Some(client) = self.client.clone() else {
            return Err(anyhow!("内核尚未就绪"));
        };
        let message = match page {
            SettingsPage::Kernel => "内核设置已提交",
            SettingsPage::Dns => "DNS 覆写已提交",
            SettingsPage::Sniffer => "嗅探设置已提交",
            SettingsPage::GeoData => "GeoData 设置已提交；自动更新计划需重启内核生效",
        };
        self.settings_save_pending = Some(page);
        self.toast_info("正在应用配置…");
        self.spawn_request(async move {
            match client.put_config_yaml(&text).await {
                Ok(_) => match client.save_config().await {
                    Ok(()) => Event::Success(format!("{message}；监听端口变更需按 R 重启内核")),
                    Err(e) => Event::Error(format!("配置已应用，但写入配置文件失败: {e:#}")),
                },
                Err(e) => Event::Error(format!("应用配置失败: {e:#}")),
            }
        });
        Ok(())
    }

    fn execute_confirm(&mut self, action: &ConfirmAction) {
        match action {
            ConfirmAction::DeleteSubscription(name) => {
                if let Some(client) = self.client.clone() {
                    let name = name.clone();
                    self.spawn_request(async move {
                        match client.delete_subscription(&name).await {
                            Ok(()) => Event::Success(format!("订阅「{name}」已删除")),
                            Err(e) => Event::Error(format!("删除订阅失败: {e:#}")),
                        }
                    });
                }
            }
            ConfirmAction::DeleteGroup(name) => {
                if let Some(client) = self.client.clone() {
                    let name = name.clone();
                    self.spawn_request(async move {
                        match client.delete_group(&name).await {
                            Ok(()) => Event::Success(format!("代理组「{name}」已删除")),
                            Err(e) => Event::Error(format!("删除代理组失败: {e:#}")),
                        }
                    });
                }
            }
            ConfirmAction::DeleteRule(index) => {
                if let Some(client) = self.client.clone() {
                    let index = *index;
                    self.spawn_request(async move {
                        match client.delete_rule(index).await {
                            Ok(()) => Event::Success(format!("规则 #{index} 已删除")),
                            Err(e) => Event::Error(format!("删除规则失败: {e:#}")),
                        }
                    });
                }
            }
            ConfirmAction::CloseConnection(id) => {
                if let Some(client) = self.client.clone() {
                    let id = id.clone();
                    self.spawn_request(async move {
                        match client.close_connection(&id).await {
                            Ok(()) => Event::Success("连接已关闭".into()),
                            Err(e) => Event::Error(format!("关闭连接失败: {e:#}")),
                        }
                    });
                }
            }
            ConfirmAction::CloseAllConnections => {
                if let Some(client) = self.client.clone() {
                    self.spawn_request(async move {
                        match client.close_all_connections().await {
                            Ok(()) => Event::Success("全部连接已关闭".into()),
                            Err(e) => Event::Error(format!("关闭连接失败: {e:#}")),
                        }
                    });
                }
            }
            ConfirmAction::DeleteRuleFile(id) => {
                let mut files = rule_files::load();
                let Some(index) = files.iter().position(|file| file.id == *id) else {
                    return;
                };
                let was_enabled = files[index].enabled;
                files.remove(index);
                rule_files::remove_content(id);
                let _ = rule_files::save_meta(&files);
                self.open_rule_files();
                if was_enabled {
                    self.apply_rule_files();
                }
            }
            ConfirmAction::RestartKernel => self.restart_kernel(),
            ConfirmAction::Quit => self.should_quit = true,
        }
    }

    fn start_background(&mut self) {
        if self.daemon_busy {
            self.toast_info("后台操作正在进行，请稍候…");
            return;
        }
        if self.daemon_attached {
            self.toast_info("后台内核已在运行");
            return;
        }

        self.daemon_busy = true;
        self.daemon_switching = true;
        // Invalidate any in-flight KernelReady from an earlier restart so it
        // cannot install an embedded kernel while the daemon is attached.
        self.kernel_gen = self.kernel_gen.wrapping_add(1);
        self.core = CoreState::Starting;
        self.client = None;
        self.restarting = false;
        let old = self.kernel.take();
        let config_path = self.config_path.clone();
        let home = self.home_dir.clone();
        let event_tx = self.event_tx.clone();
        self.toast_info("正在停止内嵌内核并启动后台内核…");

        tokio::spawn(async move {
            if let Some(mut kernel) = old {
                let _ = tokio::task::spawn_blocking(move || kernel.stop()).await;
            }
            let start_config = config_path.clone();
            let start_home = home.clone();
            let result = tokio::task::spawn_blocking(move || {
                crate::daemon::start_wait(&start_config, start_home.as_deref())
            })
            .await;
            let event = match result {
                Ok(Ok(state)) => Event::DaemonStarted(Ok(state)),
                Ok(Err(error)) => Event::DaemonStarted(Err(format!("{error:#}"))),
                Err(error) => Event::DaemonStarted(Err(format!("后台任务失败: {error}"))),
            };
            let _ = event_tx.send(event);
        });
    }

    fn stop_background(&mut self) {
        if self.daemon_busy {
            self.toast_info("后台操作正在进行，请稍候…");
            return;
        }
        if !self.daemon_attached {
            self.toast_info("当前是内嵌模式，没有需要停止的后台内核");
            return;
        }

        self.daemon_busy = true;
        self.toast_info("正在停止后台内核…");
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(crate::daemon::stop_silent).await;
            let event = match result {
                Ok(Ok(())) => Event::DaemonStopped(Ok(())),
                Ok(Err(error)) => Event::DaemonStopped(Err(format!("{error:#}"))),
                Err(error) => Event::DaemonStopped(Err(format!("后台任务失败: {error}"))),
            };
            let _ = event_tx.send(event);
        });
    }

    fn toggle_autostart(&mut self) {
        if self.daemon_busy {
            self.toast_info("后台操作正在进行，请稍候…");
            return;
        }

        let install = !self.autostart;
        self.daemon_busy = true;
        self.toast_info(if install {
            "正在注册登录自启动…"
        } else {
            "正在移除登录自启动…"
        });
        let config_path = self.config_path.clone();
        let home = self.home_dir.clone();
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                if install {
                    crate::daemon::install_autostart(&config_path, home.as_deref()).map(|_| true)
                } else {
                    crate::daemon::remove_autostart().map(|_| false)
                }
            })
            .await;
            let event = match result {
                Ok(Ok(installed)) => Event::AutostartChanged(Ok(installed)),
                Ok(Err(error)) => Event::AutostartChanged(Err(format!("{error:#}"))),
                Err(error) => Event::AutostartChanged(Err(format!("后台任务失败: {error}"))),
            };
            let _ = event_tx.send(event);
        });
    }

    fn confirm_restart(&mut self) {
        if self.daemon_busy {
            self.toast_info("后台操作正在进行，请稍候…");
            return;
        }
        let mut confirm = if self.daemon_attached {
            ConfirmModal {
                title: "重启后台内核".into(),
                message: "将停止并重新启动后台内核（期间代理会短暂中断）；退出 TUI 后代理仍会继续运行。确定继续吗？".into(),
                action: ConfirmAction::RestartKernel,
            }
        } else {
            restart_confirm()
        };
        if self.settings_dirty {
            confirm
                .message
                .push_str(" 注意：当前有未保存的设置修改，重启后会丢失。");
        }
        self.modal = Some(Modal::Confirm(confirm));
    }

    /// Restart the background daemon: stop the attached process, spawn a
    /// fresh one with the same config/home, and reattach. If stopping fails
    /// and the old daemon is still reachable it stays attached; if starting
    /// the replacement fails, fall back to the embedded kernel.
    fn restart_background(&mut self) {
        if self.daemon_busy {
            self.toast_info("后台操作正在进行，请稍候…");
            return;
        }
        self.daemon_busy = true;
        self.daemon_switching = true;
        self.kernel_gen = self.kernel_gen.wrapping_add(1);
        self.core = CoreState::Starting;
        self.client = None;
        self.restarting = false;
        let config_path = self.config_path.clone();
        let home = self
            .daemon_state
            .as_ref()
            .and_then(|state| state.home.as_deref().map(PathBuf::from))
            .or_else(|| self.home_dir.clone());
        let event_tx = self.event_tx.clone();
        self.toast_info("正在重启后台内核…");
        tokio::spawn(async move {
            let outcome = tokio::task::spawn_blocking(move || match crate::daemon::stop_silent() {
                Ok(()) => match crate::daemon::start_wait(&config_path, home.as_deref()) {
                    Ok(state) => DaemonRestartOutcome::Restarted(state),
                    Err(error) => DaemonRestartOutcome::StartFailed(format!("{error:#}")),
                },
                Err(error) => {
                    let still_running = crate::daemon::running_state();
                    DaemonRestartOutcome::StopFailed {
                        error: format!("{error:#}"),
                        still_running,
                    }
                }
            })
            .await;
            let outcome = outcome.unwrap_or_else(|error| {
                DaemonRestartOutcome::StartFailed(format!("后台任务失败: {error}"))
            });
            let _ = event_tx.send(Event::DaemonStartedForRestart(outcome));
        });
    }

    fn restart_kernel(&mut self) {
        if self.daemon_attached {
            self.restart_background();
            return;
        }
        self.restarting = true;
        self.kernel_gen = self.kernel_gen.wrapping_add(1);
        let generation = self.kernel_gen;
        self.core = CoreState::Starting;
        self.client = None;
        self.toast_info("正在重启 meow-rs 内核…");
        let old = self.kernel.take();
        let config_path = self.config_path.clone();
        let log_tx = self.log_tx.clone();
        let core_tx = self.core_tx.clone();
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            if let Some(mut kernel) = old {
                let _ = tokio::task::spawn_blocking(move || kernel.stop()).await;
            }
            let kernel = core::spawn_kernel(config_path, log_tx, core_tx);
            let _ = event_tx.send(Event::KernelReady(generation, kernel));
        });
    }

    #[cfg(test)]
    fn seed_demo(&mut self) {
        self.core = CoreState::Running {
            api_base: "http://127.0.0.1:9090".into(),
            secret: None,
            listeners: vec![ListenerInfo {
                name: "mixed".into(),
                kind: "mixed".into(),
                listen: "127.0.0.1".into(),
                port: 7890,
                bound: true,
            }],
        };
        self.overview = Overview {
            mode: "rule".into(),
            log_level: "info".into(),
            mixed_port: 7890,
            allow_lan: false,
            controller: "127.0.0.1:9090".into(),
            sniffing: true,
            upload_total: 12_345,
            download_total: 987_654,
            memory: 48 * 1024 * 1024,
            conn_count: 1,
            ..Default::default()
        };
        self.subscriptions = vec![Subscription {
            name: "demo".into(),
            url: "https://example.com/subscription.yaml".into(),
            interval: Some(3600),
            last_updated: Some(1_700_000_000),
            proxy_count: 12,
            group_count: 2,
            rule_count: 30,
        }];
        self.sub_state = table_state(self.subscriptions.len());
        self.groups = vec![ProxyGroup {
            name: "Proxy".into(),
            group_type: "select".into(),
            proxies: vec!["DIRECT".into(), "HK-01".into()],
            now: Some("DIRECT".into()),
            url: Some("https://www.gstatic.com/generate_204".into()),
            interval: Some(300),
            tolerance: Some(50),
        }];
        self.group_state = table_state(self.groups.len());
        self.delays.insert("HK-01".to_string(), DelayState::Ok(88));
        self.delays.insert("DIRECT".to_string(), DelayState::Failed);
        self.rules = vec![RuleRow {
            index: 0,
            rule_type: "DomainSuffix".into(),
            payload: "example.com".into(),
            proxy: "Proxy".into(),
            extra: Default::default(),
        }];
        self.rule_state = table_state(self.rules.len());
        self.proxy_providers = vec![ProviderRow {
            name: "airport".into(),
            vehicle: "HTTP".into(),
            count: 12,
            updated: "2026-12-02T00:00:00Z".into(),
            detail: "https://example.com/sub".into(),
        }];
        self.proxy_provider_state = table_state(self.proxy_providers.len());
        self.rule_providers = vec![ProviderRow {
            name: "ads".into(),
            vehicle: "File".into(),
            count: 100,
            updated: "2026-12-02T00:00:00Z".into(),
            detail: "classical / TextRule".into(),
        }];
        self.rule_provider_state = table_state(self.rule_providers.len());
        self.connections = Connections {
            upload_total: 12_345,
            download_total: 987_654,
            memory: 48 * 1024 * 1024,
            connections: vec![Connection {
                id: "00000000-0000-0000-0000-000000000000".into(),
                upload: 1_024,
                download: 4_096,
                start: "2026-12-02T10:00:00+08:00".into(),
                chains: vec!["Proxy".into(), "HK-01".into()],
                rule: "DomainSuffix".into(),
                rule_payload: "example.com".into(),
                metadata: crate::api::Metadata {
                    network: "tcp".into(),
                    destination_port: 443,
                    host: "example.com".into(),
                    ..Default::default()
                },
            }],
        };
        self.conn_state = table_state(self.connections.connections.len());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SettingsPage {
    Kernel,
    Dns,
    Sniffer,
    GeoData,
}

struct InlineEdit {
    page: SettingsPage,
    index: usize,
    edit: modal::TextEdit,
}

fn settings_page_for_tab(tab: Tab) -> Option<SettingsPage> {
    match tab {
        Tab::Kernel => Some(SettingsPage::Kernel),
        Tab::Dns => Some(SettingsPage::Dns),
        Tab::Sniffer => Some(SettingsPage::Sniffer),
        _ => None,
    }
}

fn table_state(len: usize) -> TableState {
    let mut state = TableState::default();
    if len > 0 {
        state.select(Some(0));
    }
    state
}

fn clamp_table(state: &mut TableState, len: usize) {
    if len == 0 {
        state.select(None);
        return;
    }
    let current = state.selected().unwrap_or(0).min(len - 1);
    state.select(Some(current));
}

fn ensure_table_visible(state: &mut TableState, len: usize, view_height: usize) {
    let height = view_height.max(1);
    let max_offset = len.saturating_sub(height);
    if len == 0 {
        state.select(None);
        *state.offset_mut() = 0;
        return;
    }
    let selected = state.selected().unwrap_or(0).min(len - 1);
    let mut offset = state.offset().min(max_offset);
    if selected < offset {
        offset = selected;
    } else if selected >= offset.saturating_add(height) {
        offset = selected + 1 - height;
    }
    *state.offset_mut() = offset.min(max_offset);
}

fn scroll_table(state: &mut TableState, len: usize, delta: isize, view_height: usize) {
    let height = view_height.max(1);
    let max_offset = len.saturating_sub(height);
    let offset = (state.offset() as isize + delta).clamp(0, max_offset as isize) as usize;
    *state.offset_mut() = offset;
}

fn move_table(state: &mut TableState, len: usize, delta: isize) {
    if len == 0 {
        state.select(None);
        return;
    }
    let current = state.selected().unwrap_or(0) as isize;
    let next = (current + delta).clamp(0, len as isize - 1) as usize;
    state.select(Some(next));
}

/// Move the selection and scroll the viewport just enough to keep it visible.
/// Wheel scrolling uses `scroll_table` instead and leaves the selection alone.
fn move_table_visible(state: &mut TableState, len: usize, delta: isize, view_height: usize) {
    move_table(state, len, delta);
    ensure_table_visible(state, len, view_height);
}

fn restore_selection(form: &mut FormState, selected: usize) {
    if form.fields.is_empty() {
        form.selected = 0;
    } else {
        form.selected = selected.min(form.fields.len() - 1);
    }
}

fn select_table(state: &mut TableState, index: usize, len: usize) {
    if len == 0 {
        state.select(None);
    } else {
        state.select(Some(index.min(len - 1)));
    }
}

fn end_table(state: &mut TableState, len: usize) {
    if len > 0 {
        state.select(Some(len - 1));
    }
}

fn parse_optional_u64(value: &str, label: &str) -> Result<Option<u64>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<u64>()
        .map(Some)
        .map_err(|_| anyhow!("{label} 必须是整数: {value}"))
}

fn parse_optional_u16(value: &str, label: &str) -> Result<Option<u16>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<u16>()
        .map(Some)
        .map_err(|_| anyhow!("{label} 必须是 0-65535 的整数: {value}"))
}

fn restart_confirm() -> ConfirmModal {
    ConfirmModal {
        title: "重启内核".into(),
        message: "将关闭当前所有监听、连接与 DNS 服务，然后重新加载配置。确定继续吗？".into(),
        action: ConfirmAction::RestartKernel,
    }
}

fn filter_modal(title: &str, value: &str, action: FormAction) -> FormModal {
    let mut form = FormModal::new(
        title,
        vec![Field::new(
            "filter",
            "关键字",
            value,
            FieldKind::Text,
            "留空表示清除过滤；匹配名称、类型、内容或目标",
        )],
        action,
        "Enter 或 Ctrl+S 应用过滤",
    );
    // Filtering is a quick action: start typing immediately instead of
    // requiring an extra Enter on the field.
    form.begin_edit();
    form
}

fn add_subscription_modal() -> FormModal {
    FormModal::new(
        "新增订阅",
        vec![
            Field::new("name", "名称", "", FieldKind::Text, "订阅列表中的显示名"),
            Field::new(
                "url",
                "订阅 URL",
                "",
                FieldKind::Text,
                "Clash / Mihomo YAML 订阅地址",
            ),
            Field::new(
                "interval",
                "自动刷新(秒)",
                "",
                FieldKind::Number,
                "留空表示不自动刷新；由 meow-tui 后台执行",
            ),
            Field::new(
                "proxy",
                "下载代理",
                "",
                FieldKind::Text,
                "可选：用于下载订阅的代理或组名",
            ),
            Field::new(
                "proxy-tls",
                "代理TLS",
                "跟随",
                FieldKind::Enum(vec!["跟随".into(), "开启".into(), "关闭".into()]),
                "跟随=按订阅节点自身的 tls 字段；开启/关闭=覆盖该订阅导入节点的 tls（HTTP/SOCKS5/VLESS/VMess 生效）",
            ),
            Field::new(
                "cert-verify",
                "证书校验",
                "跟随",
                FieldKind::Enum(vec!["跟随".into(), "校验".into(), "跳过".into()]),
                "连接代理服务器时是否验证 TLS 证书；AnyTLS/Trojan/Hysteria2 等 TLS-only 协议主要用这个",
            ),
        ],
        FormAction::AddSubscription,
        "Ctrl+S 添加订阅",
    )
}

fn group_modal(group: Option<&ProxyGroup>) -> FormModal {
    let (title, action) = match group {
        Some(group) => (
            format!("编辑代理组 · {}", group.name),
            FormAction::EditGroup(group.name.clone()),
        ),
        None => ("新增代理组".into(), FormAction::AddGroup),
    };
    let fields = vec![
        Field::new(
            "name",
            "名称",
            group.map(|group| group.name.clone()).unwrap_or_default(),
            FieldKind::Text,
            "编辑时不可重命名",
        ),
        Field::new(
            "type",
            "类型",
            group
                .map(|group| group.group_type.clone())
                .unwrap_or_else(|| "select".into()),
            FieldKind::Enum(vec![
                "select".into(),
                "url-test".into(),
                "fallback".into(),
                "load-balance".into(),
                "relay".into(),
            ]),
            "select 手动选择；url-test 自动测速；fallback 故障转移",
        ),
        Field::new(
            "members",
            "成员",
            group
                .map(|group| group.proxies.join(", "))
                .unwrap_or_default(),
            FieldKind::Text,
            "逗号分隔，例如 HK-01, JP-01, DIRECT",
        ),
        Field::new(
            "url",
            "测速 URL",
            group
                .and_then(|group| group.url.clone())
                .unwrap_or_default(),
            FieldKind::Text,
            "url-test / fallback / load-balance 使用",
        ),
        Field::new(
            "interval",
            "测速间隔(秒)",
            group
                .and_then(|group| group.interval)
                .map(|value| value.to_string())
                .unwrap_or_default(),
            FieldKind::Number,
            "健康检查间隔",
        ),
        Field::new(
            "tolerance",
            "容差(ms)",
            group
                .and_then(|group| group.tolerance)
                .map(|value| value.to_string())
                .unwrap_or_default(),
            FieldKind::Number,
            "url-test 在容差内保持当前节点",
        ),
    ];
    FormModal::new(title, fields, action, "Ctrl+S 保存代理组")
}

fn rule_modal(rule: Option<&RuleRow>, raw: Option<String>) -> FormModal {
    let value = raw.unwrap_or_else(|| {
        rule.map(|rule| format!("{},{},{}", rule.rule_type, rule.payload, rule.proxy))
            .unwrap_or_default()
    });
    let (title, action) = match rule {
        Some(rule) => (
            format!("编辑规则 #{}", rule.index),
            FormAction::EditRule(rule.index),
        ),
        None => ("新增规则".into(), FormAction::AddRule),
    };
    FormModal::new(
        title,
        vec![Field::new(
            "rule",
            "规则",
            value,
            FieldKind::Text,
            "格式：TYPE,payload,target[,options]，例如 DOMAIN-SUFFIX,google.com,Proxy",
        )],
        action,
        "Ctrl+S 保存规则",
    )
}

fn rule_file_name_modal(title: &str, action: FormAction, name: &str) -> FormModal {
    FormModal::new(
        title,
        vec![Field::new(
            "name",
            "名称",
            name,
            FieldKind::Text,
            "显示在规则文件列表中；保存后在管理器里按 e 编辑内容",
        )],
        action,
        "Ctrl+S 保存",
    )
}

fn help_modal() -> InfoModal {
    InfoModal {
        title: "快捷键".into(),
        body: [
            "全局",
            "  Tab / Shift+Tab    切换页面",
            "  1-9, 0             直接跳转页面",
            "  r                  刷新当前页面",
            "  R                  重启内核（后台模式会重启后台进程并保持后台运行）",
            "  ?                  显示帮助",
            "  q / Ctrl+C         退出",
            "",
            "鼠标",
            "  点击顶部标签切换页面 · 点击列表行/设置字段行选中",
            "  滚轮/PageUp/PageDown 滚动视图（不移动选中项或光标）· 方向键移动选中项",
            "  代理组点击组头展开、点击节点切换",
            "  Shift+拖动 可选择终端文本",
            "",
            "订阅",
            "  ↑↓ 选择 · Enter 刷新 · u 刷新全部 · t 打开订阅 TLS 设置（传输 TLS / 证书校验）",
            "  f 过滤 · c 清除过滤 · a 新增 · d 删除",
            "",
            "代理组",
            "  ↑↓ 在组和节点间移动 · Enter 展开/折叠组，或在节点上切换 · ←→ 折叠/展开",
            "  节点按窗口宽度自动排成多列 · t 测速组 · T 测速选中节点/当前节点 · s 排序 · f 过滤",
            "  url-test / fallback / load-balance / relay 是自动组，不能手动指定节点",
            "  fallback 按顺序使用第一个可用节点；需要手动选择请按 e 把类型改成 select",
            "  a 新增 · e 编辑 · d 删除代理组",
            "",
            "规则",
            "  ↑↓ 选择 · a 新增 · e 编辑 · d 删除 · o 规则文件 · J/K 下移/上移 · 空格 禁用",
            "  f 过滤 · c 清除过滤",
            "  规则文件：空格 开关 · e 编辑内容 · r 重命名 · J/K 排序 · b 设基线",
            "  +rules: 前置到基线 · rules+: 追加 · rules: 替换；不会重复叠加",
            "",
            "外部资源 / GeoData",
            "  ←→ 切换 GeoData / 代理提供者 / 规则提供者 · g 直达 GeoData · ↑↓ 选择 · Enter 刷新",
            "  GeoData：e 编辑 URL / 自动更新 / 间隔；u 或 Enter 立即更新",
            "  meow-rs 固定使用 Country MMDB + geosite.dat；更新后重启内核才会重新加载",
            "",
            "连接",
            "  ↑↓ 选择 · Enter 详情 · d 关闭 · D 全部关闭 · f 过滤 · c 清除过滤",
            "  s 切换排序：默认 / 下载 / 上传 / 时间 / 目标",
            "",
            "日志",
            "  ↑↓ 滚动 · g/G 顶部/底部 · p 暂停/恢复跟随 · f 文本过滤 · l 级别过滤",
            "  c 清除过滤 · C 清空日志",
            "",
            "概览",
            "  m 切换 rule / global / direct 模式",
            "  实时上传/下载速度与最近 90 个采样的小型流量图",
            "",
            "内核 / DNS / 嗅探",
            "  ↑↓ 选择字段 · Enter/e 原位编辑或切换 · Ctrl+S 保存 · Esc 取消当前编辑",
            "  文本/数字直接输入；布尔/枚举项用 Enter、空格或 ←→ 切换",
            "  DNS 页：f 清空 DNS 缓存 · F 清空 Fake-IP 映射",
            "",
            "后台内核 / 自启动（内核页）",
            "  b  启动后台内核并切换（退出 TUI 后代理继续运行）",
            "  R  重启后台内核（管理后台进程时无需退出 TUI）",
            "  x  停止后台内核并切回内嵌模式",
            "  a  启用 / 移除登录自启动",
            "",
            "表单",
            "  ↑↓ 选择 · Enter 编辑/切换 · Ctrl+S 提交 · Esc 取消",
            "",
            "提示：内核设置中的端口、监听地址等保存后需要按 R 重启内核才会重新绑定。",
        ]
        .join("\n"),
        scroll: 0,
    }
}

fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// Convert the daemon's wall-clock start timestamp into an `Instant` so the
/// overview shows the daemon's real uptime instead of resetting to zero on
/// every TUI attach.
fn instant_from_epoch(seconds: i64) -> Instant {
    let now = crate::api::subscription::now_secs();
    let elapsed = now.saturating_sub(seconds).max(0) as u64;
    Instant::now()
        .checked_sub(Duration::from_secs(elapsed))
        .unwrap_or_else(Instant::now)
}

/// Install the tracing subscriber used by both the TUI and the embedded kernel.
pub fn init_logging(
    log_store: LogStore,
    log_tx: broadcast::Sender<LogMessage>,
    config_level: tracing_subscriber::filter::LevelFilter,
) {
    use tracing_subscriber::filter::LevelFilter;
    use tracing_subscriber::prelude::*;

    let initial = match std::env::var("RUST_LOG")
        .ok()
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("debug") => LevelFilter::DEBUG,
        Some("warn") | Some("warning") => LevelFilter::WARN,
        Some("error") => LevelFilter::ERROR,
        Some("silent") | Some("off") => LevelFilter::OFF,
        Some("info") => LevelFilter::INFO,
        _ => config_level,
    };
    let (filter, handle) = tracing_subscriber::reload::Layer::new(initial);

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(
            meow_api::log_stream::LogBroadcastLayer { tx: log_tx }.with_filter(LevelFilter::TRACE),
        )
        .with(TuiLogLayer::new(log_store))
        .try_init();

    // The REST API's `PATCH /configs {"log-level": ...}` calls this hook.
    meow_api::log_stream::install_log_reloader(move |level| {
        let level = match level.to_ascii_lowercase().as_str() {
            "debug" => LevelFilter::DEBUG,
            "info" => LevelFilter::INFO,
            "warning" | "warn" => LevelFilter::WARN,
            "error" => LevelFilter::ERROR,
            "silent" => LevelFilter::OFF,
            other => return Err(format!("未知日志级别: {other}")),
        };
        handle
            .modify(|current| *current = level)
            .map_err(|e| e.to_string())
    });
}

pub fn bytes_label(value: i64) -> String {
    human_bytes(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_edit_in_place_without_modal() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Kernel;
        let index = app
            .kernel_form
            .fields
            .iter()
            .position(|field| field.key == "external-controller")
            .unwrap();
        app.kernel_form.selected = index;
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.modal.is_none());
        assert!(app.inline_edit_value().is_some());
        app.handle_key(KeyEvent::new(KeyCode::Char('9'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.inline_edit_value().is_none());
        assert!(app
            .kernel_form
            .value("external-controller")
            .is_some_and(|value| value.ends_with('9')));
        assert!(app.settings_dirty);
    }

    #[test]
    fn filter_modal_applies_with_enter() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Rules;
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        assert!(matches!(app.modal, Some(Modal::Form(_))));
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.modal.is_none());
        assert_eq!(app.rule_filter, "x");
    }

    #[test]
    fn log_pause_freezes_snapshot() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Logs;
        {
            let mut store = app.log_store.lock().unwrap();
            store.push_back(LogEntry {
                time: "01:02:03".into(),
                level: "INFO",
                target: "test".into(),
                message: "first".into(),
            });
        }
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert!(app.log_paused);
        assert_eq!(app.log_snapshot.as_ref().map(Vec::len), Some(1));
        {
            let mut store = app.log_store.lock().unwrap();
            store.push_back(LogEntry {
                time: "01:02:04".into(),
                level: "INFO",
                target: "test".into(),
                message: "second".into(),
            });
        }
        assert_eq!(app.log_snapshot.as_ref().map(Vec::len), Some(1));
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert!(!app.log_paused);
        assert!(app.log_snapshot.is_none());
    }

    #[test]
    fn late_kernel_ready_keeps_running_state() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        assert!(matches!(app.core, CoreState::Running { .. }));
        let (tx, _rx) = std_mpsc::channel();
        let kernel = core::spawn_kernel(
            PathBuf::from("__missing_config_for_test__.yaml"),
            app.log_tx.clone(),
            tx,
        );
        app.handle_event(Event::KernelReady(app.kernel_gen, kernel));
        assert!(matches!(app.core, CoreState::Running { .. }));
        assert!(app.kernel.is_some());

        let mut stale = App::for_test(PathBuf::from("config.example.yaml"));
        let (tx, _rx) = std_mpsc::channel();
        let kernel = core::spawn_kernel(
            PathBuf::from("__missing_config_for_test__.yaml"),
            stale.log_tx.clone(),
            tx,
        );
        stale.kernel_gen = stale.kernel_gen.wrapping_add(1);
        stale.handle_event(Event::KernelReady(0, kernel));
        assert!(stale.kernel.is_none());
    }

    #[test]
    fn quit_warns_about_unsaved_settings() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Kernel;
        let index = app
            .kernel_form
            .fields
            .iter()
            .position(|field| field.key == "external-controller")
            .unwrap();
        app.kernel_form.selected = index;
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('9'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(!app.should_quit);
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(app.should_quit);
    }

    #[test]
    fn only_select_groups_allow_manual_choice() {
        assert!(group_allows_manual_selection("select"));
        for automatic in ["url-test", "fallback", "load-balance", "relay"] {
            assert!(!group_allows_manual_selection(automatic), "{automatic}");
        }
        let legacy = ProxyGroup {
            name: "Proxy".into(),
            group_type: "select".into(),
            proxies: vec!["DIRECT".into()],
            now: Some("DIRECT".into()),
            url: None,
            interval: None,
            tolerance: None,
        };
        assert!(is_legacy_default_group(&legacy));
    }

    #[test]
    fn wheel_scroll_moves_viewport_not_selection() {
        let mut state = TableState::default();
        state.select(Some(5));
        scroll_table(&mut state, 30, 3, 6);
        assert_eq!(state.selected(), Some(5));
        assert_eq!(state.offset(), 3);

        // Moving the selection back must bring it into view without losing
        // the independent scroll offset semantics.
        state.select(Some(0));
        ensure_table_visible(&mut state, 30, 6);
        assert_eq!(state.offset(), 0);
    }

    #[test]
    fn wheel_scrolls_settings_without_moving_selection() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Kernel;
        app.list_view_height = 5;
        app.kernel_form.selected = 0;
        app.kernel_form.scroll = 0;
        app.handle_scroll(1);
        assert_eq!(app.kernel_form.selected, 0);
        assert_eq!(app.kernel_form.scroll, 3);
        assert!(!app.kernel_form.follow);
        app.handle_scroll(-1);
        assert_eq!(app.kernel_form.selected, 0);
        assert_eq!(app.kernel_form.scroll, 0);
    }

    #[test]
    fn unbound_kernel_listeners_are_reported_as_failure() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.on_kernel_started(KernelInfo {
            api_base: "http://127.0.0.1:12345".into(),
            secret: None,
            listeners: vec![ListenerInfo {
                name: "mixed".into(),
                kind: "mixed".into(),
                listen: "127.0.0.1".into(),
                port: 7890,
                bound: false,
            }],
        });
        assert!(matches!(app.core, CoreState::Failed(_)));
        assert!(app.client.is_none());
    }

    #[test]
    fn keyboard_navigation_keeps_selection_visible() {
        let mut state = TableState::default();
        state.select(Some(0));
        move_table_visible(&mut state, 100, 10, 5);
        assert_eq!(state.selected(), Some(10));
        assert_eq!(state.offset(), 6);
    }
}
