//! Tải file từ link share: lưu vào cloud (premium) rồi tải đa luồng, hoặc tải trực tiếp.
pub mod dashboard;
pub mod paths;
pub mod segmented;

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderValue, RANGE};

use crate::config::{self, tr};
use crate::pikpak::api::{build_tree, FileNode, PikPakApi, Tree};
use crate::pikpak::{gc, pool};
use dashboard::{is_fail, DONE_STATUS, SKIP_STATUS};
use paths::{safe_name, safe_rel_dir};
use segmented::{Ctx, FreshUrls, SegError};

/// Lưu vào nhiều account để cộng dồn băng thông (PikPak giới hạn ~11 MB/s mỗi account)
const STRIPE_MIN_SIZE: u64 = 200 * 1024 * 1024;
/// Mỗi account cộng thêm ~11 MB/s cho file lớn; giới hạn để không chiếm hết dung lượng cloud
const MAX_STRIPE_ACCOUNTS: usize = 8;
const AUTO_CONN: [(u64, usize); 4] = [
    (2 * 1024 * 1024 * 1024, 32),
    (1024 * 1024 * 1024, 24),
    (500 * 1024 * 1024, 16),
    (50 * 1024 * 1024, 8),
];
const HEAVY_EXTS: [&str; 13] = [
    ".mp4", ".mkv", ".avi", ".mov", ".wmv", ".flv", ".webm", ".ts", ".iso", ".m4v", ".rar", ".zip", ".7z",
];

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub id: u32,
    pub name: String,
    pub percent: f64,
    pub speed: f64,
    pub status: String,
    pub done_bytes: u64,
    pub eta: f64,
}

/// Một file cần tải, kèm link share chứa nó.
#[derive(Clone, Debug)]
pub struct Item {
    pub file: FileNode,
    pub share_id: String,
    pub pass_token: String,
    pub link_idx: usize,
}

pub struct Prepared {
    pub tree: Tree,
    pub share_id: String,
    pub pass_token: String,
}

pub fn format_size(mut size: f64) -> String {
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if size < 1024.0 {
            return format!("{size:.2} {unit}");
        }
        size /= 1024.0;
    }
    format!("{size:.2} PB")
}

pub fn format_time(seconds: f64) -> String {
    if !(0.0..=86400.0 * 3.0).contains(&seconds) {
        return "--:--".into();
    }
    let s = seconds as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Khóa sắp xếp tự nhiên: "ep2" < "ep10".
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    static DIGITS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\d+").unwrap());
    fn parts(s: &str) -> Vec<(bool, String)> {
        let mut out = Vec::new();
        let mut last = 0;
        for m in DIGITS.find_iter(s) {
            out.push((false, s[last..m.start()].to_lowercase()));
            out.push((true, m.as_str().trim_start_matches('0').to_string()));
            last = m.end();
        }
        out.push((false, s[last..].to_lowercase()));
        out
    }
    let (pa, pb) = (parts(a), parts(b));
    for (x, y) in pa.iter().zip(pb.iter()) {
        let o = if x.0 {
            // So số theo độ dài rồi theo chữ: không tràn số với chuỗi số rất dài
            x.1.len().cmp(&y.1.len()).then_with(|| x.1.cmp(&y.1))
        } else {
            x.1.cmp(&y.1)
        };
        if o.is_ne() {
            return o;
        }
    }
    pa.len().cmp(&pb.len())
}

fn sort_tree(t: &mut Tree) {
    t.files.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    t.folders.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    for f in &mut t.folders {
        sort_tree(&mut f.tree);
    }
}

/// Mọi file trong cây: thư mục trước (đệ quy), rồi tới file.
pub fn collect_files(t: &Tree) -> Vec<FileNode> {
    let mut out = Vec::new();
    for f in &t.folders {
        out.extend(collect_files(&f.tree));
    }
    out.extend(t.files.iter().cloned());
    out
}

