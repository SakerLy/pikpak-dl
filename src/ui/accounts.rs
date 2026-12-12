//! Màn Tài khoản: account chính + các account phụ, đăng nhập/thêm/xóa/kiểm tra.
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Cell, Paragraph, Row, Table, Wrap};
use serde_json::{Map, Value};

use super::{App, ConfirmAction, Input, LoginTarget, Msg, PoolReason, Popup, Tone, ACCENT};
use crate::config::{self, tr, trf};
use crate::pikpak::api::{new_device_id, LoginResult, PikPakLogin};
use crate::pikpak::pool;

fn account_entry(r: &LoginResult) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("refresh_token".into(), r.refresh_token.clone().into());
    m.insert("device_id".into(), r.device_id.clone().into());
    m.insert("user_id".into(), r.user_id.clone().into());
    m
}

fn field(a: &Map<String, Value>, k: &str) -> String {
    a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// user_id đã có ở account chính hoặc account phụ khác (bỏ qua vị trí `skip`).
fn is_duplicate(uid: &str, skip: Option<usize>, check_main: bool) -> bool {
    let c = config::get();
    !uid.is_empty()
        && ((check_main && uid == c.main_user_id)
            || c.extra_accounts.iter().enumerate().any(|(i, a)| Some(i) != skip && field(a, "user_id") == uid))
}

impl App {
    /// Số dòng: 1 (account chính) + số account phụ.
    fn account_rows(&self) -> usize {
        1 + config::get().extra_accounts.len()
    }

    pub(super) fn accounts_key(&mut self, k: KeyEvent) -> bool {
        let n = self.account_rows();
        let sel = self.acc_table.selected().unwrap_or(0).min(n - 1);
        match k.code {
            KeyCode::Up => self.acc_table.select(Some(sel.saturating_sub(1))),
            KeyCode::Down => self.acc_table.select(Some((sel + 1).min(n - 1))),
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Char('L') => {
                self.open_login(if sel == 0 { LoginTarget::Main } else { LoginTarget::Relogin(sel - 1) })
            }
            KeyCode::Char('a') | KeyCode::Char('A') => self.open_login(LoginTarget::Add),
            KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Delete if sel > 0 => {
                self.popup = Some(Popup::Confirm {
                    text: trf("tui_confirm_remove", &[("n", &sel)]),
                    action: ConfirmAction::RemoveAccount(sel - 1),
                });
            }
            KeyCode::Char('t') | KeyCode::Char('T') => {
                if self.busy.is_none() {
                    self.reload_pool(PoolReason::Test);
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn open_login(&mut self, target: LoginTarget) {
        if self.busy.is_some() {
            return;
        }
        let c = config::get();
        let (title, device_id) = match target {
            LoginTarget::Main => (tr("tui_login_main"), c.device_id.clone()),
            LoginTarget::Add => (tr("acc_add"), new_device_id()),
            // Giữ device_id cũ để PikPak coi là cùng một thiết bị
            LoginTarget::Relogin(i) => (
                format!("{} #{}", tr("acc_relogin"), i + 1),
                c.extra_accounts.get(i).map(|a| field(a, "device_id")).filter(|d| !d.is_empty()).unwrap_or_else(new_device_id),
            ),
        };
        self.popup = Some(Popup::Login { title, target, device_id, user: Input::default(), pass: Input::secret(""), field: 0 });
    }

    pub(super) fn submit_login(&mut self, target: LoginTarget, device_id: String, user: String, pass: String) {
        self.spawn(Some(tr("login_wait")), async move {
            let result = PikPakLogin::new(&user, &pass, &device_id).login().await;
            Msg::LoginDone { target, result }
        });
    }

    pub(super) fn on_login(&mut self, target: LoginTarget, result: Option<LoginResult>) {
        let Some(r) = result else {
            log::error!("Đăng nhập thất bại ({target:?})");
            self.notify(tr("login_fail"), Tone::Err);
            return;
        };
        config::load();
        let msg = match target {
            LoginTarget::Main => {
                config::update(|c| {
                    c.refresh_token = r.refresh_token.clone();
                    c.device_id = r.device_id.clone();
                    c.main_user_id = r.user_id.clone();
                });
                tr("login_success")
            }
            LoginTarget::Add => {
                if is_duplicate(&r.user_id, None, true) {
                    self.notify(tr("acc_duplicate"), Tone::Err);
                    return;
                }
                config::update(|c| c.extra_accounts.push(account_entry(&r)));
                tr("acc_added")
            }
            LoginTarget::Relogin(idx) => {
                if is_duplicate(&r.user_id, Some(idx), true) {
                    self.notify(tr("acc_duplicate"), Tone::Err);
                    return;
                }
                config::update(|c| {
                    if let Some(slot) = c.extra_accounts.get_mut(idx) {
                        *slot = account_entry(&r);
                    }
                });
                trf("acc_relogin_done", &[("n", &(idx + 1))])
            }
        };
        if !config::save() {
            self.notify("✖ config.json", Tone::Err);
            return;
        }
        self.reload_pool(PoolReason::Quiet);
        self.notify(msg, Tone::Ok);
    }

    pub(super) fn remove_account(&mut self, idx: usize) {
        config::update(|c| {
            if idx < c.extra_accounts.len() {
                c.extra_accounts.remove(idx);
            }
        });
        config::save();
        let n = self.account_rows();
        self.acc_table.select(Some(self.acc_table.selected().unwrap_or(0).min(n - 1)));
        self.reload_pool(PoolReason::Quiet);
        self.notify(tr("acc_removed"), Tone::Ok);
    }

    pub(super) fn draw_accounts(&mut self, f: &mut Frame, area: Rect) {
        let c = config::get();
        let p = pool::get_pool();
        let status = |index: usize, has_token: bool| -> Line<'static> {
            if !has_token {
                return Line::styled(tr("tui_not_logged"), Style::new().fg(Color::DarkGray));
            }
            match p.slot_by_index(index) {
                None => Line::styled(tr("acc_st_unknown"), Style::new().fg(Color::DarkGray)),
                Some(s) if s.ready => Line::styled(format!("✓ {}", tr("acc_st_ok")), Style::new().fg(Color::Green)),
                Some(s) if s.api.needs_relogin() => Line::styled(format!("✖ {}", tr("acc_st_relogin")), Style::new().fg(Color::Red).bold()),
                Some(s) => Line::from(vec![
                    Span::styled(format!("✖ {} ", tr("acc_st_error")), Style::new().fg(Color::Red)),
                    Span::styled(s.error.chars().take(40).collect::<String>(), Style::new().fg(Color::DarkGray)),
                ]),
            }
        };
        let short = |d: &str| if d.is_empty() { "-".to_string() } else { format!("{}…", d.chars().take(12).collect::<String>()) };
        let dash = |s: String| if s.is_empty() { "-".to_string() } else { s };
        let mut rows = vec![Row::new(vec![
            Cell::from("MAIN").style(Style::new().fg(ACCENT).bold()),
            Cell::from(tr("tui_main")),
            Cell::from(dash(c.main_user_id.clone())),
            Cell::from(short(&c.device_id)).style(Style::new().fg(Color::DarkGray)),
            Cell::from(status(0, !c.refresh_token.is_empty())),
        ])];
        for (i, a) in c.extra_accounts.iter().enumerate() {
            rows.push(Row::new(vec![
                Cell::from(format!("#{}", i + 1)).style(Style::new().fg(ACCENT).bold()),
                Cell::from(tr("tui_extra")),
                Cell::from(dash(field(a, "user_id"))),
                Cell::from(short(&field(a, "device_id"))).style(Style::new().fg(Color::DarkGray)),
                Cell::from(status(i + 1, !field(a, "refresh_token").is_empty())),
            ]));
        }
        let n = p.size();
        let [info, table_area, foot] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(4), Constraint::Length(2)]).areas(area);
        f.render_widget(
            Paragraph::new(Line::styled(tr("acc_info"), Style::new().fg(Color::DarkGray))).wrap(Wrap { trim: true }),
            info,
        );
        let table = Table::new(
            rows,
            [Constraint::Length(5), Constraint::Length(8), Constraint::Length(22), Constraint::Length(15), Constraint::Fill(1)],
        )
        .header(
            Row::new(vec!["#".to_string(), tr("tui_col_type"), tr("acc_col_user"), "Device ID".into(), tr("acc_col_status")])
                .style(Style::new().fg(ACCENT).bold()),
        )
        .row_highlight_style(Style::new().bg(Color::DarkGray))
        .highlight_symbol("▶ ")
        .block(Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(Color::DarkGray)));
        f.render_stateful_widget(table, table_area, &mut self.acc_table);
        f.render_widget(
            Paragraph::new(Line::styled(
                format!("⚡ {}: {}  (~{} MB/s)", tr("acc_pool_size"), n, n * 11),
                Style::new().fg(Color::Green).bold(),
            )),
            foot.inner(Margin::new(0, 0)),
        );
    }
}
