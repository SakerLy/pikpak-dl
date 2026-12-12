//! Giao diện TUI toàn màn hình (ratatui): menu bên trái, nội dung bên phải,
//! thanh gợi ý phím ở dưới. Tác vụ mạng chạy nền trên tokio và báo kết quả qua kênh `Msg`.
mod accounts;
mod download;
mod settings;

use std::future::Future;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::execute;
use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, TableState, Wrap};

use crate::config::{self, tr, trf, APP_VERSION};
use crate::download::Prepared;
use crate::net;
use crate::pikpak::api::{LoginResult, PikPakApi};
use crate::pikpak::{gc, pool};
use crate::updater::{self, UpdateInfo};

const ASCII_LOGO: [&str; 6] = [
    "██████╗ ██╗██╗  ██╗██████╗  █████╗ ██╗  ██╗",
    "██╔══██╗██║██║ ██╔╝██╔══██╗██╔══██╗██║ ██╔╝",
    "██████╔╝██║█████╔╝ ██████╔╝███████║█████╔╝",
    "██╔═══╝ ██║██╔═██╗ ██╔═══╝ ██╔══██║██╔═██╗",
    "██║     ██║██║  ██╗██║     ██║  ██║██║  ██╗",
    "╚═╝     ╚═╝╚═╝  ╚═╝╚═╝     ╚═╝  ╚═╝╚═╝  ╚═╝",
];
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub const ACCENT: Color = Color::Cyan;

/// Kết quả các tác vụ chạy nền gửi về vòng lặp giao diện.
pub enum Msg {
    PoolLoaded(PoolReason),
    LoginDone { target: LoginTarget, result: Option<LoginResult> },
    Analyzed { links: Vec<Prepared>, failed: Vec<String> },
    DownloadFinished,
    ProxyTested(Vec<(String, bool, String)>),
    Update(UpdateInfo),
    Nothing,
}

#[derive(Clone, Copy, PartialEq)]
pub enum PoolReason {
    Startup,
    Test,
    Quiet,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Ok,
    Warn,
    Err,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Download,
    Accounts,
    Settings,
    Cache,
    Exit,
}

const TABS: [Tab; 5] = [Tab::Download, Tab::Accounts, Tab::Settings, Tab::Cache, Tab::Exit];

