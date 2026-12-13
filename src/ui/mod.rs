use std::io::Stdout;

use anyhow::Result;
use crossterm::cursor;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Sparkline, Table, TableState, Tabs, Wrap,
};
use ratatui::{Frame, Terminal};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::modal::{
    ConfirmModal, FormModal, InfoModal, Modal, RuleFilesModal, YamlEditorModal,
};
use crate::app::{bytes_label, App, CoreState, GroupRow, Tab, Toast, ToastKind};
use crate::core::log::LogEntry;
use crate::form::{Field, FieldKind};

// Only terminal-standard colours and `Reset` are used here. `Reset` maps to
// the terminal's default foreground/background, and the named colours map to
// the user's ANSI palette, so the TUI follows light/dark themes automatically.
// Selection uses the REVERSED modifier for the same reason.
const BG: Color = Color::Reset;
const PANEL: Color = Color::Reset;
const PANEL_ALT: Color = Color::Reset;
const BORDER: Color = Color::DarkGray;
const ACCENT: Color = Color::Cyan;
const ACCENT_DIM: Color = Color::DarkGray;
const GOLD: Color = Color::Yellow;
const TEXT: Color = Color::Reset;
const MUTED: Color = Color::DarkGray;
const GREEN: Color = Color::Green;
const RED: Color = Color::Red;
const YELLOW: Color = Color::Yellow;

pub type TuiBackend = CrosstermBackend<Stdout>;
pub type TuiTerminal = Terminal<TuiBackend>;

pub fn init_terminal() -> Result<TuiTerminal> {
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, cursor::Hide)?;
    // Mouse capture is optional; a terminal that does not support it should
    // still get a usable keyboard-only TUI.
    let _ = execute!(stdout, EnableMouseCapture);
    let _ = execute!(stdout, EnableBracketedPaste);
    let backend = CrosstermBackend::new(stdout);
    let terminal = Terminal::new(backend)?;
    Ok(terminal)
}

pub fn restore_terminal(terminal: &mut TuiTerminal) -> Result<()> {
    disable_raw_mode()?;
    let _ = execute!(terminal.backend_mut(), DisableMouseCapture);
    let _ = execute!(terminal.backend_mut(), DisableBracketedPaste);
    execute!(terminal.backend_mut(), LeaveAlternateScreen, cursor::Show)?;
    terminal.show_cursor()?;
    Ok(())
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    app.screen = area;
    frame.render_widget(Block::default().style(Style::default().bg(BG)), area);

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(area);

    draw_header(frame, layout[0], app);
    draw_body(frame, layout[1], app);
    draw_footer(frame, layout[2], app);

    if let Some(toast) = &app.toast {
        draw_toast(frame, area, toast);
    }
    if let Some(modal) = &mut app.modal {
        draw_modal(frame, area, modal);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    frame.render_widget(
        Block::default()
            .borders(Borders::BOTTOM)
            .border_style(Style::default().fg(BORDER))
            .style(Style::default().bg(BG)),
        area,
    );

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .margin(0)
        .split(area);

    let (status_color, status_text, api_text) = match &app.core {
        CoreState::Starting => (YELLOW, "启动中", "kernel starting".to_string()),
        CoreState::Running {
            api_base,
            listeners,
            ..
        } => {
            let bound = listeners.iter().filter(|listener| listener.bound).count();
            (
                GREEN,
                if app.daemon_attached {
                    "后台运行"
                } else {
                    "运行中"
                },
                format!("{api_base}  ·  {bound} 个监听"),
            )
        }
        CoreState::Failed(message) => (RED, "启动失败", truncate(message, 80)),
        CoreState::Stopped => (MUTED, "已停止", "press R to restart".to_string()),
    };

    let mode = if app.overview.mode.is_empty() {
        "—"
    } else {
        app.overview.mode.as_str()
    };
    let port = if app.overview.mixed_port > 0 {
        format!("混合 :{}", app.overview.mixed_port)
    } else {
        "混合 :—".to_string()
    };

    let line = Line::from(vec![
        Span::styled(
            " meow",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "-tui",
            Style::default().fg(TEXT).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ratatui × meow-rs", Style::default().fg(MUTED)),
        Span::raw("   "),
        Span::styled("● ", Style::default().fg(status_color)),
        Span::styled(
            status_text,
            Style::default()
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(api_text, Style::default().fg(MUTED)),
        Span::raw("   "),
        Span::styled(format!("[{mode}]"), Style::default().fg(GOLD)),
        Span::raw(" "),
        Span::styled(port, Style::default().fg(MUTED)),
    ]);
    frame.render_widget(Paragraph::new(line).style(Style::default().bg(BG)), rows[0]);

    let compact = area.width < 80;
    let titles: Vec<Line> = Tab::ALL
        .iter()
        .enumerate()
        .map(|(index, tab)| {
            if compact {
                Line::from(Span::styled(tab.title(), Style::default().fg(MUTED)))
            } else {
                let key = if index == 9 {
                    "0".to_string()
                } else {
                    (index + 1).to_string()
                };
                Line::from(vec![
                    Span::styled(format!("{key} "), Style::default().fg(ACCENT_DIM)),
                    Span::styled(tab.title(), Style::default().fg(MUTED)),
                ])
            }
        })
        .collect();

    let tabs = Tabs::new(titles)
        .select(app.tab.index())
        .padding("", "")
        .divider(Span::styled(" ", Style::default().fg(BORDER)))
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_widget(tabs, rows[1]);
}

fn draw_body(frame: &mut Frame, area: Rect, app: &mut App) {
    match app.tab {
        Tab::Overview => draw_overview(frame, area, app),
        Tab::Subscriptions => draw_subscriptions(frame, area, app),
        Tab::Groups => draw_groups(frame, area, app),
        Tab::Rules => draw_rules(frame, area, app),
        Tab::Resources => draw_resources(frame, area, app),
        Tab::Connections => draw_connections(frame, area, app),
        Tab::Kernel => draw_settings(frame, area, app, SettingsKind::Kernel),
        Tab::Dns => draw_settings(frame, area, app, SettingsKind::Dns),
        Tab::Sniffer => draw_settings(frame, area, app, SettingsKind::Sniffer),
        Tab::Logs => draw_logs(frame, area, app),
    }
}

fn panel(title: impl Into<String>) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .title(Span::styled(
            format!(" {} ", title.into()),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(PANEL))
}

fn panel_active(title: impl Into<String>) -> Block<'static> {
    panel(title).border_style(Style::default().fg(ACCENT))
}

fn base_table(rows: Vec<Row<'static>>, widths: Vec<Constraint>) -> Table<'static> {
    Table::new(rows, widths)
        .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD))
        .highlight_symbol("▸ ")
}

fn header_row(cells: &[&str]) -> Row<'static> {
    Row::new(cells.iter().map(|cell| Cell::from((*cell).to_string())))
        .style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
        .bottom_margin(0)
}

// ── Overview ───────────────────────────────────────────────────────────

fn draw_overview(frame: &mut Frame, area: Rect, app: &mut App) {
    let show_traffic = area.height >= 26;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(13),
            Constraint::Length(if show_traffic { 5 } else { 0 }),
            Constraint::Min(3),
        ])
        .split(area);
    let top = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(chunks[0]);
    let left_value_width = top[0].width.saturating_sub(12) as usize;

    let mut left = vec![
        kv(
            "状态",
            app.core.label(),
            if app.core.is_running() { GREEN } else { RED },
        ),
        kv(
            "形态",
            if app.daemon_attached {
                "后台守护"
            } else {
                "内嵌"
            },
            ACCENT,
        ),
        kv("模式", &app.overview.mode, GOLD),
        kv(
            "控制接口",
            &if app.overview.controller.is_empty() {
                "—".to_string()
            } else {
                truncate(&app.overview.controller, left_value_width)
            },
            TEXT,
        ),
        kv("混合端口", &port_label(app.overview.mixed_port), TEXT),
        kv("HTTP 端口", &port_label(app.overview.http_port), TEXT),
        kv("SOCKS 端口", &port_label(app.overview.socks_port), TEXT),
        kv(
            "局域网",
            if app.overview.allow_lan {
                "允许"
            } else {
                "仅本机"
            },
            TEXT,
        ),
        kv(
            "DNS 嗅探",
            if app.overview.sniffing {
                "已启用"
            } else {
                "未启用"
            },
            if app.overview.sniffing { GREEN } else { MUTED },
        ),
    ];

    if let CoreState::Running {
        api_base, secret, ..
    } = &app.core
    {
        let api = if secret.is_some() {
            format!("{api_base} · Bearer")
        } else {
            api_base.clone()
        };
        left.push(kv("API", &truncate(&api, left_value_width), MUTED));
    }
    left.push(kv(
        "运行时长",
        &format_uptime(app.started_at.elapsed()),
        MUTED,
    ));
    if let CoreState::Failed(message) = &app.core {
        left.push(Line::from(vec![
            Span::styled(
                format!("{} ", pad_display("错误", 10)),
                Style::default().fg(MUTED),
            ),
            Span::styled(truncate(message, 60), Style::default().fg(RED)),
        ]));
    }

    frame.render_widget(
        Paragraph::new(Text::from(left))
            .block(panel("内核状态"))
            .wrap(Wrap { trim: true }),
        top[0],
    );

    let mut right = vec![
        kv("上传总计", &bytes_label(app.overview.upload_total), ACCENT),
        kv("下载总计", &bytes_label(app.overview.download_total), GREEN),
        kv("活动连接", &app.overview.conn_count.to_string(), GOLD),
        kv("内存占用", &bytes_label(app.overview.memory as i64), TEXT),
        kv("日志级别", &app.overview.log_level, TEXT),
    ];
    if let Some(group) = app.groups.iter().find(|group| group.now.is_some()) {
        let current = format!("{} → {}", group.name, group.now.as_deref().unwrap_or("—"));
        right.push(kv("当前节点", &truncate(&current, 42), ACCENT));
    }
    if let CoreState::Running { listeners, .. } = &app.core {
        right.push(Line::from(""));
        right.push(Line::from(Span::styled(
            "监听端口",
            Style::default().fg(MUTED).add_modifier(Modifier::BOLD),
        )));
        for listener in listeners.iter().take(3) {
            let state = if listener.bound { "●" } else { "○" };
            let color = if listener.bound { GREEN } else { MUTED };
            right.push(Line::from(vec![
                Span::styled(format!("  {state} "), Style::default().fg(color)),
                Span::styled(
                    format!("{} ", pad_display(&listener.name, 10)),
                    Style::default().fg(TEXT),
                ),
                Span::styled(
                    format!("{} ", pad_display(&listener.kind, 10)),
                    Style::default().fg(ACCENT_DIM),
                ),
                Span::styled(
                    if listener.bound {
                        format!("{}:{}", listener.listen, listener.port)
                    } else {
                        "未启动".to_string()
                    },
                    Style::default().fg(MUTED),
                ),
            ]));
        }
    }

    frame.render_widget(
        Paragraph::new(Text::from(right))
            .block(panel("流量与监听"))
            .wrap(Wrap { trim: true }),
        top[1],
    );

    if show_traffic {
        draw_traffic_panel(frame, chunks[1], app);
    }

    let logs = recent_log_lines(app, chunks[2].height.saturating_sub(2) as usize);
    frame.render_widget(
        Paragraph::new(Text::from(logs))
            .block(panel("最近日志"))
            .wrap(Wrap { trim: false }),
        chunks[2],
    );
}

