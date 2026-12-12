//! Màn Tải xuống: nhập link → chọn file → bảng tiến độ → kết quả.
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Cell, Gauge, Paragraph, Row, Table, TableState, Wrap};

use super::{App, Input, Msg, Tone, ACCENT};
use crate::config::{self, tr, trf};
use crate::download::dashboard::{is_fail, is_good, DONE_STATUS, SKIP_STATUS};
use crate::download::paths::{safe_name, safe_rel_dir};
use crate::download::{collect_files, format_size, format_time, get_tree_and_prepare, Downloader, Item, Prepared, Progress};
use crate::pikpak::pool;

#[derive(Default, PartialEq, Clone, Copy)]
pub enum Stage {
    #[default]
    Form,
    Select,
    Running,
    Done,
}

#[derive(Default)]
pub struct DownloadState {
    stage: Stage,
    links: Input,
    pwd: Input,
    /// 0 = ô link, 1 = ô mật khẩu, 2 = nút phân tích
    field: usize,
    link_count: usize,
    failed_links: Vec<String>,
    items: Vec<Item>,
    picked: Vec<bool>,
    table: TableState,
    run_files: Vec<Item>,
    downloader: Option<Arc<Downloader>>,
    user_cancelled: bool,
    done_count: usize,
    failed: Vec<(Item, String)>,
    failed_table: TableState,
}

impl DownloadState {
    pub fn is_running(&self) -> bool {
        self.stage == Stage::Running
    }

    /// Hủy lượt tải đang chạy.
    pub fn cancel_all(&mut self) {
        if let Some(d) = &self.downloader {
            if self.stage == Stage::Running && !d.cancelled() {
                d.cancel.store(true, Ordering::SeqCst);
                self.user_cancelled = true;
                for p in d.progress.lock().unwrap().values_mut() {
                    if !is_good(&p.status) && !["Error", "Failed", "Cancelled", "Waiting"].contains(&p.status.as_str()) {
                        p.status = "Cancelling...".into();
                    }
                }
            }
        }
    }
}

/// Link trong ô nhập: cách nhau bằng dấu phẩy/khoảng trắng, bỏ trùng, giữ thứ tự.
pub fn split_links(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in raw.split(|c: char| c == ',' || c.is_whitespace()).filter(|u| !u.is_empty()) {
        if !out.iter().any(|x| x == u) {
            out.push(u.to_string());
        }
    }
    out
}

/// Đường dẫn file khi lưu (đã làm sạch), không phân biệt hoa thường như ổ đĩa Windows.
fn local_key(f: &Item) -> String {
    let p = safe_rel_dir(&f.file.path).join(safe_name(&f.file.name));
    p.to_string_lossy().replace('\\', "/").to_lowercase()
}

/// Bỏ file trùng (cùng link dán 2 lần) và tách file trùng đường dẫn giữa các link.
pub fn dedupe(items: Vec<Item>) -> Vec<Item> {
    let (mut seen_files, mut seen_paths) = (HashSet::new(), HashSet::new());
    let mut out = Vec::new();
    for mut f in items {
        if !seen_files.insert((f.share_id.clone(), f.file.id.clone())) {
            continue;
        }
        // Hai link có file trùng đường dẫn: tách vào thư mục riêng để không ghi đè nhau
        if seen_paths.contains(&local_key(&f)) {
            f.file.path = format!("{}/{}", f.share_id, f.file.path);
        }
        seen_paths.insert(local_key(&f));
        out.push(f);
    }
    out
}

fn move_sel(t: &mut TableState, len: usize, delta: isize) {
    if len == 0 {
        return;
    }
    let cur = t.selected().unwrap_or(0) as isize;
    t.select(Some((cur + delta).clamp(0, len as isize - 1) as usize));
}

fn nav(k: &KeyEvent, t: &mut TableState, len: usize) -> bool {
    match k.code {
        KeyCode::Up => move_sel(t, len, -1),
        KeyCode::Down => move_sel(t, len, 1),
        KeyCode::PageUp => move_sel(t, len, -10),
        KeyCode::PageDown => move_sel(t, len, 10),
        KeyCode::Home => t.select(Some(0)),
        KeyCode::End => t.select(Some(len.saturating_sub(1))),
        _ => return false,
    }
    true
}