impl Tab {
    fn label(self) -> String {
        tr(match self {
            Tab::Download => "tui_tab_download",
            Tab::Accounts => "tui_tab_accounts",
            Tab::Settings => "tui_tab_settings",
            Tab::Cache => "tui_tab_cache",
            Tab::Exit => "menu_0",
        })
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum LoginTarget {
    Main,
    Add,
    Relogin(usize),
}

#[derive(Clone, Copy)]
pub enum ConfirmAction {
    RemoveAccount(usize),
    ClearCache,
    Quit,
    EnableProxy,
}

pub enum Popup {
    Edit { title: String, hint: String, input: Input, target: settings::SItem },
    Confirm { text: String, action: ConfirmAction },
    Login { title: String, target: LoginTarget, device_id: String, user: Input, pass: Input, field: usize },
    Info { title: String, lines: Vec<Line<'static>> },
    Update(UpdateInfo),
}

pub struct App {
    tab: usize,
    focus_content: bool,
    popup: Option<Popup>,
    busy: Option<String>,
    notice: Option<(String, Tone, Instant)>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    api: Arc<PikPakApi>,
    dl: download::DownloadState,
    acc_table: TableState,
    set_table: TableState,
    quit: bool,
    tick: usize,
    last_key: Instant,
}

// ---------------------------------------------------------------------------
// Ô nhập một dòng
// ---------------------------------------------------------------------------
#[derive(Clone, Default)]
pub struct Input {
    pub value: String,
    cursor: usize,
    masked: bool,
}

impl Input {
    pub fn new(v: &str) -> Self {
        Input { value: v.to_string(), cursor: v.chars().count(), masked: false }
    }

    pub fn secret(v: &str) -> Self {
        Input { masked: true, ..Input::new(v) }
    }

    fn byte_at(&self, ci: usize) -> usize {
        self.value.char_indices().nth(ci).map(|(b, _)| b).unwrap_or(self.value.len())
    }

    pub fn insert_str(&mut self, s: &str) {
        let at = self.byte_at(self.cursor);
        self.value.insert_str(at, s);
        self.cursor += s.chars().count();
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    /// Xử lý phím sửa chữ; true nếu đã dùng phím đó.
    pub fn handle(&mut self, k: &KeyEvent) -> bool {
        let n = self.value.chars().count();
        match k.code {
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => self.clear(),
            KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                self.insert_str(&c.to_string())
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                let at = self.byte_at(self.cursor);
                self.value.remove(at);
            }
            KeyCode::Delete if self.cursor < n => {
                let at = self.byte_at(self.cursor);
                self.value.remove(at);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(n),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = n,
            KeyCode::Backspace | KeyCode::Delete => {}
            _ => return false,
        }
        true
    }

    pub fn render(&self, f: &mut Frame, area: Rect, title: &str, focused: bool) {
        let shown = if self.masked { "•".repeat(self.value.chars().count()) } else { self.value.clone() };
        let inner_w = area.width.saturating_sub(2) as usize;
        let before: String = shown.chars().take(self.cursor).collect();
        let cur_w = Span::raw(before).width();
        // Cuộn ngang để con trỏ luôn nằm trong ô
        let scroll = cur_w.saturating_sub(inner_w.saturating_sub(1));
        let border = if focused { Style::new().fg(Color::Yellow) } else { Style::new().fg(Color::DarkGray) };
        let p = Paragraph::new(shown)
            .scroll((0, scroll as u16))
            .block(Block::bordered().border_type(BorderType::Rounded).title(format!(" {title} ")).border_style(border));
        f.render_widget(p, area);
        if focused {
            f.set_cursor_position((area.x + 1 + (cur_w - scroll) as u16, area.y + 1));
        }
    }
}

// ---------------------------------------------------------------------------
// Tiện ích vẽ
// ---------------------------------------------------------------------------
pub fn panel(title: &str, focused: bool) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Span::styled(format!(" {title} "), Style::new().bold()))
        .border_style(if focused { Style::new().fg(ACCENT) } else { Style::new().fg(Color::DarkGray) })
}

pub fn badge(on: bool) -> Span<'static> {
    if on {
        Span::styled(format!("● {}", tr("on")), Style::new().fg(Color::Green).bold())
    } else {
        Span::styled(format!("○ {}", tr("off")), Style::new().fg(Color::Red))
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

/// Số dòng khi xuống dòng tự động trong độ rộng `w` (ước lượng theo độ rộng ký tự).
fn wrapped_height(lines: &[Line], w: u16) -> u16 {
    let w = w.max(1) as usize;
    lines.iter().map(|l| (l.width().max(1)).div_ceil(w) as u16).sum()
}

pub fn run() {
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let mut app = App::new();
    app.startup();
    while !app.quit {
        while let Ok(m) = app.rx.try_recv() {
            app.on_msg(m);
        }
        let _ = terminal.draw(|f| app.draw(f));
        if event::poll(Duration::from_millis(100)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => app.on_key(k),
                Ok(Event::Paste(s)) => app.on_paste(&s),
                _ => {}
            }
        }
        app.tick = app.tick.wrapping_add(1);
    }
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
}

impl App {
    fn new() -> Self {
        let (tx, rx) = channel();
        App {
            tab: 0,
            focus_content: true,
            popup: None,
            busy: None,
            notice: None,
            tx,
            rx,
            api: Arc::new(PikPakApi::main()),
            dl: download::DownloadState::default(),
            acc_table: TableState::default().with_selected(0),
            set_table: TableState::default().with_selected(0),
            quit: false,
            tick: 0,
            last_key: Instant::now(),
        }
    }

    /// Chạy tác vụ nền; `busy` hiện vòng xoay ở thanh dưới cho tới khi có kết quả.
    pub fn spawn<F>(&mut self, busy: Option<String>, fut: F)
    where
        F: Future<Output = Msg> + Send + 'static,
    {
        if busy.is_some() {
            self.busy = busy;
        }
        let tx = self.tx.clone();
        crate::RT.spawn(async move {
            let _ = tx.send(fut.await);
        });
    }

    pub fn notify(&mut self, text: impl Into<String>, tone: Tone) {
        self.notice = Some((text.into(), tone, Instant::now()));
    }

    pub fn reload_pool(&mut self, reason: PoolReason) {
        self.spawn(Some(tr("tui_checking")), async move {
            pool::reload_pool().await;
            Msg::PoolLoaded(reason)
        });
    }

    fn startup(&mut self) {
        self.spawn(Some(tr("tui_checking")), async {
            if pool::reload_pool().await > 0 {
                gc::run().await;
            }
            Msg::PoolLoaded(PoolReason::Startup)
        });
        self.spawn(None, async {
            match updater::check_for_updates().await {
                Some(u) => Msg::Update(u),
                None => Msg::Nothing,
            }
        });
    }

    fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::PoolLoaded(reason) => {
                self.busy = None;
                self.on_pool_loaded(reason);
            }
            Msg::LoginDone { target, result } => {
                self.busy = None;
                self.on_login(target, result);
            }
            Msg::Analyzed { links, failed } => {
                self.busy = None;
                self.on_analyzed(links, failed);
            }
            Msg::DownloadFinished => self.on_download_finished(),
            Msg::ProxyTested(r) => {
                self.busy = None;
                self.popup = Some(settings::proxy_result_popup(&r));
            }
            Msg::Update(u) => {
                if self.popup.is_none() {
                    self.popup = Some(Popup::Update(u));
                }
            }
            Msg::Nothing => {}
        }
    }