fn draw_traffic_panel(frame: &mut Frame, area: Rect, app: &App) {
    let halves = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let up: Vec<u64> = app.traffic_up.iter().copied().collect();
    let down: Vec<u64> = app.traffic_down.iter().copied().collect();
    let up_max = up.iter().copied().max().unwrap_or(0).max(1);
    let down_max = down.iter().copied().max().unwrap_or(0).max(1);

    frame.render_widget(
        Sparkline::default()
            .block(panel(format!(
                "实时上传 · {} · 最近 90 个采样",
                speed_label(app.overview.up_speed)
            )))
            .data(&up)
            .max(up_max)
            .style(Style::default().fg(ACCENT)),
        halves[0],
    );
    frame.render_widget(
        Sparkline::default()
            .block(panel(format!(
                "实时下载 · {} · 最近 90 个采样",
                speed_label(app.overview.down_speed)
            )))
            .data(&down)
            .max(down_max)
            .style(Style::default().fg(GREEN)),
        halves[1],
    );
}

// ── Subscriptions ──────────────────────────────────────────────────────

fn draw_subscriptions(frame: &mut Frame, area: Rect, app: &mut App) {
    let subscriptions = app.filtered_subscriptions();
    let tier = if area.width >= 110 {
        3
    } else if area.width >= 90 {
        2
    } else if area.width >= 68 {
        1
    } else {
        0
    };
    let mut rows: Vec<Row<'static>> = subscriptions
        .iter()
        .map(|sub| {
            let counts = format!(
                "{} 节点 · {} 组 · {} 规则",
                sub.proxy_count, sub.group_count, sub.rule_count
            );
            let meta = app
                .subscription_meta
                .get(&sub.name)
                .copied()
                .unwrap_or_default();
            let tls_color = match meta.proxy_tls {
                crate::api::subscription::ProxyTlsMode::Follow => MUTED,
                crate::api::subscription::ProxyTlsMode::On => GREEN,
                crate::api::subscription::ProxyTlsMode::Off => YELLOW,
            };
            let cert_color = match meta.cert_verify {
                crate::api::subscription::CertVerifyMode::Follow => MUTED,
                crate::api::subscription::CertVerifyMode::Verify => GREEN,
                crate::api::subscription::CertVerifyMode::Skip => YELLOW,
            };
            let refresh = sub
                .interval
                .map(|value| format!("{value}s"))
                .unwrap_or_else(|| "手动".into());
            let updated = format_ts(sub.last_updated);
            let tls_cert = format!("{} / {}", meta.proxy_tls.label(), meta.cert_verify.label());
            let tls_cert_color = if meta.proxy_tls == crate::api::subscription::ProxyTlsMode::Follow
                && meta.cert_verify == crate::api::subscription::CertVerifyMode::Follow
            {
                MUTED
            } else {
                YELLOW
            };
            let cells = match tier {
                3 => vec![
                    Cell::from(sub.name.clone()),
                    Cell::from(truncate(&sub.url, 40)),
                    Cell::from(meta.proxy_tls.label()).style(Style::default().fg(tls_color)),
                    Cell::from(meta.cert_verify.label()).style(Style::default().fg(cert_color)),
                    Cell::from(refresh),
                    Cell::from(updated),
                    Cell::from(counts),
                ],
                2 => vec![
                    Cell::from(sub.name.clone()),
                    Cell::from(truncate(&sub.url, 40)),
                    Cell::from(tls_cert).style(Style::default().fg(tls_cert_color)),
                    Cell::from(refresh),
                    Cell::from(updated),
                    Cell::from(counts),
                ],
                1 => vec![
                    Cell::from(sub.name.clone()),
                    Cell::from(truncate(&sub.url, 40)),
                    Cell::from(refresh),
                    Cell::from(counts),
                ],
                _ => vec![
                    Cell::from(sub.name.clone()),
                    Cell::from(truncate(&sub.url, 40)),
                    Cell::from(counts),
                ],
            };
            Row::new(cells)
        })
        .collect();

    let filtered_len = subscriptions.len();
    let total = app.subscriptions.len();
    let filter = if app.sub_filter.trim().is_empty() {
        String::new()
    } else {
        format!(" · 过滤: {}", app.sub_filter.trim())
    };
    drop(subscriptions);

    if let Some(selected) = app.sub_state.selected() {
        if let Some(row) = rows.get_mut(selected) {
            *row = row.clone().style(selected_style());
        }
    }
    let view_height = area.height.saturating_sub(3).max(1) as usize;
    app.list_view_height = view_height;
    let offset = app
        .sub_state
        .offset()
        .min(rows.len().saturating_sub(view_height));
    *app.sub_state.offset_mut() = offset;
    let rows: Vec<Row<'static>> = rows.into_iter().skip(offset).take(view_height).collect();

    let (widths, headers): (Vec<Constraint>, &[&str]) = match tier {
        3 => (
            vec![
                Constraint::Percentage(16),
                Constraint::Percentage(30),
                Constraint::Percentage(10),
                Constraint::Percentage(8),
                Constraint::Percentage(9),
                Constraint::Percentage(13),
                Constraint::Percentage(14),
            ],
            &[
                "名称",
                "URL",
                "代理TLS",
                "证书",
                "自动刷新",
                "最近更新",
                "贡献",
            ],
        ),
        2 => (
            vec![
                Constraint::Percentage(20),
                Constraint::Percentage(34),
                Constraint::Percentage(14),
                Constraint::Percentage(10),
                Constraint::Percentage(10),
                Constraint::Percentage(12),
            ],
            &["名称", "URL", "TLS / 证书", "自动刷新", "最近更新", "贡献"],
        ),
        1 => (
            vec![
                Constraint::Percentage(26),
                Constraint::Percentage(46),
                Constraint::Percentage(12),
                Constraint::Percentage(16),
            ],
            &["名称", "URL", "自动刷新", "贡献"],
        ),
        _ => (
            vec![
                Constraint::Percentage(32),
                Constraint::Percentage(50),
                Constraint::Percentage(18),
            ],
            &["名称", "URL", "贡献"],
        ),
    };
    let table = base_table(rows, widths)
        .header(header_row(headers))
        .block(panel(format!(
            "订阅管理 · {filtered_len}/{total} 项{filter}"
        )));

    frame.render_widget(table, area);

    if total == 0 {
        draw_empty(
            frame,
            area,
            "还没有订阅\n按 a 添加一个 Clash / Mihomo YAML 订阅",
        );
    } else if filtered_len == 0 {
        draw_empty(
            frame,
            area,
            "没有匹配的订阅\n按 f 修改过滤条件，或 c 清除过滤",
        );
    }
}

// ── Proxy groups ───────────────────────────────────────────────────────

fn draw_groups(frame: &mut Frame, area: Rect, app: &mut App) {
    let groups = app.filtered_groups();
    let filtered_len = groups.len();
    let total = app.groups.len();
    let member_total: usize = groups.iter().map(|group| group.proxies.len()).sum();
    drop(groups);
    let filter = if app.group_filter.trim().is_empty() {
        String::new()
    } else {
        format!(" · 过滤: {}", app.group_filter.trim())
    };

    let inner_width = area.width.saturating_sub(2) as usize;
    let inner_height = area.height.saturating_sub(2) as usize;
    let view_height = inner_height.max(1);
    let columns = crate::app::group_columns_for_width(inner_width);
    let cell_width = (inner_width / columns).max(1);
    // icon(3) + spaces(4) + mechanism(12) + delay(9) + nodes(9) = 37
    let flexible = inner_width.saturating_sub(37);
    let name_width = ((flexible * 3) / 5).clamp(16, 36);
    let current_width = flexible.saturating_sub(name_width).clamp(12, 30);
    app.group_view_width = inner_width;
    app.group_view_x = area.x as usize + 1;
    app.group_columns = columns;
    app.group_view_height = view_height;

    let logical = app.group_rows();
    let visual = app.group_visual_rows();
    let mut lines: Vec<Line<'static>> = Vec::new();
    for items in visual {
        let Some(&first) = items.first() else {
            continue;
        };
        match logical.get(first) {
            Some(GroupRow::Group { name }) => {
                let Some(group) = app.groups.iter().find(|group| group.name == name.as_str())
                else {
                    continue;
                };
                let expanded = app.expanded_groups.contains(name);
                let (delay_text, delay_color) = group
                    .now
                    .as_deref()
                    .map(|node| delay_for(app, node))
                    .unwrap_or_else(|| ("—".to_string(), BORDER));
                let current = group.now.clone().unwrap_or_else(|| "—".into());
                let automatic = !crate::app::group_allows_manual_selection(&group.group_type);
                let mut line = Line::from(vec![
                    Span::styled(
                        format!(" {} ", if expanded { "▾" } else { "▸" }),
                        Style::default().fg(if expanded { ACCENT } else { MUTED }),
                    ),
                    Span::styled(
                        pad_display(&name, name_width),
                        Style::default().fg(TEXT).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                    Span::styled(
                        pad_display(group_mechanism_label(&group.group_type), 12),
                        if automatic {
                            Style::default().fg(GOLD)
                        } else {
                            Style::default().fg(MUTED)
                        },
                    ),
                    Span::raw(" "),
                    Span::styled(
                        pad_display(&current, current_width),
                        Style::default().fg(ACCENT),
                    ),
                    Span::raw(" "),
                    Span::styled(
                        pad_display(&delay_text, 9),
                        Style::default().fg(delay_color),
                    ),
                    Span::raw(" "),
                    Span::styled(
                        pad_display(&format!("{} 节点", group.proxies.len()), 9),
                        Style::default().fg(MUTED),
                    ),
                    Span::raw(
                        " ".repeat(inner_width.saturating_sub(37 + name_width + current_width)),
                    ),
                ]);
                if app.group_state.selected() == Some(first) {
                    line = line.style(selected_style());
                }
                lines.push(line);
            }
            Some(GroupRow::Member { .. }) => {
                let mut spans = Vec::new();
                for item_index in items {
                    let Some(GroupRow::Member { group, member }) = logical.get(item_index) else {
                        continue;
                    };
                    let Some(parent) = app.groups.iter().find(|item| item.name == *group) else {
                        continue;
                    };
                    let selected = app.group_state.selected() == Some(item_index);
                    spans.extend(group_member_cell(app, parent, member, cell_width, selected));
                }
                lines.push(Line::from(spans));
            }
            None => {}
        }
    }

    app.group_scroll = app
        .group_scroll
        .min(lines.len().saturating_sub(view_height));
    let visible: Vec<Line<'static>> = lines
        .into_iter()
        .skip(app.group_scroll)
        .take(view_height)
        .collect();
    frame.render_widget(
        Paragraph::new(Text::from(visible)).block(panel(format!(
            "代理组与节点 · {filtered_len}/{total} 组 · {member_total} 节点{filter}{} · {columns} 列",
            if app.sort_members_by_delay {
                " · 延迟排序"
            } else {
                ""
            }
        ))),
        area,
    );

    if total == 0 {
        draw_empty(
            frame,
            area,
            "还没有代理组\n按 a 新建一个 select / url-test / fallback 组",
        );
    } else if filtered_len == 0 {
        draw_empty(
            frame,
            area,
            "没有匹配的代理组\n按 f 修改过滤条件，或 c 清除过滤",
        );
    }
}

fn group_member_cell(
    app: &App,
    group: &crate::api::ProxyGroup,
    member: &str,
    width: usize,
    selected: bool,
) -> Vec<Span<'static>> {
    let current = group.now.as_deref() == Some(member);
    let (delay_text, delay_color) = delay_for(app, member);
    let marker = if current { "● " } else { "○ " };
    let delay_width = display_width(&delay_text);
    let name_width = width.saturating_sub(2 + 1 + delay_width);
    let name = truncate(member, name_width);
    let padding = width.saturating_sub(2 + display_width(&name) + delay_width);
    let mut spans = vec![
        Span::styled(
            marker.to_string(),
            Style::default().fg(if current { GREEN } else { MUTED }),
        ),
        Span::styled(
            name,
            if current {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT)
            },
        ),
        Span::raw(" ".repeat(padding)),
        Span::styled(delay_text, Style::default().fg(delay_color)),
    ];
    if selected {
        for span in &mut spans {
            span.style = span.style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
    }
    spans
}