fn bar(pct: f64, color: Color) -> Vec<Span<'static>> {
    let filled = ((20.0 * pct / 100.0) as usize).min(20);
    vec![
        Span::styled("━".repeat(filled), Style::new().fg(color)),
        Span::styled("━".repeat(20 - filled), Style::new().fg(Color::DarkGray)),
        Span::raw(format!(" {pct:>3.0}%")),
    ]
}

impl App {
    pub(super) fn download_hints(&self) -> String {
        tr(match self.dl.stage {
            Stage::Form => "tui_hint_form",
            Stage::Select => "tui_hint_select",
            Stage::Running => "tui_hint_running",
            Stage::Done => "tui_hint_done",
        })
    }

    pub(super) fn download_paste(&mut self, s: &str) {
        if self.dl.stage == Stage::Form {
            match self.dl.field {
                0 => self.dl.links.insert_str(s),
                1 => self.dl.pwd.insert_str(s.trim()),
                _ => {}
            }
        }
    }

    pub(super) fn download_key(&mut self, k: KeyEvent, burst: bool) -> bool {
        match self.dl.stage {
            Stage::Form => match k.code {
                KeyCode::Esc => false,
                KeyCode::Tab | KeyCode::Down => {
                    self.dl.field = (self.dl.field + 1) % 3;
                    true
                }
                KeyCode::BackTab | KeyCode::Up => {
                    self.dl.field = (self.dl.field + 2) % 3;
                    true
                }
                // Dán nhiều dòng vào terminal không có bracketed paste: Enter giữa đoạn dán là dấu cách
                KeyCode::Enter if self.dl.field == 0 && burst => {
                    self.dl.links.insert_str(" ");
                    true
                }
                KeyCode::Enter if self.dl.field == 0 => {
                    self.dl.field = 1;
                    true
                }
                KeyCode::Enter => {
                    self.start_analyze();
                    true
                }
                _ => match self.dl.field {
                    0 => self.dl.links.handle(&k),
                    1 => self.dl.pwd.handle(&k),
                    _ => false,
                },
            },
            Stage::Select => {
                let n = self.dl.items.len();
                if nav(&k, &mut self.dl.table, n) {
                    return true;
                }
                match k.code {
                    KeyCode::Char(' ') => {
                        if let Some(i) = self.dl.table.selected() {
                            if let Some(p) = self.dl.picked.get_mut(i) {
                                *p = !*p;
                            }
                            move_sel(&mut self.dl.table, n, 1);
                        }
                    }
                    KeyCode::Char('a') | KeyCode::Char('A') => {
                        let all = self.dl.picked.iter().all(|p| *p);
                        self.dl.picked.iter_mut().for_each(|p| *p = !all);
                    }
                    KeyCode::Enter => {
                        let files: Vec<Item> = self
                            .dl
                            .items
                            .iter()
                            .zip(&self.dl.picked)
                            .filter(|(_, p)| **p)
                            .map(|(i, _)| i.clone())
                            .collect();
                        if files.is_empty() {
                            self.notify(tr("no_files"), Tone::Warn);
                        } else {
                            self.start_download(dedupe(files));
                        }
                    }
                    KeyCode::Esc => self.dl.stage = Stage::Form,
                    _ => return false,
                }
                true
            }
            Stage::Running => match k.code {
                KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => {
                    self.dl.cancel_all();
                    true
                }
                _ => true,
            },
            Stage::Done => {
                let n = self.dl.failed.len();
                if nav(&k, &mut self.dl.failed_table, n) {
                    return true;
                }
                match k.code {
                    KeyCode::Char('r') | KeyCode::Char('R') if n > 0 => {
                        let files = self.dl.failed.iter().map(|(i, _)| i.clone()).collect();
                        self.start_download(files);
                        true
                    }
                    KeyCode::Enter => {
                        self.dl.stage = Stage::Form;
                        self.dl.field = 0;
                        self.dl.links.clear();
                        true
                    }
                    KeyCode::Esc => {
                        self.dl.stage = Stage::Form;
                        false
                    }
                    _ => false,
                }
            }
        }
    }