    fn on_pool_loaded(&mut self, reason: PoolReason) {
        let p = pool::get_pool();
        let n = p.size();
        match reason {
            PoolReason::Startup => {
                // Báo rõ account nào hỏng và cách sửa, thay vì để pool âm thầm về 0
                let warns: Vec<Line> = p
                    .failed()
                    .iter()
                    .map(|s| {
                        let msg = if s.api.needs_relogin() {
                            if s.index == 0 {
                                tr("warn_main_relogin")
                            } else {
                                trf("warn_extra_relogin", &[("n", &s.index)])
                            }
                        } else {
                            trf("warn_acc_error", &[("label", &s.api.label), ("err", &s.error)])
                        };
                        Line::styled(msg, Style::new().fg(Color::Yellow))
                    })
                    .collect();
                if !warns.is_empty() && self.popup.is_none() {
                    self.popup = Some(Popup::Info { title: tr("tui_tab_accounts"), lines: warns });
                } else if n > 1 {
                    self.notify(trf("pool_startup", &[("n", &n), ("speed", &(n * 11))]), Tone::Ok);
                }
            }
            PoolReason::Test => {
                let c = config::get();
                let total = usize::from(!c.refresh_token.is_empty()) + c.extra_accounts.len();
                let tone = if n == total && n > 0 { Tone::Ok } else { Tone::Warn };
                self.notify(trf("acc_active", &[("n", &n), ("total", &total)]), tone);
            }
            PoolReason::Quiet => {}
        }
    }

    fn request_quit(&mut self) {
        if self.dl.is_running() {
            self.popup = Some(Popup::Confirm { text: tr("tui_confirm_quit"), action: ConfirmAction::Quit });
        } else {
            self.quit = true;
        }
    }