// ── Rules ──────────────────────────────────────────────────────────────

fn draw_rules(frame: &mut Frame, area: Rect, app: &mut App) {
    let rules = app.filtered_rules();
    let filtered_len = rules.len();
    let total = app.rules.len();
    let tier = if area.width >= 110 {
        2
    } else if area.width >= 86 {
        1
    } else {
        0
    };
    let mut rows: Vec<Row<'static>> = rules
        .iter()
        .map(|rule| {
            let state = if rule.extra.disabled {
                "禁用"
            } else {
                "启用"
            };
            let type_text = if rule.extra.disabled {
                format!("{}·禁用", rule.rule_type)
            } else {
                rule.rule_type.clone()
            };
            let style = if rule.extra.disabled {
                Style::default().fg(MUTED)
            } else {
                Style::default().fg(TEXT)
            };
            let cells = match tier {
                2 => vec![
                    Cell::from(format!("{:>4}", rule.index + 1)),
                    Cell::from(type_text),
                    Cell::from(truncate(&rule.payload, 52)),
                    Cell::from(rule.proxy.clone()),
                    Cell::from(rule.extra.hit_count.to_string()),
                    Cell::from(state),
                ],
                1 => vec![
                    Cell::from(format!("{:>4}", rule.index + 1)),
                    Cell::from(type_text),
                    Cell::from(truncate(&rule.payload, 52)),
                    Cell::from(rule.proxy.clone()),
                    Cell::from(state),
                ],
                _ => vec![
                    Cell::from(type_text),
                    Cell::from(truncate(&rule.payload, 52)),
                    Cell::from(rule.proxy.clone()),
                ],
            };
            Row::new(cells).style(style)
        })
        .collect();

    drop(rules);
    let filter = if app.rule_filter.trim().is_empty() {
        String::new()
    } else {
        format!(" · 过滤: {}", app.rule_filter.trim())
    };
    if let Some(selected) = app.rule_state.selected() {
        if let Some(row) = rows.get_mut(selected) {
            *row = row.clone().style(selected_style());
        }
    }
    let view_height = area.height.saturating_sub(3).max(1) as usize;
    app.list_view_height = view_height;
    let offset = app
        .rule_state
        .offset()
        .min(rows.len().saturating_sub(view_height));
    *app.rule_state.offset_mut() = offset;
    let rows: Vec<Row<'static>> = rows.into_iter().skip(offset).take(view_height).collect();
    let (widths, headers): (Vec<Constraint>, &[&str]) = match tier {
        2 => (
            vec![
                Constraint::Percentage(6),
                Constraint::Percentage(16),
                Constraint::Percentage(38),
                Constraint::Percentage(20),
                Constraint::Percentage(8),
                Constraint::Percentage(12),
            ],
            &["#", "类型", "内容", "目标", "命中", "状态"],
        ),
        1 => (
            vec![
                Constraint::Percentage(7),
                Constraint::Percentage(18),
                Constraint::Percentage(45),
                Constraint::Percentage(18),
                Constraint::Percentage(12),
            ],
            &["#", "类型", "内容", "目标", "状态"],
        ),
        _ => (
            vec![
                Constraint::Percentage(22),
                Constraint::Percentage(50),
                Constraint::Percentage(28),
            ],
            &["类型", "内容", "目标"],
        ),
    };
    let table = base_table(rows, widths)
        .header(header_row(headers))
        .block(panel(format!(
            "规则覆写 · {filtered_len}/{total} 条{filter}"
        )));

    frame.render_widget(table, area);
    if total == 0 {
        draw_empty(frame, area, "还没有规则\n按 a 添加，或先在订阅中导入规则");
    } else if filtered_len == 0 {
        draw_empty(
            frame,
            area,
            "没有匹配的规则\n按 f 修改过滤条件，或 c 清除过滤",
        );
    }
}

// ── Resources ──────────────────────────────────────────────────────────

fn draw_resources(frame: &mut Frame, area: Rect, app: &mut App) {
    if app.resource_section == 0 {
        draw_geodata(frame, area, app);
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let tier = if area.width >= 100 {
        2
    } else if area.width >= 80 {
        1
    } else {
        0
    };

    let mut proxy_rows: Vec<Row<'static>> = app
        .proxy_providers
        .iter()
        .map(|provider| {
            let cells = match tier {
                2 => vec![
                    Cell::from(provider.name.clone()),
                    Cell::from(provider.vehicle.clone()),
                    Cell::from(provider.count.to_string()),
                    Cell::from(provider.updated.clone()),
                    Cell::from(truncate(&provider.detail, 42)),
                ],
                1 => vec![
                    Cell::from(provider.name.clone()),
                    Cell::from(provider.vehicle.clone()),
                    Cell::from(provider.count.to_string()),
                    Cell::from(truncate(&provider.detail, 42)),
                ],
                _ => vec![
                    Cell::from(provider.name.clone()),
                    Cell::from(provider.count.to_string()),
                    Cell::from(truncate(&provider.detail, 42)),
                ],
            };
            Row::new(cells)
        })
        .collect();
    if let Some(selected) = app.proxy_provider_state.selected() {
        if let Some(row) = proxy_rows.get_mut(selected) {
            *row = row.clone().style(selected_style());
        }
    }
    let proxy_height = chunks[0].height.saturating_sub(3).max(1) as usize;
    let proxy_offset = app
        .proxy_provider_state
        .offset()
        .min(proxy_rows.len().saturating_sub(proxy_height));
    *app.proxy_provider_state.offset_mut() = proxy_offset;
    let proxy_rows: Vec<Row<'static>> = proxy_rows
        .into_iter()
        .skip(proxy_offset)
        .take(proxy_height)
        .collect();
    let (proxy_widths, proxy_headers): (Vec<Constraint>, &[&str]) = match tier {
        2 => (
            vec![
                Constraint::Percentage(28),
                Constraint::Percentage(14),
                Constraint::Percentage(8),
                Constraint::Percentage(22),
                Constraint::Percentage(28),
            ],
            &["名称", "来源", "节点数", "更新时间", "测速 URL"],
        ),
        1 => (
            vec![
                Constraint::Percentage(32),
                Constraint::Percentage(16),
                Constraint::Percentage(10),
                Constraint::Percentage(42),
            ],
            &["名称", "来源", "节点数", "测速 URL"],
        ),
        _ => (
            vec![
                Constraint::Percentage(44),
                Constraint::Percentage(14),
                Constraint::Percentage(42),
            ],
            &["名称", "节点数", "测速 URL"],
        ),
    };
    let proxy_table = base_table(proxy_rows, proxy_widths).header(header_row(proxy_headers));
    let proxy_title = format!("代理提供者 · {} 个", app.proxy_providers.len());
    let proxy_block = if app.resource_section == 1 {
        panel_active(proxy_title)
    } else {
        panel(proxy_title)
    };
    if app.resource_section == 1 {
        app.list_view_height = proxy_height;
    }
    frame.render_widget(proxy_table.block(proxy_block), chunks[0]);

    let mut rule_rows: Vec<Row<'static>> = app
        .rule_providers
        .iter()
        .map(|provider| {
            let cells = match tier {
                2 => vec![
                    Cell::from(provider.name.clone()),
                    Cell::from(provider.vehicle.clone()),
                    Cell::from(provider.count.to_string()),
                    Cell::from(provider.updated.clone()),
                    Cell::from(provider.detail.clone()),
                ],
                1 => vec![
                    Cell::from(provider.name.clone()),
                    Cell::from(provider.vehicle.clone()),
                    Cell::from(provider.count.to_string()),
                    Cell::from(provider.detail.clone()),
                ],
                _ => vec![
                    Cell::from(provider.name.clone()),
                    Cell::from(provider.count.to_string()),
                    Cell::from(provider.detail.clone()),
                ],
            };
            Row::new(cells)
        })
        .collect();
    if let Some(selected) = app.rule_provider_state.selected() {
        if let Some(row) = rule_rows.get_mut(selected) {
            *row = row.clone().style(selected_style());
        }
    }
    let rule_height = chunks[1].height.saturating_sub(3).max(1) as usize;
    let rule_offset = app
        .rule_provider_state
        .offset()
        .min(rule_rows.len().saturating_sub(rule_height));
    *app.rule_provider_state.offset_mut() = rule_offset;
    let rule_rows: Vec<Row<'static>> = rule_rows
        .into_iter()
        .skip(rule_offset)
        .take(rule_height)
        .collect();
    let (rule_widths, rule_headers): (Vec<Constraint>, &[&str]) = match tier {
        2 => (
            vec![
                Constraint::Percentage(28),
                Constraint::Percentage(14),
                Constraint::Percentage(8),
                Constraint::Percentage(22),
                Constraint::Percentage(28),
            ],
            &["名称", "来源", "规则数", "更新时间", "行为 / 格式"],
        ),
        1 => (
            vec![
                Constraint::Percentage(32),
                Constraint::Percentage(16),
                Constraint::Percentage(10),
                Constraint::Percentage(42),
            ],
            &["名称", "来源", "规则数", "行为 / 格式"],
        ),
        _ => (
            vec![
                Constraint::Percentage(44),
                Constraint::Percentage(14),
                Constraint::Percentage(42),
            ],
            &["名称", "规则数", "行为 / 格式"],
        ),
    };
    let rule_table = base_table(rule_rows, rule_widths).header(header_row(rule_headers));
    let rule_title = format!("规则提供者 · {} 个", app.rule_providers.len());
    let rule_block = if app.resource_section == 2 {
        panel_active(rule_title)
    } else {
        panel(rule_title)
    };
    if app.resource_section == 2 {
        app.list_view_height = rule_height;
    }
    frame.render_widget(rule_table.block(rule_block), chunks[1]);
}

fn draw_geodata(frame: &mut Frame, area: Rect, app: &mut App) {
    let tier = if area.width >= 110 {
        2
    } else if area.width >= 85 {
        1
    } else {
        0
    };
    let rows: Vec<Row<'static>> = app
        .geodata
        .files
        .iter()
        .map(|file| {
            let (status, color) = if file.exists {
                ("已安装", GREEN)
            } else {
                ("缺失", RED)
            };
            let size = if file.exists {
                bytes_label(file.size as i64)
            } else {
                "—".to_string()
            };
            let path = truncate(&file.path.display().to_string(), 52);
            let cells = match tier {
                2 => vec![
                    Cell::from(file.label),
                    Cell::from(status).style(Style::default().fg(color)),
                    Cell::from(size),
                    Cell::from(format_ts(file.modified)),
                    Cell::from(path),
                    Cell::from(truncate(&file.url, 44)),
                ],
                1 => vec![
                    Cell::from(file.label),
                    Cell::from(status).style(Style::default().fg(color)),
                    Cell::from(size),
                    Cell::from(path),
                ],
                _ => vec![
                    Cell::from(file.label),
                    Cell::from(status).style(Style::default().fg(color)),
                    Cell::from(path),
                ],
            };
            Row::new(cells)
        })
        .collect();

    let (widths, headers): (Vec<Constraint>, &[&str]) = match tier {
        2 => (
            vec![
                Constraint::Percentage(22),
                Constraint::Percentage(8),
                Constraint::Percentage(10),
                Constraint::Percentage(12),
                Constraint::Percentage(24),
                Constraint::Percentage(24),
            ],
            &["数据库", "状态", "大小", "更新时间", "路径", "下载地址"],
        ),
        1 => (
            vec![
                Constraint::Percentage(26),
                Constraint::Percentage(10),
                Constraint::Percentage(12),
                Constraint::Percentage(52),
            ],
            &["数据库", "状态", "大小", "路径"],
        ),
        _ => (
            vec![
                Constraint::Percentage(34),
                Constraint::Percentage(12),
                Constraint::Percentage(54),
            ],
            &["数据库", "状态", "路径"],
        ),
    };
    let table = base_table(rows, widths)
        .header(header_row(headers))
        .block(panel(format!(
            "GeoData · 自动更新 {}{} · 更新后重启内核生效",
            if app.geodata.auto_update {
                "开启"
            } else {
                "关闭"
            },
            if app.geodata.auto_update {
                format!(" / {}h", app.geodata.interval_hours)
            } else {
                String::new()
            }
        )));
    frame.render_widget(table, area);
    if app.geodata_busy {
        draw_empty(
            frame,
            area,
            "正在下载 GeoIP / ASN / GeoSite…\n完成后重启内核即可使用新数据库",
        );
    }
}

// ── Connections ────────────────────────────────────────────────────────

fn draw_connections(frame: &mut Frame, area: Rect, app: &mut App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3)])
        .split(area);

    let filter = if app.conn_filter.is_empty() {
        "无过滤".to_string()
    } else {
        format!("过滤: {}", app.conn_filter)
    };
    let summary = Line::from(vec![
        Span::styled(" 上传 ", Style::default().fg(MUTED)),
        Span::styled(
            bytes_label(app.overview.upload_total),
            Style::default().fg(ACCENT),
        ),
        Span::styled(
            format!(" ↑{}", speed_label(app.overview.up_speed)),
            Style::default().fg(ACCENT_DIM),
        ),
        Span::styled("   下载 ", Style::default().fg(MUTED)),
        Span::styled(
            bytes_label(app.overview.download_total),
            Style::default().fg(GREEN),
        ),
        Span::styled(
            format!(" ↓{}", speed_label(app.overview.down_speed)),
            Style::default().fg(GREEN),
        ),
        Span::styled("   连接 ", Style::default().fg(MUTED)),
        Span::styled(
            app.connections.connections.len().to_string(),
            Style::default().fg(GOLD),
        ),
        Span::styled("   内存 ", Style::default().fg(MUTED)),
        Span::styled(
            bytes_label(app.overview.memory as i64),
            Style::default().fg(TEXT),
        ),
        Span::styled("   ", Style::default()),
        Span::styled(filter, Style::default().fg(MUTED)),
    ]);
    frame.render_widget(Paragraph::new(summary), chunks[0]);

    let filtered = app.filtered_connections();
    let filtered_len = filtered.len();
    let tier = if area.width >= 118 {
        2
    } else if area.width >= 94 {
        1
    } else {
        0
    };
    let mut rows: Vec<Row<'static>> = filtered
        .iter()
        .map(|connection| {
            let rule = if connection.rule_payload.is_empty() {
                connection.rule.clone()
            } else {
                format!("{},{}", connection.rule, connection.rule_payload)
            };
            let traffic = format!(
                "↑{} ↓{}",
                bytes_label(connection.upload),
                bytes_label(connection.download)
            );
            let cells = match tier {
                2 => vec![
                    Cell::from(connection.title()),
                    Cell::from(connection.metadata.network.clone()),
                    Cell::from(truncate(&connection.chain(), 34)),
                    Cell::from(truncate(&rule, 30)),
                    Cell::from(bytes_label(connection.upload)),
                    Cell::from(bytes_label(connection.download)),
                    Cell::from(short_time(&connection.start)),
                ],
                1 => vec![
                    Cell::from(connection.title()),
                    Cell::from(truncate(&connection.chain(), 34)),
                    Cell::from(truncate(&rule, 30)),
                    Cell::from(traffic),
                    Cell::from(short_time(&connection.start)),
                ],
                _ => vec![
                    Cell::from(connection.title()),
                    Cell::from(truncate(&connection.chain(), 34)),
                    Cell::from(traffic),
                ],
            };
            Row::new(cells)
        })
        .collect();

    drop(filtered);
    if let Some(selected) = app.conn_state.selected() {
        if let Some(row) = rows.get_mut(selected) {
            *row = row.clone().style(selected_style());
        }
    }
    let view_height = chunks[1].height.saturating_sub(3).max(1) as usize;
    app.list_view_height = view_height;
    let offset = app
        .conn_state
        .offset()
        .min(rows.len().saturating_sub(view_height));
    *app.conn_state.offset_mut() = offset;
    let rows: Vec<Row<'static>> = rows.into_iter().skip(offset).take(view_height).collect();
    let (widths, headers): (Vec<Constraint>, &[&str]) = match tier {
        2 => (
            vec![
                Constraint::Percentage(24),
                Constraint::Percentage(7),
                Constraint::Percentage(22),
                Constraint::Percentage(19),
                Constraint::Percentage(10),
                Constraint::Percentage(10),
                Constraint::Percentage(8),
            ],
            &["目标", "网络", "代理链", "规则", "上传", "下载", "开始"],
        ),
        1 => (
            vec![
                Constraint::Percentage(30),
                Constraint::Percentage(24),
                Constraint::Percentage(22),
                Constraint::Percentage(14),
                Constraint::Percentage(10),
            ],
            &["目标", "代理链", "规则", "流量", "开始"],
        ),
        _ => (
            vec![
                Constraint::Percentage(42),
                Constraint::Percentage(36),
                Constraint::Percentage(22),
            ],
            &["目标", "代理链", "流量"],
        ),
    };
    let table = base_table(rows, widths)
        .header(header_row(headers))
        .block(panel(format!(
            "连接 · {filtered_len} 条 · 排序 {}",
            app.conn_sort.label()
        )));

    frame.render_widget(table, chunks[1]);
    if filtered_len == 0 {
        draw_empty(
            frame,
            chunks[1],
            "当前没有连接\n通过混合端口发起请求后会实时显示",
        );
    }
}

