//! Màn Cài đặt (sửa trực tiếp từng mục, lưu ngay) và màn Cache & Log.
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Cell, Paragraph, Row, Table, Wrap};

use super::{badge, App, ConfirmAction, Input, Msg, Popup, Tone, ACCENT};
use crate::config::{self, tr, trf, Config};
use crate::logger::{self, LEVELS};
use crate::net::{self, PROXY_TYPES};
use crate::{cache, updater};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SItem {
    Language,
    Threads,
    Workers,
    Timeout,
    Path,
    LogLevel,
    Premium,
    Cache,
    ProxyOn,
    ProxyType,
    ProxyHost,
    ProxyPort,
    ProxyUser,
    ProxyPass,
    ProxyPaste,
    ProxyTest,
}

use SItem::*;
const ITEMS: [SItem; 16] = [
    Language, Threads, Workers, Timeout, Path, LogLevel, Premium, Cache, ProxyOn, ProxyType, ProxyHost, ProxyPort, ProxyUser,
    ProxyPass, ProxyPaste, ProxyTest,
];

fn clean(s: String) -> String {
    s.trim_end_matches(':').trim().to_string()
}

fn label(i: SItem) -> String {
    clean(tr(match i {
        Language => "set_lang_short",
        Threads => "set_threads",
        Workers => "adv_workers",
        Timeout => "adv_timeout",
        Path => "adv_path",
        LogLevel => "tui_log_level",
        Premium => "set_prem",
        Cache => "set_cache",
        ProxyOn => "tui_proxy_on",
        ProxyType => "tui_proxy_type",
        ProxyHost => "tui_proxy_host",
        ProxyPort => "tui_proxy_port",
        ProxyUser => "tui_proxy_user",
        ProxyPass => "tui_proxy_pass",
        ProxyPaste => "tui_proxy_paste",
        ProxyTest => "tui_proxy_test",
    }))
}

fn value(i: SItem, c: &Config) -> Line<'static> {
    let dash = |s: &str| if s.is_empty() { "-".to_string() } else { s.to_string() };
    let text = match i {
        Language => if c.language == "vi" { "Tiếng Việt" } else { "English" }.to_string(),
        Threads => format!("{} conn", c.concurrent_threads),
        Workers => c.max_workers.to_string(),
        Timeout => format!("{}s", c.timeout),
        Path => c.download_dir().display().to_string(),
        LogLevel => c.log_level.clone(),
        Premium => return Line::from(badge(c.force_premium_mode)),
        Cache => return Line::from(badge(c.use_cache)),
        ProxyOn => return Line::from(badge(c.use_proxy)),
        ProxyType => c.proxy_type.clone(),
        ProxyHost => dash(&c.proxy_host),
        ProxyPort => dash(&c.proxy_port),
        ProxyUser => dash(&c.proxy_username),
        ProxyPass => if c.proxy_password.is_empty() { "-".into() } else { "••••••".into() },
        ProxyPaste | ProxyTest => "↵".into(),
    };
    Line::styled(text, Style::new().fg(Color::White))
}

fn help(i: SItem, c: &Config) -> Vec<Line<'static>> {
    let dim = |s: String| Line::styled(s, Style::new().fg(Color::DarkGray));
    match i {
        Language => vec![dim(tr("set_lang"))],
        Threads => vec![
            dim(trf("tui_speed_est", &[("speed", &(c.concurrent_threads * 11))])),
            dim(format!("{} {}", tr("thr_reco"), tr("thr_reco_val"))),
        ],
        Workers => vec![dim(tr("worker_prompt"))],
        Timeout => vec![dim(tr("timeout_prompt"))],
        Path => vec![dim(tr("path_prompt"))],
        LogLevel => vec![dim(tr("log_prompt"))],
        Premium => vec![
            dim(format!("{} {}", tr("prem_when_on"), tr("prem_on_desc"))),
            dim(format!("{} {}", tr("prem_when_off"), tr("prem_off_desc"))),
        ],
        Cache => vec![dim(tr("cache_prompt"))],
        ProxyOn => vec![dim(if net::is_enabled(c) { net::display_url(c, true) } else { tr("px_not_configured") })],
        ProxyType => {
            let mut v = vec![dim(tr(&format!("px_type_{}", c.proxy_type)))];
            if c.proxy_type == "http" {
                v.push(Line::styled(tr("px_warn_http"), Style::new().fg(Color::Yellow)));
            }
            v
        }
        ProxyUser | ProxyPass => vec![dim(tr("px_hint_auth"))],
        ProxyPaste => vec![dim(tr("px_paste_formats"))],
        ProxyTest => vec![dim(tr("px_testing"))],
        ProxyHost | ProxyPort => vec![dim(tr("px_paste_formats"))],
    }
}