    fn on_paste(&mut self, s: &str) {
        let one_line = s.replace(['\r', '\n'], " ");
        match &mut self.popup {
            Some(Popup::Edit { input, .. }) => input.insert_str(one_line.trim()),
            Some(Popup::Login { user, pass, field, .. }) => {
                if *field == 0 { user } else { pass }.insert_str(one_line.trim())
            }
            Some(_) => {}
            None if self.focus_content && TABS[self.tab] == Tab::Download => self.download_paste(&one_line),
            None => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        // Dán bằng phím (terminal không hỗ trợ bracketed paste): các phím tới dồn dập
        let burst = self.last_key.elapsed() < Duration::from_millis(30);
        self.last_key = Instant::now();
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.request_quit();
            return;
        }
        if self.popup.is_some() {
            self.popup_key(k);
            return;
        }
        if !self.focus_content {
            match k.code {
                KeyCode::Up => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
                KeyCode::Down => self.tab = (self.tab + 1) % TABS.len(),
                KeyCode::Char(c @ '1'..='5') => {
                    self.tab = c as usize - '1' as usize;
                    self.open_tab();
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Tab => self.open_tab(),
                KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => self.request_quit(),
                _ => {}
            }
            return;
        }
        let handled = match TABS[self.tab] {
            Tab::Download => self.download_key(k, burst),
            Tab::Accounts => self.accounts_key(k),
            Tab::Settings => self.settings_key(k),
            Tab::Cache => self.cache_key(k),
            Tab::Exit => false,
        };
        if !handled && k.code == KeyCode::Esc {
            self.focus_content = false;
        }
    }

    fn open_tab(&mut self) {
        if TABS[self.tab] == Tab::Exit {
            self.request_quit();
        } else {
            self.focus_content = true;
        }
    }

    fn popup_key(&mut self, k: KeyEvent) {
        let Some(mut p) = self.popup.take() else { return };
        let keep = match &mut p {
            Popup::Edit { input, target, .. } => match k.code {
                KeyCode::Esc => false,
                KeyCode::Enter => {
                    let (t, v) = (*target, input.value.clone());
                    self.apply_edit(t, v);
                    false
                }
                _ => {
                    input.handle(&k);
                    true
                }
            },
            Popup::Confirm { action, .. } => match k.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    let a = *action;
                    self.do_confirm(a);
                    false
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => false,
                _ => true,
            },
            Popup::Login { target, device_id, user, pass, field, .. } => match k.code {
                KeyCode::Esc => false,
                KeyCode::Tab | KeyCode::Down | KeyCode::Up | KeyCode::BackTab => {
                    *field = 1 - *field;
                    true
                }
                KeyCode::Enter if *field == 0 => {
                    *field = 1;
                    true
                }
                KeyCode::Enter => {
                    if user.value.trim().is_empty() || pass.value.is_empty() {
                        true
                    } else {
                        let (t, d, u, pw) = (*target, device_id.clone(), user.value.trim().to_string(), pass.value.clone());
                        self.submit_login(t, d, u, pw);
                        false
                    }
                }
                _ => {
                    if *field == 0 { user } else { pass }.handle(&k);
                    true
                }
            },
            Popup::Info { .. } => !matches!(k.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char(' ')),
            Popup::Update(u) => match k.code {
                KeyCode::Enter => {
                    updater::open_browser(&u.url);
                    false
                }
                KeyCode::Esc => false,
                _ => true,
            },
        };
        // Hành động trong popup có thể đã mở popup khác (vd. xác nhận bật proxy)
        if keep && self.popup.is_none() {
            self.popup = Some(p);
        }
    }