// ── Settings ───────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsKind {
    Kernel,
    Dns,
    Sniffer,
}

fn draw_settings(frame: &mut Frame, area: Rect, app: &mut App, kind: SettingsKind) {
    let hint_height = if area.height >= 14 { 2 } else { 1 };
    let (body, hint_area) = if kind == SettingsKind::Kernel {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(8),
                Constraint::Min(4),
                Constraint::Length(hint_height),
            ])
            .split(area);
        draw_daemon_panel(frame, chunks[0], app);
        (chunks[1], chunks[2])
    } else {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4), Constraint::Length(hint_height)])
            .split(area);
        (chunks[0], chunks[1])
    };

    // Read the selected row before borrowing its form mutably for rendering.
    let (kind_id, selected, selected_hint) = match kind {
        SettingsKind::Kernel => (
            0,
            app.kernel_form.selected,
            app.kernel_form
                .fields
                .get(app.kernel_form.selected)
                .map(|field| field.hint.clone())
                .unwrap_or_default(),
        ),
        SettingsKind::Dns => (
            1,
            app.dns_form.selected,
            app.dns_form
                .fields
                .get(app.dns_form.selected)
                .map(|field| field.hint.clone())
                .unwrap_or_default(),
        ),
        SettingsKind::Sniffer => (
            2,
            app.sniffer_form.selected,
            app.sniffer_form
                .fields
                .get(app.sniffer_form.selected)
                .map(|field| field.hint.clone())
                .unwrap_or_default(),
        ),
    };
    let hint_key = (kind_id, selected);
    if app.hint_key != hint_key {
        app.hint_key = hint_key;
        app.hint_epoch = app.ui_tick;
    }
    let hint_elapsed = app.ui_tick.saturating_sub(app.hint_epoch);
    let dirty = app.current_settings_dirty();

    let inline = app.inline_edit_value();
    let (title, state) = match kind {
        SettingsKind::Kernel => ("内核设置", &mut app.kernel_form),
        SettingsKind::Dns => ("DNS 覆写", &mut app.dns_form),
        SettingsKind::Sniffer => ("嗅探设置", &mut app.sniffer_form),
    };

    let visible = body.height.saturating_sub(3).max(1) as usize;
    app.list_view_height = visible;
    let max_scroll = state.fields.len().saturating_sub(visible);
    if state.follow {
        if state.selected >= state.scroll + visible {
            state.scroll = state.selected + 1 - visible;
        } else if state.selected < state.scroll {
            state.scroll = state.selected;
        }
    }
    state.scroll = state.scroll.min(max_scroll);
    let start = state.scroll;
    let narrow = body.width.saturating_sub(2) < 95;
    let value_width = if narrow {
        body.width.saturating_sub(24) as usize
    } else {
        (body.width as usize * 38 / 100).saturating_sub(2)
    };
    let rows = state
        .fields
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(index, field)| {
            let value = match &inline {
                Some((edit_index, before, after)) if *edit_index == index => {
                    edit_window(before, after, value_width)
                }
                _ => display_value(field),
            };
            let mut cells = vec![Cell::from(field.label.clone()), Cell::from(value)];
            if !narrow {
                cells.push(Cell::from(field.hint.clone()));
            }
            Row::new(cells)
        })
        .collect();
    let (widths, headers): (Vec<Constraint>, &[&str]) = if narrow {
        (
            vec![Constraint::Length(18), Constraint::Min(20)],
            &["设置项", "当前值"],
        )
    } else {
        (
            vec![
                Constraint::Length(18),
                Constraint::Percentage(38),
                Constraint::Percentage(44),
            ],
            &["设置项", "当前值", "说明"],
        )
    };
    let table = base_table(rows, widths)
        .header(header_row(headers))
        .block(panel(title));

    let selected = state
        .selected
        .checked_sub(start)
        .filter(|index| *index < visible);
    let mut table_state = TableState::default();
    if let Some(index) = selected {
        table_state.select(Some(index));
    }
    frame.render_stateful_widget(table, body, &mut table_state);

    let hint_lines = Layout::default()
        .direction(Direction::Vertical)
        .constraints(vec![
            Constraint::Length(1);
            hint_area.height.max(1) as usize
        ])
        .split(hint_area);

    let prefix = if dirty { "● 未保存  " } else { "" };
    let label = "说明  ";
    let prefix_width = display_width(prefix) + display_width(label);
    let text_width = (hint_area.width as usize).saturating_sub(prefix_width);
    let hint_text = if selected_hint.is_empty() {
        "—".to_string()
    } else {
        selected_hint
    };
    let mut spans = Vec::new();
    if dirty {
        spans.push(Span::styled(prefix, Style::default().fg(YELLOW)));
    }
    spans.push(Span::styled(label, Style::default().fg(MUTED)));
    spans.push(Span::styled(
        marquee(&hint_text, text_width, hint_elapsed),
        Style::default().fg(TEXT),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), hint_lines[0]);

    if hint_lines.len() > 1 {
        let page_hint = match kind {
            SettingsKind::Kernel => "端口/监听地址修改后按 R 重启；后台模式请先按 x 切回内嵌。",
            SettingsKind::Dns => "DNS 修改会触发热重建；监听地址变更会尝试重新绑定。",
            SettingsKind::Sniffer => "嗅探对新建连接生效；已有连接不会重新嗅探。",
        };
        let line = format!("提示  {page_hint}");
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate(&line, hint_area.width as usize),
                Style::default().fg(MUTED),
            ))),
            hint_lines[1],
        );
    }
}