    fn start_analyze(&mut self) {
        if self.busy.is_some() {
            return;
        }
        let urls = split_links(&self.dl.links.value);
        if urls.is_empty() {
            self.notify(tr("link_invalid"), Tone::Err);
            self.dl.field = 0;
            return;
        }
        config::load();
        let (api, pwd) = (self.api.clone(), self.dl.pwd.value.clone());
        self.spawn(Some(tr("tui_analyzing")), async move {
            let (mut links, mut failed) = (Vec::new(), Vec::new());
            for url in urls {
                match get_tree_and_prepare(&api, &url, &pwd).await {
                    Ok(Some(p)) => links.push(p),
                    Ok(None) => failed.push(url),
                    Err(e) => {
                        log::error!("Phân tích link thất bại: {url}: {e}");
                        failed.push(url);
                    }
                }
            }
            Msg::Analyzed { links, failed }
        });
    }

    pub(super) fn on_analyzed(&mut self, links: Vec<Prepared>, failed: Vec<String>) {
        self.dl.failed_links = failed;
        if links.is_empty() {
            let why = self.api.last_error();
            let msg = if why.is_empty() { tr("no_files") } else { format!("{} ({why})", tr("no_files")) };
            self.notify(msg, Tone::Err);
            return;
        }
        self.dl.items = links
            .iter()
            .enumerate()
            .flat_map(|(i, l)| {
                collect_files(&l.tree).into_iter().map(move |f| Item {
                    file: f,
                    share_id: l.share_id.clone(),
                    pass_token: l.pass_token.clone(),
                    link_idx: i,
                })
            })
            .collect();
        if self.dl.items.is_empty() {
            self.notify(tr("no_files"), Tone::Err);
            return;
        }
        self.dl.link_count = links.len();
        self.dl.picked = vec![true; self.dl.items.len()];
        self.dl.table.select(Some(0));
        self.dl.stage = Stage::Select;
        self.focus_content = true;
    }

    fn start_download(&mut self, mut files: Vec<Item>) {
        files.sort_by(|a, b| a.file.name.cmp(&b.file.name));
        let total: u64 = files.iter().map(|f| f.file.size).sum();
        let d = Arc::new(Downloader::new(self.api.clone(), files.len(), total));
        {
            let mut p = d.progress.lock().unwrap();
            for (i, f) in files.iter().enumerate() {
                let id = i as u32 + 1;
                p.insert(id, Progress { id, name: f.file.name.clone(), status: "Waiting".into(), ..Default::default() });
            }
        }
        log::info!("Bắt đầu tải {} file", files.len());
        self.dl.run_files = files.clone();
        self.dl.downloader = Some(d.clone());
        self.dl.user_cancelled = false;
        self.dl.stage = Stage::Running;
        let main_api = self.api.clone();
        self.spawn(None, async move {
            pool::reload_pool().await;
            let apis = {
                let a = pool::get_pool().all_apis();
                if a.is_empty() { vec![main_api] } else { a }
            };
            // +1: một file chuẩn bị sẵn (chép lên cloud, lấy link) trong lúc các file khác đang tải
            let sem = Arc::new(tokio::sync::Semaphore::new(config::get().max_workers.max(1) as usize + 1));
            let tasks: Vec<_> = files
                .into_iter()
                .enumerate()
                .map(|(i, item)| {
                    let (d, sem, api) = (d.clone(), sem.clone(), apis[i % apis.len()].clone());
                    tokio::spawn(async move {
                        let _p = sem.acquire_owned().await;
                        d.download_single_file(&item, i as u32 + 1, Some(api)).await
                    })
                })
                .collect();
            for t in tasks {
                if let Err(e) = t.await {
                    log::error!("Tác vụ tải bị lỗi: {e}");
                }
            }
            d.wait_background().await;
            Msg::DownloadFinished
        });
    }