fn cycle<T: PartialEq + Copy>(list: &[T], cur: T, back: bool) -> T {
    let i = list.iter().position(|x| *x == cur).unwrap_or(0);
    let n = list.len();
    list[if back { (i + n - 1) % n } else { (i + 1) % n }]
}

/// Kết quả kiểm tra proxy dạng popup.
pub fn proxy_result_popup(results: &[(String, bool, String)]) -> Popup {
    let summary: Vec<String> = results.iter().map(|(n, ok, d)| format!("{n}={} ({d})", if *ok { "OK" } else { "FAIL" })).collect();
    log::info!("Kiểm tra proxy {}: {}", net::display_url(&config::get(), true), summary.join(" | "));
    let mut lines: Vec<Line> = results
        .iter()
        .map(|(name, ok, detail)| {
            Line::from(vec![
                if *ok { Span::styled("✓ ", Style::new().fg(Color::Green).bold()) } else { Span::styled("✖ ", Style::new().fg(Color::Red).bold()) },
                Span::styled(format!("{name:<7} "), Style::new().bold()),
                Span::raw(detail.clone()),
            ])
        })
        .collect();
    lines.push(Line::raw(""));
    if results.len() == 3 && results.iter().all(|r| r.1) {
        lines.push(Line::styled(tr("px_test_ok"), Style::new().fg(Color::Green).bold()));
    } else {
        lines.push(Line::styled(tr("px_test_fail"), Style::new().fg(Color::Red).bold()));
        lines.push(Line::styled(tr("px_fix_title"), Style::new().fg(Color::Yellow)));
        for k in ["px_fix_1", "px_fix_2", "px_fix_3"] {
            lines.push(Line::styled(tr(k), Style::new().fg(Color::DarkGray)));
        }
    }
    Popup::Info { title: tr("px_header"), lines }
}

impl App {
    fn saved(&mut self) {
        if config::save() {
            self.notify(tr("saved"), Tone::Ok);
        } else {
            self.notify("✖ config.json", Tone::Err);
        }
    }

    pub(super) fn start_proxy_test(&mut self) {
        if self.busy.is_none() {
            self.spawn(Some(tr("tui_testing")), async { Msg::ProxyTested(net::test_proxy().await) });
        }
    }

    pub(super) fn settings_key(&mut self, k: KeyEvent) -> bool {
        let sel = self.set_table.selected().unwrap_or(0).min(ITEMS.len() - 1);
        let item = ITEMS[sel];
        match k.code {
            KeyCode::Up => self.set_table.select(Some(sel.saturating_sub(1))),
            KeyCode::Down => self.set_table.select(Some((sel + 1).min(ITEMS.len() - 1))),
            KeyCode::Enter | KeyCode::Char(' ') => self.activate(item, false),
            KeyCode::Left => self.quick_change(item, true),
            KeyCode::Right => self.quick_change(item, false),
            _ => return false,
        }
        true
    }

    /// ←→ đổi nhanh các mục bật/tắt hoặc có danh sách giá trị.
    fn quick_change(&mut self, item: SItem, back: bool) {
        if matches!(item, Language | LogLevel | Premium | Cache | ProxyOn | ProxyType) {
            self.activate(item, back);
        }
    }