fn draw_daemon_panel(frame: &mut Frame, area: Rect, app: &App) {
    let (status, color) = if app.daemon_busy {
        ("处理中", YELLOW)
    } else if app.daemon_attached {
        ("后台运行中", GREEN)
    } else if app.core.is_running() {
        ("内嵌运行中", ACCENT)
    } else {
        ("未运行", MUTED)
    };

    let mut lines = vec![Line::from(vec![
        Span::styled("状态  ", Style::default().fg(MUTED)),
        Span::styled(
            status,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if app.autostart {
                "   · 登录自启动: 已启用"
            } else {
                "   · 登录自启动: 未启用"
            },
            Style::default().fg(if app.autostart { GREEN } else { MUTED }),
        ),
    ])];

    if let Some(state) = &app.daemon_state {
        lines.push(Line::from(vec![
            Span::styled("API   ", Style::default().fg(MUTED)),
            Span::styled(state.api_base.clone(), Style::default().fg(TEXT)),
            Span::styled(format!("   PID {}", state.pid), Style::default().fg(MUTED)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("配置  ", Style::default().fg(MUTED)),
            Span::styled(truncate(&state.config, 70), Style::default().fg(TEXT)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("启动  ", Style::default().fg(MUTED)),
            Span::styled(format_ts(Some(state.started_at)), Style::default().fg(TEXT)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("日志  ", Style::default().fg(MUTED)),
            Span::styled(
                truncate(&crate::app_dir().join("logs").display().to_string(), 70),
                Style::default().fg(MUTED),
            ),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            "当前内核随 TUI 退出而停止；按 b 可切换到后台内核，退出 TUI 后代理继续运行。",
            Style::default().fg(MUTED),
        )));
    }

    lines.push(Line::from(vec![
        Span::styled("操作  ", Style::default().fg(MUTED)),
        Span::styled(
            if app.daemon_attached {
                "x 停止后台并切回内嵌"
            } else {
                "b 启动后台内核并切换"
            },
            Style::default().fg(ACCENT),
        ),
        Span::styled("   ·   ", Style::default().fg(BORDER)),
        Span::styled(
            if app.autostart {
                "a 移除登录自启动"
            } else {
                "a 启用登录自启动"
            },
            Style::default().fg(ACCENT),
        ),
    ]));

    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(panel(if app.daemon_attached {
                "后台内核 · TUI 退出后仍在运行"
            } else {
                "后台内核 · 内嵌模式"
            }))
            .wrap(Wrap { trim: true }),
        area,
    );
}

fn display_value(field: &Field) -> String {
    match &field.kind {
        FieldKind::Bool => {
            if field.value == "true" {
                "[ 开 ]".to_string()
            } else {
                "[ 关 ]".to_string()
            }
        }
        FieldKind::Enum(_) => format!("‹ {} ›", field.value),
        _ => {
            if field.value.is_empty() {
                "—".to_string()
            } else {
                field.value.clone()
            }
        }
    }
}

// ── Logs ───────────────────────────────────────────────────────────────

fn draw_logs(frame: &mut Frame, area: Rect, app: &mut App) {
    let owned;
    let entries: &[LogEntry] = if let Some(snapshot) = app.log_snapshot.as_deref() {
        snapshot
    } else {
        owned = app.filtered_log_entries();
        owned.as_slice()
    };
    let len = entries.len();
    let height = area.height.saturating_sub(2) as usize;
    app.list_view_height = height.max(1);
    let max_scroll = len.saturating_sub(height.max(1));
    let scroll = app.log_scroll.min(max_scroll);
    app.log_scroll = scroll;
    let end = len.saturating_sub(scroll);
    let start = end.saturating_sub(height.max(1));
    let lines: Vec<Line<'static>> = entries[start..end]
        .iter()
        .map(|entry| log_line(entry, area.width < 90))
        .collect();
    let filter = if app.log_filter.trim().is_empty() {
        String::new()
    } else {
        format!(" · 过滤: {}", app.log_filter.trim())
    };
    let paused = if app.log_paused { " · 已暂停" } else { "" };
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(panel(format!(
                "{} · {len} 条 · 级别 {}{filter}{paused}",
                if app.daemon_attached {
                    "后台日志"
                } else {
                    "内核日志"
                },
                app.log_level.label()
            )))
            .wrap(Wrap { trim: false }),
        area,
    );
    if len == 0 {
        draw_empty(
            frame,
            area,
            "没有匹配的日志\n按 f 修改过滤条件，或 F 清除过滤",
        );
    }
}

// ── Footer / toast / modal ─────────────────────────────────────────────

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    frame.render_widget(
        Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(BORDER))
            .style(Style::default().bg(BG)),
        area,
    );
    let extra: &[(&str, &str)] = match app.tab {
        Tab::Subscriptions => &[
            ("a", "新增"),
            ("Enter", "刷新"),
            ("u", "全刷"),
            ("f", "过滤"),
            ("t", "TLS"),
            ("d", "删除"),
        ],
        Tab::Groups => &[
            ("Enter", "展开/选择"),
            ("←→", "折叠/展开"),
            ("t", "测速"),
            ("s", "排序"),
            ("f", "过滤"),
            ("a", "新增"),
        ],
        Tab::Rules => &[
            ("a", "新增"),
            ("e", "编辑"),
            ("f", "过滤"),
            ("o", "覆写"),
            ("O", "规则文件"),
            ("J/K", "排序"),
        ],
        Tab::Resources => {
            if app.resource_section == 0 {
                &[
                    ("←→", "切换"),
                    ("e", "设置"),
                    ("u", "更新"),
                    ("Enter", "更新"),
                ]
            } else {
                &[("←→", "切换"), ("g", "GeoData"), ("Enter", "刷新")]
            }
        }
        Tab::Connections => &[("f", "过滤"), ("s", "排序"), ("d", "关闭"), ("D", "全部")],
        Tab::Kernel => &[
            ("Enter", "编辑"),
            ("b", "后台内核"),
            ("x", "停止后台"),
            ("a", "自启动"),
        ],
        Tab::Sniffer => &[("Enter", "编辑")],
        Tab::Dns => &[("Enter", "编辑"), ("f", "清DNS"), ("F", "清FakeIP")],
        Tab::Logs => &[
            ("p", "暂停/跟随"),
            ("f", "过滤"),
            ("l", "级别"),
            ("c", "清过滤"),
            ("C", "清日志"),
        ],
        Tab::Overview => &[("m", "切换模式")],
    };

    // Priority: essentials first, then page actions, then global extras.
    let mut items: Vec<(&str, &str)> = vec![("q", "退出"), ("Tab", "切换"), ("?", "帮助")];
    items.extend(extra.iter().copied());
    if app.current_settings_dirty() {
        items.push(("Ctrl+S", "保存"));
    }
    items.push(("r", "刷新"));
    items.push((
        "R",
        if app.daemon_attached {
            "后台内核"
        } else {
            "重启内核"
        },
    ));

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for (key_name, label) in items {
        let width = key_width(key_name, label);
        let needed = if spans.is_empty() {
            width
        } else {
            width + sep_width()
        };
        if used.saturating_add(needed) > area.width as usize {
            continue;
        }
        if !spans.is_empty() {
            spans.push(sep());
            used += sep_width();
        }
        spans.push(key(key_name, label));
        used += width;
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn key_width(key_name: &str, label: &str) -> usize {
    1 + display_width(key_name) + 1 + display_width(label) + 1
}

fn sep_width() -> usize {
    display_width(" · ")
}

fn key(key_name: &str, label: &str) -> Span<'static> {
    Span::styled(
        format!(" {key_name} {label} "),
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
    )
}

fn sep() -> Span<'static> {
    Span::styled(" · ", Style::default().fg(BORDER))
}

fn draw_toast(frame: &mut Frame, area: Rect, toast: &Toast) {
    let width = area.width.saturating_sub(4).min(84).max(30);
    let height = 3;
    let x = area.x + area.width.saturating_sub(width + 2);
    let y = area.y + area.height.saturating_sub(height + 3);
    let rect = Rect::new(x, y, width, height);
    let (color, icon) = match toast.kind {
        ToastKind::Info => (ACCENT, "i"),
        ToastKind::Ok => (GREEN, "✓"),
        ToastKind::Err => (RED, "!"),
    };
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {icon} "),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                truncate(&toast.text, width as usize - 4),
                Style::default().fg(TEXT),
            ),
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(color))
                .style(Style::default().bg(PANEL_ALT)),
        )
        .wrap(Wrap { trim: true }),
        rect,
    );
}

fn draw_modal(frame: &mut Frame, area: Rect, modal: &mut Modal) {
    match modal {
        Modal::Form(form) => draw_form_modal(frame, area, form),
        Modal::Confirm(confirm) => draw_confirm_modal(frame, area, confirm),
        Modal::Info(info) => draw_info_modal(frame, area, info),
        Modal::YamlEditor(editor) => draw_yaml_editor(frame, area, editor),
        Modal::RuleFiles(manager) => draw_rule_files(frame, area, manager),
    }
}

fn centered(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1]);
    horizontal[1]
}

fn draw_form_modal(frame: &mut Frame, area: Rect, form: &mut FormModal) {
    let rect = centered(area, 76, 78);
    frame.render_widget(Clear, rect);

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(4),
            Constraint::Length(2),
            Constraint::Length(1),
        ])
        .split(rect);

    let title = Line::from(vec![
        Span::styled(" ▸ ", Style::default().fg(ACCENT)),
        Span::styled(
            form.title.clone(),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(title).block(
            Block::default()
                .borders(Borders::TOP | Borders::LEFT | Borders::RIGHT)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(ACCENT))
                .style(Style::default().bg(PANEL)),
        ),
        layout[0],
    );

    let visible_height = layout[1].height.saturating_sub(2) as usize;
    form.view_height = visible_height;
    let max_scroll = form.fields.len().saturating_sub(visible_height);
    if form.follow {
        if form.selected >= form.scroll + visible_height {
            form.scroll = form.selected + 1 - visible_height;
        } else if form.selected < form.scroll {
            form.scroll = form.selected;
        }
    }
    form.scroll = form.scroll.min(max_scroll);
    let start = form.scroll;
    let mut lines: Vec<Line> = Vec::new();
    for (index, field) in form.fields.iter().enumerate().skip(start) {
        if lines.len() >= visible_height {
            break;
        }
        let selected = index == form.selected;
        let editing = selected && form.editing;
        let marker = if selected { "▸ " } else { "  " };
        let label = pad_display(&field.label, 16);
        let value = if editing {
            let (before, after) = form.edit.split();
            format!("{before}▏{after}")
        } else {
            display_value(field)
        };
        let style = if selected {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default().fg(TEXT)
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {marker}"),
                Style::default().fg(if selected { ACCENT } else { MUTED }),
            ),
            Span::styled(
                label,
                Style::default().fg(if selected { ACCENT } else { MUTED }),
            ),
            Span::styled(value, style),
        ]));
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(
                Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT)
                    .border_style(Style::default().fg(ACCENT))
                    .style(Style::default().bg(PANEL)),
            )
            .wrap(Wrap { trim: false }),
        layout[1],
    );

    let error = form
        .error
        .as_ref()
        .map(|message| {
            Line::from(Span::styled(
                format!("  ✗ {message}"),
                Style::default().fg(RED),
            ))
        })
        .unwrap_or_else(|| {
            Line::from(Span::styled(
                format!("  {}", form.hint),
                Style::default().fg(MUTED),
            ))
        });
    frame.render_widget(
        Paragraph::new(error)
            .style(Style::default().bg(PANEL_ALT))
            .block(
                Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT)
                    .border_style(Style::default().fg(ACCENT)),
            ),
        layout[2],
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ↑↓", Style::default().fg(ACCENT)),
            Span::styled(" 选择  ", Style::default().fg(MUTED)),
            Span::styled(" Enter", Style::default().fg(ACCENT)),
            Span::styled(" 编辑/切换  ", Style::default().fg(MUTED)),
            Span::styled(" Ctrl+S", Style::default().fg(ACCENT)),
            Span::styled(" 提交  ", Style::default().fg(MUTED)),
            Span::styled(" Esc", Style::default().fg(ACCENT)),
            Span::styled(" 关闭", Style::default().fg(MUTED)),
        ]))
        .block(
            Block::default()
                .borders(Borders::BOTTOM | Borders::LEFT | Borders::RIGHT)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(ACCENT))
                .style(Style::default().bg(PANEL)),
        ),
        layout[3],
    );
}