    fn do_confirm(&mut self, a: ConfirmAction) {
        match a {
            ConfirmAction::Quit => {
                self.dl.cancel_all();
                self.quit = true;
            }
            ConfirmAction::RemoveAccount(i) => self.remove_account(i),
            ConfirmAction::ClearCache => {
                crate::cache::clear_all();
                self.notify(tr("cache_cleared"), Tone::Ok);
            }
            ConfirmAction::EnableProxy => {
                config::update(|c| c.use_proxy = true);
                config::save();
                self.start_proxy_test();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Vẽ
    // -----------------------------------------------------------------------
    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let big = area.height >= 34 && area.width >= 80;
        let [head, body, foot] =
            Layout::vertical([Constraint::Length(if big { 9 } else { 1 }), Constraint::Min(8), Constraint::Length(1)]).areas(area);
        self.draw_header(f, head, big);
        let [side, main] = Layout::horizontal([Constraint::Length(26), Constraint::Min(30)]).areas(body);
        self.draw_sidebar(f, side);
        let tab = TABS[self.tab];
        let block = panel(&tab.label(), self.focus_content);
        let inner = block.inner(main).inner(Margin::new(1, 0));
        f.render_widget(block, main);
        match tab {
            Tab::Download => self.draw_download(f, inner),
            Tab::Accounts => self.draw_accounts(f, inner),
            Tab::Settings => self.draw_settings(f, inner),
            Tab::Cache => self.draw_cache(f, inner),
            Tab::Exit => f.render_widget(
                Paragraph::new(vec![Line::raw(""), Line::styled(tr("menu_0"), Style::new().fg(Color::Red).bold())]),
                inner,
            ),
        }
        self.draw_footer(f, foot);
        self.draw_popup(f, area);
    }

    fn draw_header(&self, f: &mut Frame, area: Rect, big: bool) {
        let ver = Line::from(vec![
            Span::styled(format!("VERSION {APP_VERSION}"), Style::new().bold()),
            Span::raw(" | "),
            Span::styled(tr("menu_dev"), Style::new().fg(Color::DarkGray)),
        ]);
        if !big {
            let mut l = Line::from(vec![Span::styled("PikPak Downloader  ", Style::new().fg(ACCENT).bold())]);
            l.spans.extend(ver.spans);
            f.render_widget(Paragraph::new(l).alignment(Alignment::Center), area);
            return;
        }
        // Căn giữa cả khối logo (cùng lề trái) để các dòng không lệch nhau
        let w = ASCII_LOGO.iter().map(|l| Span::raw(*l).width()).max().unwrap_or(0);
        let mut lines: Vec<Line> = vec![Line::raw("")];
        for l in ASCII_LOGO {
            let pad = " ".repeat(w - Span::raw(l).width());
            lines.push(Line::styled(format!("{l}{pad}"), Style::new().fg(ACCENT).bold()));
        }
        lines.push(Line::raw(""));
        lines.push(ver);
        f.render_widget(Paragraph::new(lines).alignment(Alignment::Center), area);
    }

    fn draw_sidebar(&self, f: &mut Frame, area: Rect) {
        let block = panel("PikPak", !self.focus_content);
        let inner = block.inner(area);
        f.render_widget(block, area);
        let [list_area, pool_area] = Layout::vertical([Constraint::Min(6), Constraint::Length(4)]).areas(inner);
        let items: Vec<ListItem> = TABS
            .iter()
            .enumerate()
            .map(|(i, t)| ListItem::new(format!(" {}  {}", i + 1, t.label())))
            .collect();
        let hl = if self.focus_content {
            Style::new().fg(ACCENT).bold()
        } else {
            Style::new().bg(ACCENT).fg(Color::Black).bold()
        };
        let mut state = ListState::default().with_selected(Some(self.tab));
        f.render_stateful_widget(List::new(items).highlight_style(hl).highlight_symbol("▌"), list_area, &mut state);

        let c = config::get();
        let n = pool::get_pool().size();
        let lines = if c.refresh_token.is_empty() {
            vec![Line::styled(format!(" {}", tr("tui_not_logged")), Style::new().fg(Color::Yellow))]
        } else {
            let col = if n > 0 { Color::Green } else { Color::Red };
            vec![
                Line::styled(format!(" {}", tr("tui_tab_accounts")), Style::new().fg(Color::DarkGray)),
                Line::styled(format!(" {}", trf("tui_pool", &[("n", &n), ("speed", &(n * 11))])), Style::new().fg(col).bold()),
            ]
        };
        let mut all = lines;
        if net::is_enabled(&c) {
            all.push(Line::styled(format!(" Proxy: {}", c.proxy_type), Style::new().fg(Color::DarkGray)));
        }
        f.render_widget(Paragraph::new(all).block(Block::new().borders(Borders::TOP).border_style(Style::new().fg(Color::DarkGray))), pool_area);
    }

    fn hints(&self) -> String {
        match &self.popup {
            Some(Popup::Login { .. }) => return tr("tui_hint_login"),
            Some(Popup::Update(_)) => return tr("tui_update_open"),
            Some(_) => return tr("tui_hint_popup"),
            None => {}
        }
        if !self.focus_content {
            return tr("tui_hint_sidebar");
        }
        match TABS[self.tab] {
            Tab::Download => self.download_hints(),
            Tab::Accounts => tr("tui_hint_accounts"),
            Tab::Settings => tr("tui_hint_settings"),
            Tab::Cache => tr("tui_hint_cache"),
            Tab::Exit => tr("tui_hint_sidebar"),
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let right: Option<Span> = if let Some(b) = &self.busy {
            Some(Span::styled(format!("{} {b} ", SPINNER[self.tick % SPINNER.len()]), Style::new().fg(Color::Yellow)))
        } else {
            self.notice.as_ref().filter(|n| n.2.elapsed() < Duration::from_secs(6)).map(|(t, tone, _)| {
                let col = match tone {
                    Tone::Ok => Color::Green,
                    Tone::Warn => Color::Yellow,
                    Tone::Err => Color::Red,
                };
                Span::styled(format!("{t} "), Style::new().fg(col).bold())
            })
        };
        let rw = right.as_ref().map(|s| s.width() as u16).unwrap_or(0).min(area.width / 2 + 10);
        let [l, r] = Layout::horizontal([Constraint::Min(10), Constraint::Length(rw)]).areas(area);
        f.render_widget(Paragraph::new(Span::styled(format!(" {}", self.hints()), Style::new().fg(Color::DarkGray))), l);
        if let Some(s) = right {
            f.render_widget(Paragraph::new(s).alignment(Alignment::Right), r);
        }
    }

    fn draw_popup(&mut self, f: &mut Frame, area: Rect) {
        let Some(p) = &self.popup else { return };
        let w = 72u16.min(area.width.saturating_sub(4));
        let inner_w = w.saturating_sub(4);
        let frame = |f: &mut Frame, title: &str, h: u16, color: Color| -> Rect {
            let r = centered(area, w, h);
            f.render_widget(Clear, r);
            let b = Block::bordered()
                .border_type(BorderType::Rounded)
                .title(Span::styled(format!(" {title} "), Style::new().bold()))
                .border_style(Style::new().fg(color));
            let inner = b.inner(r).inner(Margin::new(1, 0));
            f.render_widget(b, r);
            inner
        };
        match p {
            Popup::Edit { title, hint, input, .. } => {
                let hint_lines = vec![Line::styled(hint.clone(), Style::new().fg(Color::DarkGray))];
                let hh = if hint.is_empty() { 0 } else { wrapped_height(&hint_lines, inner_w) + 1 };
                let inner = frame(f, title, hh + 5, Color::Yellow);
                let [h, i] = Layout::vertical([Constraint::Length(hh), Constraint::Length(3)]).areas(inner);
                f.render_widget(Paragraph::new(hint_lines).wrap(Wrap { trim: false }), h);
                input.render(f, i, title, true);
            }
            Popup::Confirm { text, .. } => {
                let lines = vec![Line::styled(text.clone(), Style::new().bold()), Line::raw(""), Line::styled("Enter / Y  ·  Esc / N", Style::new().fg(Color::DarkGray))];
                let inner = frame(f, "?", wrapped_height(&lines, inner_w) + 3, Color::Yellow);
                f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
            }
            Popup::Login { title, user, pass, field, .. } => {
                let inner = frame(f, title, 9, ACCENT);
                let [u, p] = Layout::vertical([Constraint::Length(3), Constraint::Length(3)]).areas(inner);
                user.render(f, u, &tr("login_user"), *field == 0);
                pass.render(f, p, &tr("login_pass"), *field == 1);
            }
            Popup::Info { title, lines } => {
                let h = wrapped_height(lines, inner_w) + 2;
                let inner = frame(f, title, h, ACCENT);
                f.render_widget(Paragraph::new(lines.clone()).wrap(Wrap { trim: false }), inner);
            }
            Popup::Update(u) => {
                let mut lines = vec![
                    Line::styled(format!("{}: v{}", tr("update_found"), u.tag), Style::new().fg(Color::Yellow).bold()),
                    Line::styled(format!("Current: {APP_VERSION}"), Style::new().fg(Color::DarkGray)),
                    Line::raw(""),
                ];
                lines.extend(u.body.lines().take(12).map(|l| Line::raw(l.to_string())));
                lines.push(Line::raw(""));
                lines.push(Line::styled(tr("update_ask_web"), Style::new().bold()));
                let inner = frame(f, "UPDATE", wrapped_height(&lines, inner_w) + 2, Color::Green);
                f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEventState;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent { code, modifiers: KeyModifiers::NONE, kind: KeyEventKind::Press, state: KeyEventState::NONE }
    }

    #[test]
    fn input_edits_unicode() {
        let mut i = Input::new("tập");
        i.handle(&key(KeyCode::Left));
        i.handle(&key(KeyCode::Backspace));
        assert_eq!(i.value, "tp");
        i.handle(&key(KeyCode::Char('ậ')));
        assert_eq!(i.value, "tập");
        i.handle(&key(KeyCode::Home));
        i.handle(&key(KeyCode::Delete));
        assert_eq!(i.value, "ập");
        i.insert_str("t");
        assert_eq!(i.value, "tập");
    }
}

#[cfg(test)]
mod render_smoke {
    use super::*;
    use ratatui::backend::TestBackend;

    fn dump(app: &mut App, w: u16, h: u16) -> String {
        let mut t = ratatui::Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>().trim_end().to_string()).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn dump_screens() {
        let mut app = App::new();
        for (i, name) in ["download", "accounts", "settings", "cache"].iter().enumerate() {
            app.tab = i;
            let out = dump(&mut app, 110, 36);
            assert!(out.contains("VERSION"), "{name}");
            // Màn hẹp vẫn vẽ được, không panic
            dump(&mut app, 60, 16);
        }
        app.tab = 0;
        app.popup = Some(Popup::Login { title: "Login".into(), target: LoginTarget::Main, device_id: String::new(), user: Input::new("me@x.com"), pass: Input::secret("abc"), field: 1 });
        assert!(dump(&mut app, 100, 26).contains("•••"));
    }
}