fn resolve_conn(size: u64) -> usize {
    let cfg = config::get().concurrent_threads.max(1) as usize;
    AUTO_CONN.iter().find(|(t, _)| size >= *t).map(|(_, a)| cfg.max(*a)).unwrap_or(cfg.max(2))
}

fn base_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";
    h.insert("User-Agent", HeaderValue::from_static(ua));
    h.insert("Referer", HeaderValue::from_static("https://mypikpak.com/"));
    h.insert("Accept", HeaderValue::from_static("*/*"));
    h.insert("Accept-Encoding", HeaderValue::from_static("identity"));
    h.insert("Connection", HeaderValue::from_static("keep-alive"));
    h
}

fn key_of(a: &Arc<PikPakApi>) -> usize {
    Arc::as_ptr(a) as usize
}

pub fn is_storage_full(error: &str) -> bool {
    let e = error.to_lowercase();
    if e.contains("space_not_enough") {
        return true;
    }
    ["space", "storage"].iter().any(|w| e.contains(w)) && ["enough", "full", "insufficient"].iter().any(|k| e.contains(k))
}

/// Phân tích link share thành cây thư mục đã sắp xếp.
pub async fn get_tree_and_prepare(api: &PikPakApi, url: &str, password: &str) -> Result<Option<Prepared>, String> {
    static SHARE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"/s/([A-Za-z0-9_-]+)").unwrap());
    let Some(m) = SHARE.captures(url) else { return Ok(None) };
    let share_id = m[1].to_string();
    if !api.ensure_token().await {
        return Ok(None);
    }
    let (files, pass_token) = api.get_share_info(&share_id, password).await?;
    if files.is_empty() {
        return Ok(None);
    }
    let mut tree = build_tree(api, files, String::new(), &share_id, &pass_token).await?;
    sort_tree(&mut tree);
    Ok(Some(Prepared { tree, share_id, pass_token }))
}

/// Trạng thái một lượt tải (tạo mới cho mỗi lượt).
pub struct Downloader {
    pub main_api: Arc<PikPakApi>,
    pub progress: Arc<Mutex<BTreeMap<u32, Progress>>>,
    pub cancel: Arc<AtomicBool>,
    pub total_files: usize,
    pub total_size: u64,
    bg_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    full_accounts: Mutex<HashSet<usize>>,
    active_cloud_ids: Mutex<HashSet<String>>,
    gc_done: tokio::sync::Mutex<bool>,
    /// Số file được tải cùng lúc. Nơi gọi cho chạy thêm 1 file để file đó chép lên cloud
    /// và lấy link sẵn trong lúc chờ, hết khoảng trống giữa hai file.
    dl_slots: tokio::sync::Semaphore,
}

impl Downloader {
    pub fn new(main_api: Arc<PikPakApi>, total_files: usize, total_size: u64) -> Self {
        Downloader {
            main_api,
            progress: Default::default(),
            cancel: Default::default(),
            total_files,
            total_size,
            bg_tasks: Default::default(),
            full_accounts: Default::default(),
            active_cloud_ids: Default::default(),
            gc_done: tokio::sync::Mutex::new(false),
            dl_slots: tokio::sync::Semaphore::new(config::get().max_workers.max(1) as usize),
        }
    }