fn draw_confirm_modal(frame: &mut Frame, area: Rect, confirm: &ConfirmModal) {
    let rect = centered(area, 62, 26);
    frame.render_widget(Clear, rect);
    let lines = vec![
        Line::from(Span::styled(
            confirm.message.clone(),
            Style::default().fg(TEXT),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                " Enter / y ",
                Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
            ),
            Span::styled("确认    ", Style::default().fg(MUTED)),
            Span::styled(
                " Esc / n ",
                Style::default().fg(RED).add_modifier(Modifier::BOLD),
            ),
            Span::styled("取消", Style::default().fg(MUTED)),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(panel(confirm.title.clone()))
            .wrap(Wrap { trim: true }),
        rect,
    );
}

fn draw_info_modal(frame: &mut Frame, area: Rect, info: &mut InfoModal) {
    let rect = centered(area, 78, 78);
    let width = rect.width.saturating_sub(2).max(1);
    let paragraph = Paragraph::new(info.body.clone())
        .block(panel(info.title.clone()))
        .wrap(Wrap { trim: false });
    // `line_count` includes the block's top/bottom borders, so subtracting the
    // full rect height yields the same max scroll as subtracting the content
    // height from the content line count. Clamp here so Up/Down/wheel cannot
    // scroll the help text past its end and leave the modal blank.
    let lines = paragraph.line_count(width);
    let max_scroll = lines.saturating_sub(rect.height as usize);
    info.scroll = info
        .scroll
        .min(u16::try_from(max_scroll).unwrap_or(u16::MAX));

    frame.render_widget(Clear, rect);
    frame.render_widget(paragraph.scroll((info.scroll, 0)), rect);
}

fn draw_rule_files(frame: &mut Frame, area: Rect, manager: &mut RuleFilesModal) {
    let rect = centered(area, 90, 82);
    frame.render_widget(Clear, rect);
    let enabled = manager.files.iter().filter(|file| file.enabled).count();
    let block = panel(format!(
        "规则文件 · {} 个 · 已启用 {}",
        manager.files.len(),
        enabled
    ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height < 3 || inner.width < 16 {
        return;
    }

    let footer_area = Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1);
    let table_area = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1),
    );
    let visible = table_area.height.saturating_sub(1).max(1) as usize;
    manager.view_height = visible;
    let max_scroll = manager.files.len().saturating_sub(visible);
    if manager.follow {
        if manager.selected >= manager.scroll + visible {
            manager.scroll = manager.selected + 1 - visible;
        } else if manager.selected < manager.scroll {
            manager.scroll = manager.selected;
        }
    }
    manager.scroll = manager.scroll.min(max_scroll);

    let tier = if table_area.width >= 90 {
        2
    } else if table_area.width >= 65 {
        1
    } else {
        0
    };
    let rows: Vec<Row<'static>> = manager
        .files
        .iter()
        .enumerate()
        .skip(manager.scroll)
        .take(visible)
        .map(|(index, file)| {
            let toggle = if file.enabled {
                Span::styled("● 开", Style::default().fg(GREEN))
            } else {
                Span::styled("○ 关", Style::default().fg(MUTED))
            };
            let kind = rule_file_kind(&file.content);
            let cells = match tier {
                2 => vec![
                    Cell::from(Line::from(toggle)),
                    Cell::from(file.name.clone()),
                    Cell::from(kind),
                    Cell::from(file.rule_count().to_string()),
                    Cell::from(format_ts(file.updated)),
                ],
                1 => vec![
                    Cell::from(Line::from(toggle)),
                    Cell::from(file.name.clone()),
                    Cell::from(file.rule_count().to_string()),
                    Cell::from(format_ts(file.updated)),
                ],
                _ => vec![
                    Cell::from(Line::from(toggle)),
                    Cell::from(file.name.clone()),
                    Cell::from(file.rule_count().to_string()),
                ],
            };
            let row = Row::new(cells);
            if index == manager.selected {
                row.style(selected_style())
            } else {
                row
            }
        })
        .collect();

    let (widths, headers): (Vec<Constraint>, &[&str]) = match tier {
        2 => (
            vec![
                Constraint::Length(6),
                Constraint::Percentage(38),
                Constraint::Length(6),
                Constraint::Length(8),
                Constraint::Length(14),
            ],
            &["开关", "名称", "格式", "规则数", "更新时间"],
        ),
        1 => (
            vec![
                Constraint::Length(6),
                Constraint::Percentage(52),
                Constraint::Length(8),
                Constraint::Length(14),
            ],
            &["开关", "名称", "规则数", "更新时间"],
        ),
        _ => (
            vec![
                Constraint::Length(6),
                Constraint::Min(10),
                Constraint::Length(8),
            ],
            &["开关", "名称", "规则数"],
        ),
    };

    let scroll_area = Rect::new(
        table_area.x + table_area.width.saturating_sub(1),
        table_area.y,
        1,
        table_area.height,
    );
    let list_area = Rect::new(
        table_area.x,
        table_area.y,
        table_area.width.saturating_sub(1),
        table_area.height,
    );
    let table = base_table(rows, widths).header(header_row(headers));
    frame.render_widget(table, list_area);
    let mut scroll_state = ScrollbarState::new(manager.files.len())
        .position(manager.scroll)
        .viewport_content_length(visible);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .style(Style::default().fg(BORDER))
            .thumb_style(Style::default().fg(ACCENT)),
        scroll_area,
        &mut scroll_state,
    );

    let footer = if let Some(error) = &manager.error {
        Line::from(Span::styled(
            format!(
                " {}",
                truncate(error, footer_area.width.saturating_sub(2) as usize)
            ),
            Style::default().fg(RED),
        ))
    } else if manager.files.is_empty() {
        Line::from(Span::styled(
            " 还没有规则文件 · 按 a 新建",
            Style::default().fg(MUTED),
        ))
    } else {
        Line::from(Span::styled(
            truncate(
                " ↑↓ 选择 · 空格 开关 · a 新增 · e 编辑内容 · r 重命名 · d 删除 · J/K 排序 · Esc 关闭",
                footer_area.width as usize,
            ),
            Style::default().fg(MUTED),
        ))
    };
    frame.render_widget(Paragraph::new(footer), footer_area);
}

fn rule_file_kind(content: &str) -> &'static str {
    content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            if line.starts_with("- ") || line.contains(':') {
                "YAML"
            } else {
                "TEXT"
            }
        })
        .unwrap_or("TEXT")
}

fn draw_yaml_editor(frame: &mut Frame, area: Rect, editor: &mut YamlEditorModal) {
    let rect = centered(area, 92, 88);
    frame.render_widget(Clear, rect);
    let title = if editor.dirty {
        format!("{} ●", editor.title)
    } else {
        editor.title.clone()
    };
    let block = panel(title);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height < 2 || inner.width < 12 {
        return;
    }

    let editor_height = inner.height.saturating_sub(1);
    let editor_area = Rect::new(inner.x, inner.y, inner.width, editor_height);
    let footer_area = Rect::new(inner.x, inner.y + editor_height, inner.width, 1);

    let line_count = editor.lines.len();
    let number_width = line_count.max(1).to_string().len().max(2);
    let prefix_width = number_width as u16 + 3;
    let content_width = editor_area.width.saturating_sub(prefix_width + 1) as usize;
    if content_width == 0 {
        return;
    }

    let view_height = editor_area.height as usize;
    editor.view_height = view_height;
    if editor.follow {
        if editor.row < editor.scroll {
            editor.scroll = editor.row;
        } else if editor.row >= editor.scroll + view_height {
            editor.scroll = editor.row + 1 - view_height;
        }
    }
    editor.scroll = editor.scroll.min(line_count.saturating_sub(view_height));

    let cursor_byte = char_to_byte(&editor.lines[editor.row], editor.col);
    let cursor_col = display_width(&editor.lines[editor.row][..cursor_byte]);
    if editor.follow {
        if cursor_col < editor.hscroll {
            editor.hscroll = cursor_col;
        } else if cursor_col >= editor.hscroll + content_width {
            editor.hscroll = cursor_col + 1 - content_width;
        }
    }

    let mut lines = Vec::with_capacity(view_height);
    let end = (editor.scroll + view_height).min(line_count);
    for index in editor.scroll..end {
        let number = format!("{:>width$}", index + 1, width = number_width);
        let mut spans = vec![
            Span::styled(number, Style::default().fg(MUTED)),
            Span::styled(" │ ", Style::default().fg(BORDER)),
        ];
        spans.extend(clip_spans(
            &highlight_yaml_line(&editor.lines[index]),
            editor.hscroll,
            content_width,
        ));
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), editor_area);

    let scroll_area = Rect::new(
        editor_area.x + editor_area.width.saturating_sub(1),
        editor_area.y,
        1,
        editor_area.height,
    );
    let mut scroll_state = ScrollbarState::new(line_count)
        .position(editor.scroll)
        .viewport_content_length(view_height);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .style(Style::default().fg(BORDER))
            .thumb_style(Style::default().fg(ACCENT)),
        scroll_area,
        &mut scroll_state,
    );

    let footer = if let Some(error) = &editor.error {
        Line::from(Span::styled(
            format!(
                " {}",
                truncate(error, footer_area.width.saturating_sub(2) as usize)
            ),
            Style::default().fg(RED),
        ))
    } else {
        Line::from(vec![
            Span::styled(
                format!(" 行 {}, 列 {} ", editor.row + 1, editor.col + 1),
                Style::default().fg(MUTED),
            ),
            Span::styled(
                "· Ctrl+S 应用 · Esc 取消 · Tab 缩进",
                Style::default().fg(MUTED),
            ),
        ])
    };
    frame.render_widget(Paragraph::new(footer), footer_area);

    let cursor_x = editor_area.x + prefix_width + (cursor_col - editor.hscroll) as u16;
    let cursor_y = editor_area.y + (editor.row - editor.scroll) as u16;
    if cursor_x < editor_area.x + editor_area.width && cursor_y < editor_area.y + editor_area.height
    {
        frame.set_cursor_position((cursor_x, cursor_y));
    }
}

fn char_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

fn highlight_yaml_line(line: &str) -> Vec<Span<'static>> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return vec![Span::styled(line.to_string(), Style::default().fg(GREEN))];
    }
    if let Some((code, comment)) = line.split_once('#') {
        let mut spans = highlight_yaml_code(code);
        spans.push(Span::styled(
            format!("#{comment}"),
            Style::default().fg(GREEN),
        ));
        return spans;
    }
    highlight_yaml_code(line)
}

fn highlight_yaml_code(line: &str) -> Vec<Span<'static>> {
    let indent_len = line.len() - line.trim_start().len();
    let indent = &line[..indent_len];
    let body = &line[indent_len..];
    let mut spans = Vec::new();
    if !indent.is_empty() {
        spans.push(Span::styled(indent.to_string(), Style::default().fg(MUTED)));
    }
    if body.is_empty() {
        return spans;
    }
    if let Some(rest) = body.strip_prefix("- ") {
        spans.push(Span::styled("- ".to_string(), Style::default().fg(BORDER)));
        let rest = rest.trim_start();
        if rest.starts_with('{') || rest.starts_with('[') || rest.starts_with('"') {
            spans.push(Span::styled(rest.to_string(), Style::default().fg(TEXT)));
        } else {
            spans.extend(rule_spans(rest));
        }
        return spans;
    }
    if let Some((key, value)) = body.split_once(':') {
        spans.push(Span::styled(
            format!("{key}:"),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
        if !value.is_empty() {
            spans.push(Span::styled(value.to_string(), Style::default().fg(TEXT)));
        }
        return spans;
    }
    spans.push(Span::styled(body.to_string(), Style::default().fg(TEXT)));
    spans
}

fn rule_spans(rule: &str) -> Vec<Span<'static>> {
    let parts: Vec<&str> = rule.split(',').collect();
    let mut spans = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(",".to_string(), Style::default().fg(BORDER)));
        }
        let target = part.trim();
        let style = match index {
            0 => Style::default().fg(ACCENT),
            2 => Style::default().fg(
                if target.eq_ignore_ascii_case("DIRECT") || target.eq_ignore_ascii_case("REJECT") {
                    GREEN
                } else {
                    GOLD
                },
            ),
            3 => Style::default().fg(MUTED),
            _ => Style::default().fg(TEXT),
        };
        spans.push(Span::styled((*part).to_string(), style));
    }
    spans
}