    fn activate(&mut self, item: SItem, back: bool) {
        let c = config::get();
        match item {
            Language => {
                config::update(|c| c.language = if c.language == "vi" { "en".into() } else { "vi".into() });
                config::save();
                self.notify(tr("lang_set"), Tone::Ok);
            }
            LogLevel => {
                let next = cycle(&LEVELS, c.log_level.as_str(), back);
                let lvl = logger::set_level(next);
                config::update(|c| c.log_level = lvl);
                self.saved();
            }
            Premium => {
                config::update(|c| c.force_premium_mode = !c.force_premium_mode);
                self.saved();
            }
            Cache => {
                config::update(|c| c.use_cache = !c.use_cache);
                self.saved();
            }
            ProxyOn => {
                config::update(|c| c.use_proxy = !c.use_proxy);
                self.saved();
                if !c.use_proxy && c.proxy_host.is_empty() {
                    self.notify(tr("px_not_configured"), Tone::Warn);
                }
            }
            ProxyType => {
                let t = cycle(&PROXY_TYPES, c.proxy_type.as_str(), back).to_string();
                config::update(|c| c.proxy_type = t);
                self.saved();
            }
            ProxyTest => self.start_proxy_test(),
            _ => {
                let (input, hint) = match item {
                    Threads => (Input::new(&c.concurrent_threads.to_string()), "1 – 64".to_string()),
                    Workers => (Input::new(&c.max_workers.to_string()), "1 – 32".to_string()),
                    Timeout => (Input::new(&c.timeout.to_string()), "5 – 600".to_string()),
                    Path => (Input::new(&c.download_path), tr("path_prompt")),
                    ProxyHost => (Input::new(&c.proxy_host), String::new()),
                    ProxyPort => (Input::new(&c.proxy_port), "1 – 65535".to_string()),
                    ProxyUser => (Input::new(&c.proxy_username), tr("px_hint_auth")),
                    ProxyPass => (Input::secret(&c.proxy_password), String::new()),
                    _ => (Input::default(), tr("px_paste_formats")),
                };
                self.popup = Some(Popup::Edit { title: label(item), hint, input, target: item });
            }
        }
    }

    pub(super) fn apply_edit(&mut self, item: SItem, raw: String) {
        let v = raw.trim().to_string();
        let num = |lo: i64, hi: i64| v.parse::<i64>().ok().map(|n| n.clamp(lo, hi));
        match item {
            Threads | Workers | Timeout => {
                let parsed = match item {
                    Threads => num(1, 64),
                    Workers => num(1, 32),
                    _ => num(5, 600),
                };
                let Some(n) = parsed else {
                    self.notify(tr("tui_invalid_number"), Tone::Err);
                    return;
                };
                config::update(|c| match item {
                    Threads => c.concurrent_threads = n,
                    Workers => c.max_workers = n,
                    _ => c.timeout = n,
                });
                self.saved();
            }
            Path => {
                let p = v.trim_matches('"').to_string();
                if p.is_empty() {
                    return;
                }
                let old = config::get().download_path;
                config::update(|c| c.download_path = p);
                if config::setup_dirs() {
                    self.saved();
                } else {
                    config::update(|c| c.download_path = old);
                    self.notify(tr("path_invalid"), Tone::Err);
                }
            }
            ProxyHost => {
                config::update(|c| c.proxy_host = v);
                self.saved();
            }
            ProxyPort => match v.parse::<u32>() {
                Ok(p) if (1..=65535).contains(&p) => {
                    config::update(|c| c.proxy_port = p.to_string());
                    self.saved();
                }
                _ => self.notify(tr("px_port_invalid"), Tone::Err),
            },
            ProxyUser => {
                config::update(|c| {
                    c.proxy_username = v.clone();
                    if v.is_empty() {
                        c.proxy_password.clear();
                    }
                });
                self.saved();
            }
            ProxyPass => {
                config::update(|c| c.proxy_password = raw);
                self.saved();
            }
            ProxyPaste => {
                let Ok(info) = net::parse_proxy_string(&v) else {
                    self.notify(tr("px_paste_invalid"), Tone::Err);
                    return;
                };
                let kept_type = info.ptype.is_none();
                config::update(|c| {
                    if let Some(t) = &info.ptype {
                        c.proxy_type = t.clone();
                    }
                    c.proxy_host = info.host.clone();
                    c.proxy_port = info.port.clone();
                    c.proxy_username = info.username.clone();
                    c.proxy_password = if info.username.is_empty() { String::new() } else { info.password.clone() };
                });
                self.saved();
                if kept_type {
                    self.notify(trf("tui_no_type_kept", &[("t", &config::get().proxy_type)]), Tone::Warn);
                }
                if config::get().use_proxy {
                    self.start_proxy_test();
                } else {
                    self.popup = Some(Popup::Confirm { text: tr("px_enable_q"), action: ConfirmAction::EnableProxy });
                }
            }
            _ => {}
        }
    }