    /// Chờ tới lượt tải (file đã chuẩn bị xong link). None nếu bị hủy trong lúc chờ.
    async fn wait_slot(&self, thread_id: u32) -> Option<tokio::sync::SemaphorePermit<'_>> {
        if let Ok(p) = self.dl_slots.try_acquire() {
            return Some(p);
        }
        self.update(thread_id, |p| p.status = "Ready".into());
        loop {
            if self.cancelled() {
                return None;
            }
            if let Ok(Ok(p)) = tokio::time::timeout(Duration::from_millis(300), self.dl_slots.acquire()).await {
                return Some(p);
            }
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn is_full(&self, a: &Arc<PikPakApi>) -> bool {
        self.full_accounts.lock().unwrap().contains(&key_of(a))
    }

    fn update(&self, id: u32, f: impl FnOnce(&mut Progress)) {
        if let Some(p) = self.progress.lock().unwrap().get_mut(&id) {
            f(p);
        }
    }

    /// Đợi các lệnh xóa file tạm trên cloud chạy nền.
    pub async fn wait_background(&self) {
        let tasks: Vec<_> = std::mem::take(&mut *self.bg_tasks.lock().unwrap());
        futures::future::join_all(tasks).await;
    }

    fn bg_delete(&self, api: Arc<PikPakApi>, file_id: String) {
        let t = tokio::spawn(async move {
            for _ in 0..3 {
                if let Ok(true) = tokio::time::timeout(Duration::from_secs(10), api.delete_file(&file_id)).await {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        self.bg_tasks.lock().unwrap().push(t);
    }

    // ------------------------------------------------------------------
    // Lưu vào cloud có chuyển account khi đầy
    // ------------------------------------------------------------------
    async fn run_cloud_gc(&self, apis: &[Arc<PikPakApi>]) -> bool {
        // Chỉ chạy 1 lần cho mỗi lượt tải, bỏ qua các file đang được task khác sử dụng
        let mut done = self.gc_done.lock().await;
        if *done {
            return false;
        }
        *done = true;
        log::info!("Tất cả account đầy dung lượng — chạy Cloud GC để giải phóng file rác...");
        let exclude = self.active_cloud_ids.lock().unwrap().clone();
        let mut freed = 0;
        for (i, a) in apis.iter().enumerate() {
            freed += gc::clean_account(a, &format!("#{}", i + 1), &exclude).await;
        }
        if freed > 0 {
            self.full_accounts.lock().unwrap().clear();
            log::info!("Cloud GC giải phóng {freed} file. Thử restore lại...");
            return true;
        }
        log::warn!("Cloud GC không tìm thấy file rác nào để giải phóng.");
        false
    }

    /// Lưu file vào account đầu tiên còn chỗ. Trả (file_id, account, file có phải do tool tạo).
    pub async fn restore_with_failover(
        &self,
        apis: &[Arc<PikPakApi>],
        name: &str,
        size: u64,
        share_id: &str,
        src_id: &str,
        pass_token: &str,
    ) -> Option<(String, Arc<PikPakApi>, bool)> {
        for round in 0..2 {
            let mut full_seen = false;
            for (idx, a) in apis.iter().enumerate() {
                if self.cancelled() {
                    return None;
                }
                if self.is_full(a) {
                    full_seen = true;
                    continue;
                }
                let label = format!("#{}", idx + 1);
                if !a.ensure_token().await {
                    log::warn!("Account {label}: xác thực thất bại, bỏ qua.");
                    continue;
                }
                // Xóa bản kẹt do tool tạo từ lần chạy trước (nếu có) để giải phóng chỗ.
                // File trùng tên mà KHÔNG do tool tạo là file của người dùng: giữ nguyên.
                let mut preexisting = None;
                if let Some(stale) = a.wait_for_file(name, 1, Some(size)).await {
                    if !self.active_cloud_ids.lock().unwrap().contains(&stale) {
                        if a.is_temp_file(&stale) {
                            let _ = tokio::time::timeout(Duration::from_secs(10), a.delete_file(&stale)).await;
                        } else {
                            preexisting = Some(stale);
                        }
                    }
                }
                let error = match a.restore_and_poll(share_id, src_id, pass_token).await {
                    Ok(fid) => {
                        log::info!("Đã lưu '{name}' vào Account {label}. Tiến hành lấy link tải.");
                        return Some((fid, a.clone(), true));
                    }
                    Err(e) => e,
                };
                if is_storage_full(&error) {
                    self.full_accounts.lock().unwrap().insert(key_of(a));
                    full_seen = true;
                    log::warn!("Account {label} đã đầy dung lượng. Chuyển sang account tiếp theo... ({error})");
                    continue;
                }
                if let Some(fid) = a.wait_for_file(name, 8, Some(size)).await {
                    let owned = Some(&fid) != preexisting.as_ref();
                    if owned {
                        a.track_temp_file(&fid);
                    }
                    log::info!("Restore báo lỗi nhưng tìm thấy file trên Account {label} (file của tool: {owned}).");
                    return Some((fid, a.clone(), owned));
                }
                log::warn!("Account {label} lưu thất bại: {error}. Đang thử account khác...");
            }
            if !full_seen || round == 1 || !self.run_cloud_gc(apis).await {
                return None;
            }
        }
        None
    }

    /// Lưu thêm bản sao vào các account khác để tải song song từ nhiều account.
    async fn restore_replicas(
        &self,
        apis: &[Arc<PikPakApi>],
        primary: &Arc<PikPakApi>,
        share_id: &str,
        src_id: &str,
        pass_token: &str,
    ) -> Vec<(Arc<PikPakApi>, String)> {
        let candidates: Vec<_> = apis
            .iter()
            .filter(|a| !Arc::ptr_eq(a, primary) && !self.is_full(a))
            .take(MAX_STRIPE_ACCOUNTS - 1)
            .cloned()
            .collect();
        let jobs = candidates.into_iter().map(|a| async move {
            if !a.ensure_token().await {
                return None;
            }
            match a.restore_and_poll(share_id, src_id, pass_token).await {
                Ok(fid) => Some((a, fid)),
                Err(e) => {
                    if is_storage_full(&e) {
                        self.full_accounts.lock().unwrap().insert(key_of(&a));
                    }
                    None
                }
            }
        });
        futures::future::join_all(jobs).await.into_iter().flatten().collect()
    }

    // ------------------------------------------------------------------
    // Tải một file
    // ------------------------------------------------------------------
    pub async fn download_single_file(&self, item: &Item, thread_id: u32, api: Option<Arc<PikPakApi>>) -> bool {
        if self.cancelled() {
            self.update(thread_id, |p| {
                if p.status != "Waiting" {
                    p.status = "Cancelled".into();
                }
            });
            return false;
        }
        let name = item.file.name.clone();
        let total = item.file.size;
        let cfg = config::get();
        let lower = name.to_lowercase();
        let use_premium = HEAVY_EXTS.iter().any(|e| lower.ends_with(e)) || cfg.force_premium_mode;
        log::info!(
            "Bắt đầu tiến trình tải file: '{name}' | Dung lượng: {} | Tải Premium: {use_premium}",
            format_size(total as f64)
        );
        self.progress.lock().unwrap().insert(
            thread_id,
            Progress { id: thread_id, name: name.clone(), status: "Init...".into(), ..Default::default() },
        );
        let pool = pool::get_pool();
        let api = api.or_else(|| pool.acquire()).unwrap_or_else(|| self.main_api.clone());

        let save_dir = cfg.download_dir().join(safe_rel_dir(&item.file.path));
        if let Err(e) = std::fs::create_dir_all(&save_dir) {
            log::error!("Không tạo được thư mục {}: {e}", save_dir.display());
            self.update(thread_id, |p| p.status = "Disk Error".into());
            return false;
        }
        // `name` giữ nguyên để so khớp file trên cloud, còn tên file local thì làm sạch
        let file_path = save_dir.join(safe_name(&name));
        let temp = save_dir.join(format!(".{}.tmp", safe_name(&name)));
        let ckpt = segmented::ckpt_path(&temp);

        let ctx = Ctx {
            client: crate::net::dl_client(),
            cancel: self.cancel.clone(),
            progress: self.progress.clone(),
            thread_id,
        };
        let t_start = Instant::now();
        let set_status = |s: &str| {
            ctx.set_status(s);
            if is_fail(s) {
                log::error!("Tải thất bại '{name}': {s}");
            } else if s == "Cancelled" {
                log::info!("Đã hủy '{name}'");
            }
        };
        // Chỉ xóa file tạm; file thật (nếu có) chỉ bị thay khi tải xong thành công
        let clean_local = || {
            let _ = std::fs::remove_file(&temp);
            let _ = std::fs::remove_file(&ckpt);
        };
        let cancel_cleanup = || {
            clean_local();
            set_status("Cancelled");
        };
        let finish = |status: &str| {
            self.update(thread_id, |p| {
                p.percent = 100.0;
                p.speed = 0.0;
                p.status = status.into();
                p.done_bytes = total;
                p.eta = 0.0;
            });
        };
        let mark_done = || {
            let took = t_start.elapsed().as_secs_f64().max(0.001);
            log::info!(
                "Hoàn tất '{name}' ({}) trong {took:.0}s | TB {}/s",
                format_size(total as f64),
                format_size(total as f64 / took)
            );
            finish(DONE_STATUS);
        };
        // Đổi file tạm thành file thật (ghi đè file cũ nếu có)
        let promote = || -> bool {
            if temp.exists() {
                if let Err(e) = std::fs::rename(&temp, &file_path) {
                    log::error!("Không đổi tên được file tạm '{name}': {e}");
                    return false;
                }
            }
            let _ = std::fs::remove_file(&ckpt);
            true
        };
        let disk_full = || {
            log::error!("Ổ cứng đầy, dừng tải");
            set_status("Disk Full");
            self.cancel.store(true, Ordering::SeqCst);
        };
        let same_size = |p: &Path| std::fs::metadata(p).map(|m| m.len() == total).unwrap_or(false);

        if use_premium {
            if same_size(&file_path) {
                log::info!("Bỏ qua '{name}': đã có file cùng dung lượng");
                finish(SKIP_STATUS);
                return true;
            }
            // Xoay thứ tự để file này bắt đầu từ account được gán, tránh dồn vào account #1
            let mut apis = pool.all_apis();
            match apis.iter().position(|a| Arc::ptr_eq(a, &api)) {
                Some(k) => apis.rotate_left(k),
                None => apis.insert(0, api.clone()),
            }
            if apis.len() > 1 {
                set_status(&format!("Init [{} acc]...", apis.len()));
            }
            let mut replicas: Vec<(Arc<PikPakApi>, String)> = Vec::new();
            // Chỉ xóa sau khi tải những file do tool tạo ra (không xóa file của người dùng)
            let mut cleanup: Vec<(Arc<PikPakApi>, String)> = Vec::new();
            let mut was_cancelled = false;

            let result = async {
                if self.cancelled() {
                    was_cancelled = true;
                    cancel_cleanup();
                    return false;
                }
                set_status(&tr("status_restore"));
                let restored = self
                    .restore_with_failover(&apis, &name, total, &item.share_id, &item.file.id, &item.pass_token)
                    .await;
                let Some((fid, active, owned)) = restored else {
                    if self.cancelled() {
                        was_cancelled = true;
                        cancel_cleanup();
                    } else {
                        set_status("Restore Fail");
                    }
                    return false;
                };
                self.active_cloud_ids.lock().unwrap().insert(fid.clone());
                replicas.push((active.clone(), fid.clone()));
                if owned {
                    cleanup.push((active.clone(), fid.clone()));
                }
                // File lớn: nhân bản sang các account rảnh để cộng dồn băng thông
                if total >= STRIPE_MIN_SIZE && apis.len() > 1 {
                    let extra = self
                        .restore_replicas(&apis, &active, &item.share_id, &item.file.id, &item.pass_token)
                        .await;
                    for (_, f) in &extra {
                        self.active_cloud_ids.lock().unwrap().insert(f.clone());
                    }
                    replicas.extend(extra.iter().cloned());
                    cleanup.extend(extra);
                }
                if self.cancelled() {
                    was_cancelled = true;
                    cancel_cleanup();
                    return false;
                }
                set_status(&tr("status_getlink"));
                let mut url_replicas = Vec::new();
                let mut urls = Vec::new();
                for (a, f) in &replicas {
                    let attempts = if Arc::ptr_eq(a, &active) { 8 } else { 3 };
                    if let Some(u) = a.get_user_file_url(f, attempts).await {
                        url_replicas.push((a.clone(), f.clone()));
                        urls.push(u);
                    }
                }
                if urls.is_empty() {
                    set_status("No Link");
                    return false;
                }
                if self.cancelled() {
                    was_cancelled = true;
                    cancel_cleanup();
                    return false;
                }
                let Some(_slot) = self.wait_slot(thread_id).await else {
                    was_cancelled = true;
                    cancel_cleanup();
                    return false;
                };
                let num_conn = resolve_conn(total);
                set_status(&format!("DL x{num_conn}conn"));
                log::info!("[{name}] Tải bằng {} account × {num_conn} luồng.", urls.len());
                let url_replicas = Arc::new(url_replicas);
                let fresh: FreshUrls = Arc::new(move || {
                    let reps = url_replicas.clone();
                    Box::pin(async move {
                        let mut out = Vec::new();
                        for (a, f) in reps.iter() {
                            a.ensure_token().await;
                            out.push(a.get_user_file_url(f, 2).await);
                        }
                        out
                    })
                });
                let ok = match segmented::multi_conn_download(&ctx, urls, base_headers(), &temp, total, num_conn, fresh).await {
                    Ok(ok) => ok,
                    Err(SegError::DiskFull) => {
                        disk_full();
                        was_cancelled = true;
                        false
                    }
                    Err(SegError::RangeNotSupported(_)) => false,
                };
                if self.cancelled() {
                    was_cancelled = true;
                    cancel_cleanup();
                    return false;
                }
                if ok && promote() {
                    mark_done();
                    true
                } else {
                    set_status("Failed");
                    clean_local();
                    false
                }
            }
            .await;

            for (_, f) in &replicas {
                self.active_cloud_ids.lock().unwrap().remove(f);
            }
            for (a, f) in cleanup {
                self.bg_delete(a, f);
            }
            if was_cancelled {
                set_status("Cancelled");
            }
            return result;
        }

        // ------------------------------------------------------------------
        // Tải trực tiếp từ share (không lưu vào cloud)
        // ------------------------------------------------------------------
        if self.cancelled() {
            cancel_cleanup();
            return false;
        }
        if !api.ensure_token().await {
            set_status("Auth Fail");
            return false;
        }
        let Some(download_url) = api.get_download_url(&item.share_id, &item.file.id, &item.pass_token).await else {
            set_status("No URL");
            return false;
        };
        if same_size(&file_path) {
            log::info!("Bỏ qua '{name}': đã có file cùng dung lượng");
            self.update(thread_id, |p| {
                p.percent = 100.0;
                p.status = SKIP_STATUS.into();
            });
            return true;
        }
        let Some(_slot) = self.wait_slot(thread_id).await else {
            cancel_cleanup();
            return false;
        };
        // Không hỏi trước bằng HEAD: server không hỗ trợ Range sẽ bị phát hiện ngay ở
        // phản hồi đầu tiên và chuyển sang tải 1 luồng
        if total > 1024 * 1024 {
            let num_conn = resolve_conn(total);
            set_status(&format!("DL x{num_conn}conn"));
            let (a2, share, fid, pt, url0) = (
                api.clone(),
                item.share_id.clone(),
                item.file.id.clone(),
                item.pass_token.clone(),
                download_url.clone(),
            );
            let fresh: FreshUrls = Arc::new(move || {
                let (a, share, fid, pt, url0) = (a2.clone(), share.clone(), fid.clone(), pt.clone(), url0.clone());
                Box::pin(async move {
                    a.ensure_token().await;
                    vec![Some(a.get_download_url(&share, &fid, &pt).await.unwrap_or(url0))]
                })
            });
            let ok = match segmented::multi_conn_download(&ctx, vec![download_url.clone()], base_headers(), &temp, total, num_conn, fresh)
                .await
            {
                Ok(ok) => ok,
                Err(SegError::DiskFull) => {
                    disk_full();
                    false
                }
                Err(SegError::RangeNotSupported(_)) => false,
            };
            if self.cancelled() {
                cancel_cleanup();
                return false;
            }
            if ok && promote() {
                mark_done();
                return true;
            }
            clean_local();
            log::warn!("Tải đa luồng '{name}' thất bại, chuyển sang tải 1 luồng");
            set_status("Fallback...");
        }

        // Tải 1 luồng (có tải tiếp nếu còn file tạm)
        let res: Result<bool, String> = async {
            let mut headers = base_headers();
            let mut resume = 0u64;
            if temp.exists() {
                if ckpt.exists() {
                    clean_local();
                    set_status("Fallback...");
                } else {
                    resume = std::fs::metadata(&temp).map(|m| m.len()).unwrap_or(0);
                    if resume < total {
                        headers.insert(RANGE, HeaderValue::from_str(&format!("bytes={resume}-")).unwrap());
                        set_status("Resuming...");
                    } else {
                        if !promote() {
                            return Err("rename failed".into());
                        }
                        mark_done();
                        return Ok(true);
                    }
                }
            }
            let mut r = ctx
                .client
                .get(&download_url)
                .headers(headers)
                .send()
                .await
                .map_err(|e| crate::net::error_chain(&e))?;
            let status = r.status().as_u16();
            if resume > 0 && status == 200 {
                // Server trả lại từ đầu: bỏ phần đã có
                resume = 0;
            }
            if status != 200 && status != 206 {
                clean_local();
                set_status(&format!("Err {status}"));
                return Ok(false);
            }
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(resume > 0)
                .truncate(resume == 0)
                .open(&temp)
                .map_err(|e| e.to_string())?;
            let mut done = resume;
            let (mut last_t, mut last_d, mut speed) = (Instant::now(), done, 0.0f64);
            while let Some(chunk) = r.chunk().await.map_err(|e| crate::net::error_chain(&e))? {
                if self.cancelled() {
                    drop(f);
                    cancel_cleanup();
                    return Ok(false);
                }
                if let Err(e) = f.write_all(&chunk) {
                    if segmented::is_disk_full(&e) {
                        disk_full();
                        return Ok(false);
                    }
                    return Err(e.to_string());
                }
                done += chunk.len() as u64;
                let dt = last_t.elapsed().as_secs_f64();
                if dt >= 0.5 {
                    let inst = (done - last_d) as f64 / dt.max(0.001);
                    speed = if speed == 0.0 { inst } else { speed * 0.7 + inst * 0.3 };
                    self.update(thread_id, |p| {
                        p.percent = if total > 0 { (done as f64 / total as f64 * 100.0).min(100.0) } else { 0.0 };
                        p.speed = speed;
                        p.status = "DL...".into();
                        p.done_bytes = done;
                        p.eta = if speed > 0.0 { total.saturating_sub(done) as f64 / speed } else { 0.0 };
                    });
                    (last_t, last_d) = (Instant::now(), done);
                }
            }
            drop(f);
            if std::fs::metadata(&temp).map(|m| m.len() >= total).unwrap_or(false) && promote() {
                mark_done();
                return Ok(true);
            }
            // Giữ file tạm để lần sau tải tiếp từ chỗ dừng
            set_status("Failed");
            Ok(false)
        }
        .await;
        match res {
            Ok(ok) => ok,
            Err(e) => {
                log::error!("Lỗi khi tải 1 luồng '{name}': {e}");
                clean_local();
                set_status("Error");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(format_size(512.0), "512.00 B");
        assert_eq!(format_size(1536.0), "1.50 KB");
        assert_eq!(format_time(65.0), "01:05");
        assert_eq!(format_time(3725.0), "01:02:05");
        assert_eq!(format_time(-1.0), "--:--");
    }

    #[test]
    fn natural_sort() {
        let mut v = vec!["Ep10.mp4", "ep2.mp4", "Ep1.mp4", "a"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a", "Ep1.mp4", "ep2.mp4", "Ep10.mp4"]);
    }

    #[test]
    fn storage_full_detection() {
        assert!(is_storage_full("file_space_not_enough"));
        assert!(is_storage_full("Storage is full"));
        assert!(!is_storage_full("http_500"));
    }
}