    pub(super) fn on_download_finished(&mut self) {
        let Some(d) = &self.dl.downloader else { return };
        let progress = d.progress.lock().unwrap().clone();
        let status_of = |i: usize| progress.get(&(i as u32 + 1)).map(|p| p.status.clone()).unwrap_or_default();
        self.dl.done_count = (0..self.dl.run_files.len()).filter(|i| is_good(&status_of(*i))).count();
        self.dl.failed = self
            .dl
            .run_files
            .iter()
            .enumerate()
            .filter(|(i, _)| !is_good(&status_of(*i)))
            .map(|(i, f)| (f.clone(), status_of(i)))
            .collect();
        self.dl.failed_table.select(Some(0));
        self.dl.stage = Stage::Done;
        if self.dl.user_cancelled {
            self.notify(tr("dl_cancel_by_user"), Tone::Warn);
        } else if self.dl.failed.is_empty() {
            self.notify(tr("dl_complete"), Tone::Ok);
        } else {
            self.notify(trf("dl_retry_q", &[("n", &self.dl.failed.len())]), Tone::Warn);
        }
        if progress.values().any(|p| p.status == "Disk Full") {
            self.notify(tr("err_disk_full"), Tone::Err);
        }
    }

    // -----------------------------------------------------------------------
    pub(super) fn draw_download(&mut self, f: &mut Frame, area: Rect) {
        match self.dl.stage {
            Stage::Form => self.draw_form(f, area),
            Stage::Select => self.draw_select(f, area),
            Stage::Running => self.draw_running(f, area),
            Stage::Done => self.draw_done(f, area),
        }
    }