fn clip_spans(spans: &[Span<'static>], start: usize, width: usize) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let end = start.saturating_add(width);
    let mut out = Vec::new();
    let mut col = 0usize;
    for span in spans {
        let mut piece = String::new();
        for ch in span.content.chars() {
            let char_width = ch.width().unwrap_or(0);
            if char_width == 0 {
                if col >= start && col < end {
                    piece.push(ch);
                }
                continue;
            }
            let next = col + char_width;
            if next <= start {
                col = next;
                continue;
            }
            if col < start {
                let visible = next.saturating_sub(start).min(width);
                piece.push_str(&" ".repeat(visible));
                col = next;
                continue;
            }
            if col >= end {
                break;
            }
            if next > end {
                piece.push_str(&" ".repeat(end.saturating_sub(col)));
                col = end;
                break;
            }
            piece.push(ch);
            col = next;
        }
        if !piece.is_empty() {
            out.push(Span::styled(piece, span.style));
        }
        if col >= end {
            break;
        }
    }
    out
}

fn draw_empty(frame: &mut Frame, area: Rect, message: &str) {
    let rect = Rect::new(
        area.x + area.width / 8,
        area.y + area.height / 3,
        area.width.saturating_sub(area.width / 4),
        area.height / 3,
    );
    frame.render_widget(
        Paragraph::new(message)
            .alignment(Alignment::Center)
            .style(Style::default().fg(MUTED))
            .wrap(Wrap { trim: true }),
        rect,
    );
}

// ── Helpers ────────────────────────────────────────────────────────────

fn kv(label: &str, value: &str, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("{} ", pad_display(label, 10)),
            Style::default().fg(MUTED),
        ),
        Span::styled(value.to_string(), Style::default().fg(color)),
    ])
}

fn speed_label(bytes_per_second: f64) -> String {
    format!(
        "{}/s",
        bytes_label(bytes_per_second.max(0.0).round() as i64)
    )
}

fn selected_style() -> Style {
    Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

fn group_mechanism_label<'a>(group_type: &'a str) -> &'a str {
    match group_type.to_ascii_lowercase().as_str() {
        "select" => "手动选择",
        "url-test" => "自动测速",
        "fallback" => "故障转移",
        "load-balance" => "负载均衡",
        "relay" => "链式转发",
        _ => group_type,
    }
}

fn delay_for(app: &App, node: &str) -> (String, Color) {
    match app.delays.get(node) {
        Some(crate::app::DelayState::Testing) => ("测速中…".to_string(), YELLOW),
        Some(crate::app::DelayState::Ok(ms)) => {
            let ms = *ms;
            let color = if ms < 300 {
                GREEN
            } else if ms < 800 {
                YELLOW
            } else {
                RED
            };
            (format!("{ms} ms"), color)
        }
        Some(crate::app::DelayState::Failed) => ("失败".to_string(), RED),
        None => ("—".to_string(), BORDER),
    }
}

fn format_uptime(elapsed: std::time::Duration) -> String {
    let seconds = elapsed.as_secs();
    let hours = seconds / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

fn port_label(port: u16) -> String {
    if port == 0 {
        "—".to_string()
    } else {
        format!(":{port}")
    }
}

fn recent_log_lines(app: &App, count: usize) -> Vec<Line<'static>> {
    let Ok(store) = app.log_store.lock() else {
        return Vec::new();
    };
    store
        .iter()
        .rev()
        .take(count.max(1))
        .rev()
        .map(|entry| log_line(entry, false))
        .collect()
}

fn log_line(entry: &LogEntry, compact: bool) -> Line<'static> {
    let color = match entry.level {
        "ERROR" => RED,
        "WARN" => YELLOW,
        "INFO" => ACCENT,
        _ => MUTED,
    };
    let mut spans = vec![
        Span::styled(
            format!("{} ", pad_display(&entry.time, 8)),
            Style::default().fg(MUTED),
        ),
        Span::styled(
            format!("{:<5} ", entry.level),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
    ];
    if !compact {
        spans.push(Span::styled(
            format!("{} ", pad_display(&entry.target, 24)),
            Style::default().fg(BORDER),
        ));
    }
    spans.push(Span::styled(
        entry.message.clone(),
        Style::default().fg(TEXT),
    ));
    Line::from(spans)
}

fn format_ts(seconds: Option<i64>) -> String {
    let Some(seconds) = seconds.filter(|value| *value > 0) else {
        return "—".to_string();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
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

fn short_time(start: &str) -> String {
    if start.len() >= 19 {
        start[11..19].to_string()
    } else {
        truncate(start, 8)
    }
}

/// Terminal display width, not Unicode scalar count. CJK ideographs take two
/// cells; using `{:width$}` directly is what misaligns Chinese labels.
fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn truncate(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(text) <= max_width {
        return text.to_string();
    }

    // Leave one cell for the ellipsis.
    let limit = max_width.saturating_sub(1);
    let mut out = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let char_width = ch.width().unwrap_or(0);
        if width + char_width > limit {
            break;
        }
        out.push(ch);
        width += char_width;
    }
    out.push('…');
    out
}

/// Take a display-width window from `text`, starting at `start` cells.
///
/// Wide characters that straddle either edge are replaced by spaces so the
/// result always occupies exactly `width` terminal cells. This keeps the
/// marquee from tearing CJK characters in half.
fn slice_display(text: &str, start: usize, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let end = start.saturating_add(width);
    let mut out = String::new();
    let mut col = 0usize;
    for ch in text.chars() {
        let char_width = ch.width().unwrap_or(0);
        if char_width == 0 {
            if col >= start {
                out.push(ch);
            }
            continue;
        }
        let next = col + char_width;
        if next <= start {
            col = next;
            continue;
        }
        if col < start {
            let visible = next.saturating_sub(start).min(width);
            out.push_str(&" ".repeat(visible));
            col = next;
            continue;
        }
        if col >= end {
            break;
        }
        if next > end {
            out.push_str(&" ".repeat(end.saturating_sub(col)));
            break;
        }
        out.push(ch);
        col = next;
    }
    let used = display_width(&out);
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
}

/// Scroll a description horizontally when it is wider than the available
/// space. A short pause at the start lets the reader see the beginning before
/// the text starts moving.
fn marquee(text: &str, width: usize, elapsed_ticks: u64) -> String {
    if width == 0 {
        return String::new();
    }
    if display_width(text) <= width {
        return text.to_string();
    }
    let cycle = format!("{text}   ·   ");
    let cycle_width = display_width(&cycle).max(1);
    let pause = 10u64;
    let offset = if elapsed_ticks < pause {
        0
    } else {
        ((elapsed_ticks - pause) as usize) % cycle_width
    };
    slice_display(&format!("{cycle}{cycle}"), offset, width)
}

fn pad_display(text: &str, width: usize) -> String {
    let mut out = truncate(text, width);
    let actual = display_width(&out);
    if actual < width {
        out.push_str(&" ".repeat(width - actual));
    }
    out
}

fn edit_window(before: &str, after: &str, width: usize) -> String {
    let width = width.max(4);
    let mut left = before.to_string();
    if display_width(&left) > width.saturating_sub(1) {
        let keep = width.saturating_sub(2);
        let mut tail: Vec<char> = Vec::new();
        let mut used = 0;
        for ch in left.chars().rev() {
            let w = ch.width().unwrap_or(0);
            if used + w > keep {
                break;
            }
            used += w;
            tail.push(ch);
        }
        tail.reverse();
        left = format!("…{}", tail.into_iter().collect::<String>());
    }
    let used = display_width(&left) + 1;
    let right = truncate(after, width.saturating_sub(used));
    format!("{left}▏{right}")
}

/// Hit-test the tab bar. The bar uses zero padding (see `draw_header`), so
/// each entry is `key + space + title` wide, separated by one cell.
pub fn tab_at(area: Rect, column: u16, row: u16) -> Option<Tab> {
    let header = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(area)[0];
    let tabs_area = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(header)[1];
    if row != tabs_area.y
        || tabs_area.width == 0
        || column >= tabs_area.x.saturating_add(tabs_area.width)
    {
        return None;
    }

    let compact = tabs_area.width < 80;
    let mut x = tabs_area.x;
    for (index, tab) in Tab::ALL.iter().enumerate() {
        let width = if compact {
            display_width(tab.title()) as u16
        } else {
            let key = if index == 9 {
                "0".to_string()
            } else {
                (index + 1).to_string()
            };
            (key.len() + 1 + display_width(tab.title())) as u16
        };
        let end = x.saturating_add(width);
        if column >= x && column < end {
            return Some(*tab);
        }
        x = end.saturating_add(1);
    }
    None
}

/// Select the table row under the pointer. Only one click is needed to
/// focus a row; Enter/`d`/`e` then act on the focused item.
pub fn click_body(app: &mut App, column: u16, row: u16) {
    let body = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(app.screen)[1];
    if row < body.y || row >= body.y.saturating_add(body.height) {
        return;
    }

    match app.tab {
        Tab::Subscriptions => {
            let len = app.filtered_subscriptions().len();
            select_table_row(&mut app.sub_state, len, body, row);
        }
        Tab::Rules => {
            let len = app.filtered_rules().len();
            select_table_row(&mut app.rule_state, len, body, row);
        }
        Tab::Groups => {
            if body.height < 3
                || row < body.y.saturating_add(1)
                || row >= body.y.saturating_add(body.height.saturating_sub(1))
            {
                return;
            }
            let visible = row.saturating_sub(body.y.saturating_add(1)) as usize;
            let visual_index = app.group_scroll.saturating_add(visible);
            let visual = app.group_visual_rows();
            let Some(items) = visual.get(visual_index) else {
                return;
            };
            let logical = app.group_rows();
            let item_index = match items.as_slice() {
                [only] if matches!(logical.get(*only), Some(GroupRow::Group { .. })) => *only,
                _ => {
                    let cell_width = (app.group_view_width / app.group_columns.max(1)).max(1);
                    let relative = column.saturating_sub(app.group_view_x as u16) as usize;
                    let cell = relative / cell_width;
                    let Some(index) = items.get(cell) else {
                        return;
                    };
                    *index
                }
            };
            app.group_state.select(Some(item_index));
            match app.selected_group_row() {
                Some(GroupRow::Group { name }) => app.toggle_group_expansion(name),
                Some(GroupRow::Member { group, member }) => {
                    app.select_group_member(group, member);
                }
                None => {}
            }
        }
        Tab::Resources => {
            if app.resource_section == 0 {
                return;
            }
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(body);
            if row < chunks[1].y {
                app.resource_section = 1;
                select_table_row(
                    &mut app.proxy_provider_state,
                    app.proxy_providers.len(),
                    chunks[0],
                    row,
                );
            } else {
                app.resource_section = 2;
                select_table_row(
                    &mut app.rule_provider_state,
                    app.rule_providers.len(),
                    chunks[1],
                    row,
                );
            }
        }
        Tab::Connections => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(3)])
                .split(body);
            let len = app.filtered_connections().len();
            select_table_row(&mut app.conn_state, len, chunks[1], row);
        }
        Tab::Kernel | Tab::Dns | Tab::Sniffer => {
            let tab = app.tab;
            select_settings_row(app, body, row, tab);
        }
        _ => {
            let _ = column;
        }
    }
}