    pub(super) fn draw_settings(&mut self, f: &mut Frame, area: Rect) {
        let c = config::get();
        let rows: Vec<Row> = ITEMS
            .iter()
            .map(|i| {
                let style = if matches!(i, ProxyOn | ProxyType | ProxyHost | ProxyPort | ProxyUser | ProxyPass | ProxyPaste | ProxyTest) {
                    Style::new().fg(Color::Magenta)
                } else {
                    Style::new().fg(ACCENT)
                };
                Row::new(vec![Cell::from(label(*i)).style(style), Cell::from(value(*i, &c))])
            })
            .collect();
        let sel = self.set_table.selected().unwrap_or(0).min(ITEMS.len() - 1);
        let help_lines = help(ITEMS[sel], &c);
        let [table_area, help_area] =
            Layout::vertical([Constraint::Min(6), Constraint::Length(help_lines.len() as u16 + 2)]).areas(area);
        let table = Table::new(rows, [Constraint::Length(32), Constraint::Fill(1)])
            .row_highlight_style(Style::new().bg(Color::DarkGray).bold())
            .highlight_symbol("▶ ");
        f.render_stateful_widget(table, table_area, &mut self.set_table);
        f.render_widget(
            Paragraph::new(help_lines)
                .wrap(Wrap { trim: true })
                .block(Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(Color::DarkGray))),
            help_area,
        );
    }

    // -----------------------------------------------------------------------
    // Cache & Log
    // -----------------------------------------------------------------------
    pub(super) fn cache_key(&mut self, k: KeyEvent) -> bool {
        match k.code {
            KeyCode::Char('c') | KeyCode::Char('C') => {
                self.popup = Some(Popup::Confirm { text: tr("cache_clear"), action: ConfirmAction::ClearCache });
            }
            KeyCode::Char('o') | KeyCode::Char('O') => updater::open_browser(&logger::log_dir().display().to_string()),
            _ => return false,
        }
        true
    }

    pub(super) fn draw_cache(&mut self, f: &mut Frame, area: Rect) {
        let (size, count) = cache::size();
        let c = config::get();
        let row = |k: String, v: String, col: Color| {
            Line::from(vec![
                Span::styled(format!("{:<22}", clean(k)), Style::new().fg(ACCENT)),
                Span::styled(v, Style::new().fg(col).bold()),
            ])
        };
        let mut lines = vec![
            Line::styled(tr("cache_info"), Style::new().bold()),
            Line::raw(""),
            row(tr("cache_files"), count.to_string(), Color::White),
            row(tr("cache_size"), format!("{:.2} MB", size as f64 / (1024.0 * 1024.0)), Color::White),
            Line::raw(""),
            row(tr("cfg_log"), c.log_level.clone(), Color::White),
        ];
        if let Some(fl) = logger::log_file() {
            lines.push(row(tr("cfg_log_file"), fl.display().to_string(), Color::DarkGray));
        }
        lines.push(row(tr("tui_log_dir"), logger::log_dir().display().to_string(), Color::DarkGray));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_wrap_both_ways() {
        assert_eq!(cycle(&PROXY_TYPES, "socks5", false), "http");
        assert_eq!(cycle(&PROXY_TYPES, "http", true), "socks5");
        assert_eq!(cycle(&LEVELS, "INFO", false), "WARNING");
    }
}