    fn draw_form(&self, f: &mut Frame, area: Rect) {
        let focus = self.focus_content && self.popup.is_none();
        let [intro, links, pwd, btn, rest] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(2),
            Constraint::Min(0),
        ])
        .areas(area);
        f.render_widget(
            Paragraph::new(Line::styled(tr("tui_dl_intro"), Style::new().fg(Color::DarkGray))).wrap(Wrap { trim: true }),
            Rect { y: intro.y + 1, height: intro.height - 1, ..intro },
        );
        self.dl.links.render(f, links, &tr("input_link"), focus && self.dl.field == 0);
        self.dl.pwd.render(f, pwd, &tr("input_pwd"), focus && self.dl.field == 1);
        let style = if focus && self.dl.field == 2 {
            Style::new().bg(Color::Green).fg(Color::Black).bold()
        } else {
            Style::new().fg(Color::Green).bold()
        };
        f.render_widget(Paragraph::new(Span::styled(format!("  ▶ {}  ", tr("tui_analyze")), style)), btn.inner(Margin::new(0, 0)));
        let mut lines: Vec<Line> = Vec::new();
        for u in &self.dl.failed_links {
            lines.push(Line::styled(format!("{} {u}", tr("dl_load_fail")), Style::new().fg(Color::Red)));
        }
        if !lines.is_empty() {
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rest);
        }
    }

    fn draw_select(&mut self, f: &mut Frame, area: Rect) {
        let [head, body] = Layout::vertical([Constraint::Length(3), Constraint::Min(3)]).areas(area);
        let total: u64 = self.dl.items.iter().map(|i| i.file.size).sum();
        let (n_pick, size_pick) = self
            .dl
            .items
            .iter()
            .zip(&self.dl.picked)
            .filter(|(_, p)| **p)
            .fold((0usize, 0u64), |(n, s), (i, _)| (n + 1, s + i.file.size));
        let lines = vec![
            Line::from(vec![
                Span::styled(format!("{}: {}", tr("links_ok"), self.dl.link_count), Style::new().fg(ACCENT).bold()),
                Span::raw("  │  "),
                Span::raw(format!("{}: ", tr("total_files"))),
                Span::styled(self.dl.items.len().to_string(), Style::new().fg(ACCENT).bold()),
                Span::raw("  │  "),
                Span::raw(format!("{}: ", tr("total_size"))),
                Span::styled(format_size(total as f64), Style::new().fg(ACCENT).bold()),
            ]),
            Line::styled(
                trf("tui_selected", &[("n", &n_pick), ("size", &format_size(size_pick as f64))]),
                Style::new().fg(Color::Green).bold(),
            ),
        ];
        f.render_widget(Paragraph::new(lines), head);
        let rows: Vec<Row> = self
            .dl
            .items
            .iter()
            .zip(&self.dl.picked)
            .enumerate()
            .map(|(i, (it, p))| {
                let mark = if *p { Span::styled("[✓]", Style::new().fg(Color::Green).bold()) } else { Span::styled("[ ]", Style::new().fg(Color::DarkGray)) };
                let path = if it.file.path.is_empty() { it.file.name.clone() } else { it.file.path.clone() };
                let style = if *p { Style::new() } else { Style::new().fg(Color::DarkGray) };
                Row::new(vec![
                    Cell::from(mark),
                    Cell::from((i + 1).to_string()).style(Style::new().fg(ACCENT)),
                    Cell::from(format!("L{}", it.link_idx + 1)).style(Style::new().fg(Color::DarkGray)),
                    Cell::from(path).style(style),
                    Cell::from(Line::from(format_size(it.file.size as f64)).alignment(Alignment::Right)).style(Style::new().fg(Color::Green)),
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [Constraint::Length(3), Constraint::Length(5), Constraint::Length(4), Constraint::Fill(1), Constraint::Length(11)],
        )
        .header(Row::new(vec!["", "ID", "Link", "File", "Size"]).style(Style::new().fg(ACCENT).bold()))
        .row_highlight_style(Style::new().bg(Color::DarkGray))
        .highlight_symbol("▶ ")
        .block(Block::bordered().border_type(BorderType::Rounded).title(format!(" {} ", tr("file_list"))).border_style(Style::new().fg(Color::DarkGray)));
        f.render_stateful_widget(table, body, &mut self.dl.table);
    }

    fn draw_running(&self, f: &mut Frame, area: Rect) {
        let Some(d) = &self.dl.downloader else { return };
        let all: Vec<Progress> = d.progress.lock().unwrap().values().cloned().collect();
        let count = |pred: &dyn Fn(&Progress) -> bool| all.iter().filter(|p| pred(p)).count();
        let done = count(&|p| p.status == DONE_STATUS);
        let skipped = count(&|p| p.status == SKIP_STATUS);
        let cancelled = count(&|p| p.status == "Cancelled");
        let failed = count(&|p| is_fail(&p.status));
        let mut active: Vec<&Progress> = all
            .iter()
            .filter(|p| !is_good(&p.status) && p.status != "Cancelled" && p.status != "Waiting")
            .collect();
        active.sort_by_key(|p| p.id);
        let speed: f64 = active.iter().filter(|p| p.status.contains("DL") || p.status.contains("Resuming")).map(|p| p.speed).sum();
        let downloaded: u64 = all.iter().map(|p| p.done_bytes).sum();
        let remaining = d.total_size.saturating_sub(downloaded) as f64;
        let eta = if speed > 0.0 { format_time(remaining / speed) } else { "--:--".into() };
        let queue = d.total_files.saturating_sub(done + skipped + cancelled + failed);

        let [stats, gauge, table_area] =
            Layout::vertical([Constraint::Length(3), Constraint::Length(2), Constraint::Min(3)]).areas(area);
        let mut l1 = vec![Span::styled(
            trf("tui_dl_stats", &[("q", &queue), ("d", &done), ("s", &skipped), ("f", &failed)]),
            Style::new().bold(),
        )];
        if cancelled > 0 {
            l1.push(Span::styled(format!("  · Cancel {cancelled}"), Style::new().fg(Color::Red)));
        }
        let l2 = Line::from(vec![
            Span::styled(format!("⚡ {}/s", format_size(speed)), Style::new().fg(Color::Green).bold()),
            Span::raw("   "),
            Span::styled(format!("⏱ ETA {eta}"), Style::new().fg(Color::Yellow)),
        ]);
        let l3 = if d.cancelled() {
            Line::styled(tr("dl_cancelling"), Style::new().fg(Color::Red).bold())
        } else {
            Line::raw("")
        };
        f.render_widget(Paragraph::new(vec![Line::from(l1), l2, l3]), stats);
        let ratio = if d.total_size > 0 { (downloaded as f64 / d.total_size as f64).clamp(0.0, 1.0) } else { 0.0 };
        f.render_widget(
            Gauge::default()
                .gauge_style(Style::new().fg(Color::Green).bg(Color::Black))
                .ratio(ratio)
                .label(format!(
                    "{} {:.0}% · {} / {}",
                    tr("tui_waiting_overall"),
                    ratio * 100.0,
                    format_size(downloaded as f64),
                    format_size(d.total_size as f64)
                )),
            Rect { height: 1, ..gauge },
        );
        let rows: Vec<Row> = active
            .iter()
            .map(|p| {
                let pct = p.percent.min(100.0);
                let bad = is_fail(&p.status) || p.status == "Cancelling...";
                let color = if bad { Color::Red } else if pct >= 100.0 { Color::Green } else { ACCENT };
                let st = if bad { Style::new().fg(Color::Red).bold() } else { Style::new().fg(ACCENT) };
                Row::new(vec![
                    Cell::from(p.id.to_string()),
                    Cell::from(p.name.clone()),
                    Cell::from(Line::from(bar(pct, color))),
                    Cell::from(Line::from(format!("{}/s", format_size(p.speed))).alignment(Alignment::Right)),
                    Cell::from(Line::from(format_time(p.eta)).alignment(Alignment::Right)),
                    Cell::from(p.status.clone()).style(st),
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [
                Constraint::Length(4),
                Constraint::Fill(1),
                Constraint::Length(25),
                Constraint::Length(12),
                Constraint::Length(9),
                Constraint::Length(16),
            ],
        )
        .header(Row::new(vec!["ID", "File", "Progress", "Speed", "ETA", "Status"]).style(Style::new().fg(ACCENT).bold()))
        .block(Block::bordered().border_type(BorderType::Rounded).title(format!(" {} ", tr("global_stats"))).border_style(Style::new().fg(Color::DarkGray)));
        f.render_widget(table, table_area);
    }

    fn draw_done(&mut self, f: &mut Frame, area: Rect) {
        let (title, col) = if self.dl.user_cancelled {
            (tr("dl_cancel_by_user"), Color::Red)
        } else {
            (tr("dl_complete"), Color::Green)
        };
        let lines = vec![
            Line::styled(title, Style::new().fg(col).bold()),
            Line::raw(""),
            Line::styled(format!("✓ {}: {}", tr("dl_success"), self.dl.done_count), Style::new().fg(Color::Green)),
            Line::styled(format!("✖ {}: {}", tr("dl_failed"), self.dl.failed.len()), Style::new().fg(Color::Red)),
            Line::styled(
                format!("📁 {}", config::get().download_dir().display()),
                Style::new().fg(Color::DarkGray),
            ),
        ];
        let [head, body] = Layout::vertical([Constraint::Length(6), Constraint::Min(0)]).areas(area);
        f.render_widget(Paragraph::new(lines), head);
        if self.dl.failed.is_empty() {
            return;
        }
        let rows: Vec<Row> = self
            .dl
            .failed
            .iter()
            .map(|(i, s)| Row::new(vec![Cell::from(i.file.name.clone()), Cell::from(s.clone()).style(Style::new().fg(Color::Red))]))
            .collect();
        let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(16)])
            .row_highlight_style(Style::new().bg(Color::DarkGray))
            .block(Block::bordered().border_type(BorderType::Rounded).title(format!(" {} ", tr("tui_failed_files"))).border_style(Style::new().fg(Color::Red)));
        f.render_stateful_widget(table, body, &mut self.dl.failed_table);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pikpak::api::FileNode;

    #[test]
    fn links_split_and_dedupe() {
        assert_eq!(split_links("a, b\nc a  "), vec!["a", "b", "c"]);
        assert!(split_links("  ").is_empty());
    }

    fn item(share: &str, id: &str, path: &str) -> Item {
        let name = path.rsplit('/').next().unwrap().to_string();
        Item {
            file: FileNode { name, id: id.into(), path: path.into(), size: 1 },
            share_id: share.into(),
            pass_token: String::new(),
            link_idx: 0,
        }
    }

    #[test]
    fn dedupe_drops_same_file_and_splits_same_path() {
        let out = dedupe(vec![item("s1", "a", "Dir/A.mp4"), item("s1", "a", "Dir/A.mp4"), item("s2", "b", "dir/a.mp4")]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].file.path, "s2/dir/a.mp4");
    }
}