fn select_settings_row(app: &mut App, body: Rect, row: u16, tab: Tab) {
    let hint_height = if body.height >= 14 { 2 } else { 1 };
    let area = match tab {
        Tab::Kernel => Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(8),
                Constraint::Min(4),
                Constraint::Length(hint_height),
            ])
            .split(body)[1],
        Tab::Dns | Tab::Sniffer => Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4), Constraint::Length(hint_height)])
            .split(body)[0],
        _ => return,
    };
    if area.height < 3
        || row < area.y.saturating_add(2)
        || row >= area.y.saturating_add(area.height.saturating_sub(1))
    {
        return;
    }
    let form = match tab {
        Tab::Kernel => &mut app.kernel_form,
        Tab::Dns => &mut app.dns_form,
        Tab::Sniffer => &mut app.sniffer_form,
        _ => return,
    };
    let index = form.scroll + row.saturating_sub(area.y.saturating_add(2)) as usize;
    if index < form.fields.len() {
        form.selected = index;
        form.follow = true;
    }
}

fn select_table_row(state: &mut TableState, len: usize, area: Rect, row: u16) {
    if len == 0
        || area.height < 3
        || row < area.y.saturating_add(2)
        || row >= area.y.saturating_add(area.height.saturating_sub(1))
    {
        return;
    }
    let visible_index = row.saturating_sub(area.y.saturating_add(2)) as usize;
    let index = state.offset().saturating_add(visible_index);
    if index < len {
        state.select(Some(index));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::app::modal::FormAction;
    use crate::form::FieldKind;

    use super::*;

    #[test]
    fn cjk_padding_uses_display_width() {
        assert_eq!(display_width("混合端口"), 8);
        assert_eq!(display_width(&pad_display("混合端口", 10)), 10);
        assert_eq!(display_width(&pad_display("SOCKS 端口", 10)), 10);
        assert!(display_width(&truncate("混合端口", 5)) <= 5);
        assert_eq!(truncate("abcdef", 4), "abc…");
    }

    #[test]
    fn tabs_and_rows_are_clickable() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        let area = Rect::new(0, 0, 120, 40);
        app.screen = area;
        assert_eq!(tab_at(area, 0, 1), Some(Tab::Overview));
        assert_eq!(tab_at(area, 7, 1), Some(Tab::Subscriptions));
        assert_eq!(tab_at(area, 0, 0), None);

        app.tab = Tab::Subscriptions;
        app.sub_state.select(None);
        // Body starts at y=3; subscriptions table has a 1-line border and a
        // 1-line header, so the first data row is y=5.
        click_body(&mut app, 5, 5);
        assert_eq!(app.sub_state.selected(), Some(0));
    }

    #[test]
    fn filters_and_sorting_work() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));

        app.sub_filter = "demo".into();
        assert_eq!(app.filtered_subscriptions().len(), 1);
        app.sub_filter = "missing".into();
        assert_eq!(app.filtered_subscriptions().len(), 0);

        app.group_filter = "hk".into();
        assert_eq!(app.filtered_groups().len(), 1);
        app.group_filter = "missing".into();
        assert_eq!(app.filtered_groups().len(), 0);

        app.rule_filter = "example".into();
        assert_eq!(app.filtered_rules().len(), 1);
        app.rule_filter = "missing".into();
        assert_eq!(app.filtered_rules().len(), 0);

        app.group_filter.clear();
        app.sort_members_by_delay = true;
        app.expanded_groups.insert("Proxy".into());
        let rows = app.group_rows();
        let members: Vec<&str> = rows
            .iter()
            .filter_map(|row| match row {
                GroupRow::Member { member, .. } => Some(member.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(members.first().copied(), Some("HK-01"));

        let mut faster = app.connections.connections[0].clone();
        faster.id = "faster".into();
        faster.download = 1_000_000;
        app.connections.connections.push(faster);
        app.conn_sort = crate::app::ConnSort::Download;
        assert_eq!(app.filtered_connections()[0].download, 1_000_000);
    }

    #[test]
    fn group_tree_renders_members_inline() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Groups;
        app.expanded_groups.insert("Proxy".into());
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Proxy"));
        assert!(text.contains("HK-01"));
        assert_eq!(app.group_columns, 4);
        assert_eq!(app.group_visual_rows().len(), 2);
        assert_eq!(app.group_visual_rows()[1].len(), 2);
    }

    #[test]
    fn settings_rows_are_clickable() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.screen = Rect::new(0, 0, 120, 40);
        app.tab = Tab::Kernel;
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        // Kernel page: body y=3, daemon panel is 8 rows, then the settings
        // panel border/header, so the first field row is y=13.
        app.kernel_form.selected = 0;
        click_body(&mut app, 5, 13);
        assert_eq!(app.kernel_form.selected, 0);
        click_body(&mut app, 5, 14);
        assert_eq!(app.kernel_form.selected, 1);

        app.tab = Tab::Dns;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        app.dns_form.selected = 0;
        click_body(&mut app, 5, 5);
        assert_eq!(app.dns_form.selected, 0);
        click_body(&mut app, 5, 6);
        assert_eq!(app.dns_form.selected, 1);
    }

    #[test]
    fn group_click_expands_and_wheel_scroll_keeps_selection() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Groups;
        app.screen = Rect::new(0, 0, 120, 40);
        app.expanded_groups.clear();
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        // Body starts at y=3; the group panel has a one-line border, so the
        // first visible row is y=4.
        click_body(&mut app, 5, 4);
        assert!(app.expanded_groups.contains("Proxy"));
        assert_eq!(app.group_state.selected(), Some(0));

        click_body(&mut app, 8, 5);
        assert_eq!(app.group_state.selected(), Some(1));

        let selected = app.group_state.selected();
        app.group_view_height = 1;
        app.group_scroll = 0;
        app.scroll_groups(1);
        assert_eq!(app.group_scroll, 1);
        assert_eq!(app.group_state.selected(), selected);
    }

    #[test]
    fn marquee_scrolls_without_splitting_wide_chars() {
        assert_eq!(slice_display("中文abc", 0, 4), "中文");
        assert_eq!(slice_display("中文abc", 1, 4), " 文a");
        assert_eq!(slice_display("中文abc", 2, 4), "文ab");
        assert_eq!(slice_display("abc", 0, 5), "abc  ");

        assert_eq!(marquee("短说明", 10, 0), "短说明");
        let first = marquee("这是一段很长的设置说明", 8, 10);
        let later = marquee("这是一段很长的设置说明", 8, 20);
        assert_ne!(first, later);
        assert_eq!(display_width(&first), 8);
        assert_eq!(display_width(&later), 8);
    }

    #[test]
    fn narrow_settings_show_selected_hint_below_table() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Kernel;
        app.kernel_form.selected = 0;
        app.toast = None;
        let backend = ratatui::backend::TestBackend::new(64, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(compact.contains("按规则分流"), "{text}");
    }

    #[test]
    fn info_modal_scroll_is_clamped_to_content() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.toast = None;
        app.modal = Some(Modal::Info(InfoModal {
            title: "帮助".into(),
            body: "只有一行".into(),
            scroll: 999,
        }));
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        match &app.modal {
            Some(Modal::Info(info)) => assert_eq!(info.scroll, 0),
            _ => panic!("expected info modal"),
        }

        let body = (0..100)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.modal = Some(Modal::Info(InfoModal {
            title: "帮助".into(),
            body,
            scroll: 999,
        }));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let max = match &app.modal {
            Some(Modal::Info(info)) => {
                assert!(info.scroll > 0 && info.scroll < 999);
                info.scroll
            }
            _ => panic!("expected info modal"),
        };
        if let Some(Modal::Info(info)) = &mut app.modal {
            info.scroll = max.saturating_add(3);
        }
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        match &app.modal {
            Some(Modal::Info(info)) => assert_eq!(info.scroll, max),
            _ => panic!("expected info modal"),
        }
    }

    #[test]
    fn yaml_editor_renders_line_numbers_and_highlights() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.toast = None;
        app.modal = Some(Modal::YamlEditor(YamlEditorModal::new(
            "编辑覆写配置",
            "# 注释\n+rules:\n  - DOMAIN-SUFFIX,example.com,DIRECT",
        )));
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert!(compact.contains("编辑覆写配置"), "{text}");
        assert!(compact.contains("+rules:"), "{text}");
        assert!(compact.contains("DOMAIN-SUFFIX"), "{text}");
        assert!(compact.contains("1"), "{text}");
        assert!(compact.contains("2"), "{text}");
        assert!(compact.contains("3"), "{text}");
    }

    #[test]
    fn clip_spans_handles_cjk_and_horizontal_scroll() {
        let spans = vec![Span::styled("中文abc", Style::default())];
        let clipped = clip_spans(&spans, 1, 4);
        let text: String = clipped.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, " 文a");
        assert_eq!(display_width(&text), 4);
    }

    #[test]
    fn log_wheel_scroll_is_clamped_to_content() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.tab = Tab::Logs;
        app.toast = None;
        for index in 0..100 {
            app.log_store.lock().unwrap().push_back(LogEntry {
                time: "00:00:00".into(),
                level: "INFO",
                target: "test".into(),
                message: format!("line {index}"),
            });
        }
        app.log_scroll = 999;
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(
            app.log_scroll,
            100usize.saturating_sub(app.list_view_height)
        );
    }

    #[test]
    fn rule_files_manager_renders_names_and_toggles() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        app.toast = None;
        app.modal = Some(Modal::RuleFiles(RuleFilesModal::new(vec![
            crate::rule_files::RuleFile {
                id: "a".into(),
                name: "网址直连".into(),
                enabled: true,
                content: "DOMAIN,a.com,DIRECT\n".into(),
                updated: None,
            },
            crate::rule_files::RuleFile {
                id: "b".into(),
                name: "学术".into(),
                enabled: false,
                content: "# empty\n".into(),
                updated: None,
            },
        ])));
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert!(compact.contains("规则文件"), "{text}");
        assert!(compact.contains("网址直连"), "{text}");
        assert!(compact.contains("开关"), "{text}");
        assert!(compact.contains("规则数"), "{text}");
    }

    #[test]
    fn renders_all_screens_without_panicking() {
        let mut app = App::for_test(PathBuf::from("config.example.yaml"));
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();

        for tab in Tab::ALL {
            app.tab = tab;
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        }

        app.tab = Tab::Resources;
        app.resource_section = 0;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("GeoData"));

        app.modal = Some(Modal::Confirm(ConfirmModal {
            title: "确认".into(),
            message: "测试确认弹窗".into(),
            action: crate::app::modal::ConfirmAction::CloseAllConnections,
        }));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        app.modal = Some(Modal::Info(InfoModal {
            title: "帮助".into(),
            body: "测试帮助内容".into(),
            scroll: 0,
        }));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        app.modal = Some(Modal::Form(FormModal::new(
            "编辑",
            vec![Field::new("name", "名称", "demo", FieldKind::Text, "说明")],
            FormAction::AddSubscription,
            "Ctrl+S 提交",
        )));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let backend = ratatui::backend::TestBackend::new(64, 20);
        let mut narrow = ratatui::Terminal::new(backend).unwrap();
        for tab in Tab::ALL {
            app.tab = tab;
            narrow.draw(|frame| draw(frame, &mut app)).unwrap();
        }

        app.modal = Some(Modal::YamlEditor(YamlEditorModal::new(
            "编辑覆写配置",
            "+rules:\n  - MATCH,DIRECT\n",
        )));
        narrow.draw(|frame| draw(frame, &mut app)).unwrap();
    }
}
