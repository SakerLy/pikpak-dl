//! Tải một file bằng nhiều kết nối song song theo Range, có checkpoint để tải tiếp.
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use reqwest::header::{HeaderMap, RANGE};
use reqwest::Client;
use serde_json::{json, Value};

use super::{format_size, Progress};

const MIN_CHUNK: u64 = 1024 * 1024;
// Tối đa 16MB để các luồng được chia đều đến giây cuối, không rớt tốc độ về cuối
const MAX_CHUNK: u64 = 16 * 1024 * 1024;
const START_CHUNK: u64 = 4 * 1024 * 1024;
const BASE_503_DELAY: f64 = 3.0;
const MAX_503_DELAY: f64 = 30.0;
const MAX_RETRY: u32 = 6;
/// Đoạn đang tải còn ít hơn mức này thì không chia đôi cho luồng rảnh nữa
const MIN_STEAL: u64 = 2 * MIN_CHUNK;
/// Chu kỳ tự chỉnh số luồng (số nhịp 500ms)
const TUNE_TICKS: u32 = 6;

#[derive(Debug)]
pub enum SegError {
    DiskFull,
    RangeNotSupported(String),
}

/// Kết quả một lần thử tải đoạn.
enum Attempt {
    /// Đã chờ xong (503/429/401...), thử lại ngay
    Retry,
    /// Lỗi mạng/HTTP: chờ lùi rồi thử lại
    Fail(String),
    /// Không thử lại được
    Fatal(SegError),
}

/// Hàm lấy lại link tải mới (link cũ hết hạn): mỗi phần tử ứng với một URL ban đầu.
pub type FreshUrls = Arc<dyn Fn() -> BoxFuture<'static, Vec<Option<String>>> + Send + Sync>;

/// Trạng thái dùng chung của một lượt tải: cờ hủy và bảng tiến độ cho dashboard.
#[derive(Clone)]
pub struct Ctx {
    pub client: Client,
    pub cancel: Arc<AtomicBool>,
    pub progress: Arc<Mutex<BTreeMap<u32, Progress>>>,
    pub thread_id: u32,
}

impl Ctx {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn set_status(&self, s: &str) {
        if let Some(p) = self.progress.lock().unwrap().get_mut(&self.thread_id) {
            p.status = s.to_string();
        }
    }
}

pub fn is_disk_full(e: &io::Error) -> bool {
    // 28 = ENOSPC, 112 = ERROR_DISK_FULL, 39 = ERROR_HANDLE_DISK_FULL
    e.kind() == io::ErrorKind::StorageFull || matches!(e.raw_os_error(), Some(28) | Some(112) | Some(39))
}

fn jitter(base: f64) -> f64 {
    base + fastrand::f64() * base * 0.5
}

async fn sleep_s(s: f64) {
    tokio::time::sleep(Duration::from_secs_f64(s)).await;
}

#[cfg(unix)]
fn write_at(f: &File, buf: &[u8], off: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, off)
}

#[cfg(windows)]
fn write_at(f: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

pub fn merge_ranges(ranges: &[[u64; 2]]) -> Vec<[u64; 2]> {
    let mut r = ranges.to_vec();
    r.sort_by_key(|x| x[0]);
    let mut merged: Vec<[u64; 2]> = Vec::new();
    for x in r {
        match merged.last_mut() {
            Some(last) if x[0] <= last[1] + 1 => last[1] = last[1].max(x[1]),
            _ => merged.push(x),
        }
    }
    merged
}

pub fn get_gaps(total: u64, completed: &[[u64; 2]]) -> Vec<[u64; 2]> {
    let mut gaps = Vec::new();
    let mut cur = 0;
    for r in merge_ranges(completed) {
        if r[0] > cur {
            gaps.push([cur, r[0] - 1]);
        }
        cur = r[1] + 1;
    }
    if cur < total {
        gaps.push([cur, total - 1]);
    }
    gaps
}

pub fn ckpt_path(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".ckpt");
    file.with_file_name(name)
}

fn load_checkpoint(ckpt: &Path, total: u64) -> Vec<[u64; 2]> {
    let Ok(text) = std::fs::read_to_string(ckpt) else { return Vec::new() };
    let Ok(d) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    if d.get("total").and_then(|t| t.as_u64()) != Some(total) {
        let _ = std::fs::remove_file(ckpt);
        return Vec::new();
    }
    let pair = |v: &Value| Some([v.get(0)?.as_u64()?, v.get(1)?.as_u64()?]);
    if let Some(r) = d.get("completed_ranges").and_then(|r| r.as_array()) {
        return r.iter().filter_map(pair).collect();
    }
    // Định dạng checkpoint cũ: danh sách số thứ tự đoạn cố định
    if let (Some(done), Some(seg)) = (d.get("completed").and_then(|c| c.as_array()), d.get("segment_size").and_then(|s| s.as_u64())) {
        return done
            .iter()
            .filter_map(|i| i.as_u64())
            .map(|i| [i * seg, ((i + 1) * seg - 1).min(total - 1)])
            .collect();
    }
    Vec::new()
}

fn write_checkpoint(ckpt: &Path, total: u64, ranges: &[[u64; 2]]) {
    let body = json!({"total": total, "completed_ranges": merge_ranges(ranges)});
    let _ = std::fs::write(ckpt, body.to_string());
}

struct Work {
    pending: Vec<[u64; 2]>,
    /// Điểm bắt đầu đoạn mỗi luồng đang tải (None = rảnh); điểm cuối nằm ở `seg_end`
    running: Vec<Option<u64>>,
    completed: Vec<[u64; 2]>,
    active: usize,
    fail_streak: usize,
    aborted: bool,
    disk_full: bool,
}

struct Shared {
    ctx: Ctx,
    file: File,
    headers: HeaderMap,
    urls: Mutex<Vec<Option<String>>>,
    work: Mutex<Work>,
    seg_progress: Vec<AtomicU64>,
    /// Điểm cuối đoạn của mỗi luồng; luồng rảnh có thể thu nhỏ nó để lấy nửa sau
    seg_end: Vec<AtomicU64>,
    /// Số luồng được phép chạy (tự chỉnh theo tốc độ)
    allowed: AtomicUsize,
    /// Số lần server báo bận (503/429), để giảm luồng khi bị chặn
    busy_hits: AtomicU64,
    base_done: AtomicU64,
    max_fail_streak: usize,
    fresh: FreshUrls,
}

impl Shared {
    fn url_at(&self, i: usize) -> Option<String> {
        let u = self.urls.lock().unwrap();
        u.get(i).cloned().flatten().or_else(|| u.iter().flatten().next().cloned())
    }

    /// Tải đoạn [start, end] ghi thẳng vào file. Ok(true) khi đủ byte.
    async fn fetch_segment(&self, mut url: String, wid: usize, start: u64, tag: &str) -> Result<bool, SegError> {
        // Điểm cuối có thể bị luồng rảnh thu nhỏ trong lúc tải: luôn đọc lại `seg_end`
        let stop = || self.seg_end[wid].load(Ordering::SeqCst) + 1;
        for attempt in 0..MAX_RETRY {
            let range = format!("bytes={start}-{}", stop() - 1);
            let end = stop() - 1;
            if self.ctx.cancelled() {
                return Ok(false);
            }
            if attempt > 0 {
                let n = self.urls.lock().unwrap().len().max(1);
                if let Some(u) = self.url_at(if n > 1 { attempt as usize % n } else { 0 }) {
                    url = u;
                }
            }
            let mut got = 0u64;
            let mut offset = start;
            let res: Result<(), Attempt> = async {
                let mut r = self
                    .ctx
                    .client
                    .get(&url)
                    .headers(self.headers.clone())
                    .header(RANGE, &range)
                    .send()
                    .await
                    .map_err(|e| Attempt::Fail(crate::net::error_chain(&e)))?;
                let status = r.status().as_u16();
                if status == 503 || status == 429 {
                    self.busy_hits.fetch_add(1, Ordering::Relaxed);
                    log::debug!("{tag}HTTP {status}, chờ rồi thử lại (lần {})", attempt + 1);
                    sleep_s(jitter(BASE_503_DELAY * 2f64.powi(attempt as i32)).min(MAX_503_DELAY)).await;
                    return Err(Attempt::Retry);
                }
                if matches!(status, 401 | 403 | 500 | 502 | 504) {
                    log::debug!("{tag}HTTP {status}, thử lại (lần {})", attempt + 1);
                    sleep_s(jitter(1.5f64.powi(attempt as i32))).await;
                    return Err(Attempt::Retry);
                }
                if status >= 400 {
                    return Err(Attempt::Fail(format!("HTTP {status}")));
                }
                // Server bỏ qua Range và trả cả file: chỉ dùng được khi đoạn bắt đầu từ 0
                if status != 206 && start != 0 {
                    return Err(Attempt::Fatal(SegError::RangeNotSupported(format!("HTTP {status} cho Range {start}-{end}"))));
                }
                while let Some(chunk) = r.chunk().await.map_err(|e| Attempt::Fail(crate::net::error_chain(&e)))? {
                    if self.ctx.cancelled() {
                        return Ok(());
                    }
                    let take = (chunk.len() as u64).min(stop().saturating_sub(offset)) as usize;
                    if let Err(e) = write_at(&self.file, &chunk[..take], offset) {
                        if is_disk_full(&e) {
                            self.ctx.cancel.store(true, Ordering::SeqCst);
                            log::error!("Lỗi: Ổ cứng đầy! Dừng nạp chunk.");
                            return Err(Attempt::Fatal(SegError::DiskFull));
                        }
                        log::error!("Lỗi I/O khi ghi file: {e}");
                        return Err(Attempt::Fail(format!("io: {e}")));
                    }
                    offset += take as u64;
                    got += take as u64;
                    self.seg_progress[wid].store(got, Ordering::Relaxed);
                    if offset >= stop() {
                        break;
                    }
                }
                Ok(())
            }
            .await;
            match res {
                Ok(()) if self.ctx.cancelled() => return Ok(false),
                Ok(()) if offset >= stop() => return Ok(true),
                Ok(()) => {
                    // Kết nối đóng sớm: đoạn chưa đủ byte, không được đánh dấu là xong
                    log::debug!("{tag}Range {start}-{end} thiếu {} byte, thử lại (lần {})", stop().saturating_sub(offset), attempt + 1);
                    sleep_s(jitter(1.0)).await;
                }
                Err(Attempt::Fatal(e)) => return Err(e),
                Err(Attempt::Retry) => {}
                Err(Attempt::Fail(e)) => {
                    log::debug!("{tag}Fetch lỗi (lần {}/{MAX_RETRY}): {e}", attempt + 1);
                    sleep_s(jitter(2f64.powi(attempt as i32)).min(16.0)).await;
                }
            }
            self.seg_progress[wid].store(0, Ordering::Relaxed);
        }
        Ok(false)
    }

    /// Đoạn hiện tại của luồng `wid` (điểm cuối có thể đã bị thu nhỏ).
    fn current(&self, wid: usize, start: u64) -> [u64; 2] {
        [start, self.seg_end[wid].load(Ordering::SeqCst)]
    }

    fn requeue(&self, wid: usize, start: u64) {
        let mut w = self.work.lock().unwrap();
        let seg = self.current(wid, start);
        w.running[wid] = None;
        w.active -= 1;
        self.seg_progress[wid].store(0, Ordering::Relaxed);
        w.pending.push(seg);
        w.pending.sort_by_key(|x| x[0]);
    }

    /// Lấy đoạn kế tiếp; None khi hết việc hoặc phải dừng. Hết đoạn chờ thì chia đôi
    /// đoạn còn nhiều nhất của luồng khác, để cuối file không chỉ còn 1 luồng chạy.
    async fn next_job(&self, wid: usize, chunk: u64) -> Option<u64> {
        loop {
            {
                let mut w = self.work.lock().unwrap();
                if self.ctx.cancelled() || w.aborted {
                    return None;
                }
                let idle = wid >= self.allowed.load(Ordering::Relaxed);
                if !idle && !w.pending.is_empty() {
                    let [gs, ge] = w.pending.remove(0);
                    let ce = (gs + chunk - 1).min(ge);
                    if ce < ge {
                        w.pending.insert(0, [ce + 1, ge]);
                    }
                    return Some(self.take(&mut w, wid, [gs, ce]));
                }
                if !idle {
                    if let Some(seg) = self.steal(&w) {
                        return Some(self.take(&mut w, wid, seg));
                    }
                }
                if w.pending.is_empty() && w.active == 0 {
                    return None;
                }
            }
            // Còn luồng khác đang tải: chờ xem đoạn của nó có bị trả lại không
            tokio::time::sleep(Duration::from_millis(if wid >= self.allowed.load(Ordering::Relaxed) { 200 } else { 20 })).await;
        }
    }

    fn take(&self, w: &mut Work, wid: usize, [s, e]: [u64; 2]) -> u64 {
        self.seg_end[wid].store(e, Ordering::SeqCst);
        self.seg_progress[wid].store(0, Ordering::Relaxed);
        w.running[wid] = Some(s);
        w.active += 1;
        s
    }

    /// Lấy nửa sau phần chưa tải của đoạn đang tải dài nhất (gọi khi đang giữ khóa `work`).
    fn steal(&self, w: &Work) -> Option<[u64; 2]> {
        let (victim, cur, end) = w
            .running
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let cur = (*s)? + self.seg_progress[i].load(Ordering::Relaxed);
                Some((i, cur, self.seg_end[i].load(Ordering::SeqCst)))
            })
            .max_by_key(|(_, cur, end)| end.saturating_sub(*cur))?;
        if end.saturating_sub(cur) < MIN_STEAL {
            return None;
        }
        let mid = cur + (end - cur) / 2;
        self.seg_end[victim].store(mid, Ordering::SeqCst);
        log::debug!("Chia đôi đoạn của worker {victim}: lấy {}-{end}", mid + 1);
        Some([mid + 1, end])
    }

    async fn worker(self: Arc<Self>, wid: usize) {
        let mut chunk = START_CHUNK;
        loop {
            let Some(ss) = self.next_job(wid, chunk).await else { break };
            let se = self.seg_end[wid].load(Ordering::SeqCst);
            let n_urls = self.urls.lock().unwrap().len().max(1);
            let url_idx = wid % n_urls;
            let acc = if n_urls > 1 { format!("#{url_idx}") } else { "MAIN".into() };
            let tag = format!("[Acc: {acc}] [Range: {ss}-{se}] - ");
            let Some(cur_url) = self.url_at(url_idx) else {
                self.requeue(wid, ss);
                continue;
            };
            let t0 = Instant::now();
            log::debug!("{tag}Worker {wid} bắt đầu tải Range {ss}-{se} (Size: {})", format_size((se - ss + 1) as f64));
            let mut res = self.fetch_segment(cur_url.clone(), wid, ss, &tag).await;
            if matches!(res, Ok(false)) && !self.ctx.cancelled() {
                log::warn!("{tag}Tải Range thất bại. Đang refresh URL...");
                let fresh = (self.fresh)().await;
                {
                    let mut u = self.urls.lock().unwrap();
                    for (i, f) in fresh.into_iter().enumerate() {
                        if let (Some(f), Some(slot)) = (f, u.get_mut(i)) {
                            *slot = Some(f);
                        }
                    }
                }
                let url = self.url_at(url_idx).unwrap_or(cur_url);
                res = self.fetch_segment(url, wid, ss, &tag).await;
            }
            let ok = match res {
                Ok(ok) => ok,
                Err(SegError::DiskFull) => {
                    self.work.lock().unwrap().disk_full = true;
                    self.requeue(wid, ss);
                    break;
                }
                Err(SegError::RangeNotSupported(e)) => {
                    let mut w = self.work.lock().unwrap();
                    if !w.aborted {
                        log::warn!("Server không hỗ trợ tải theo đoạn ({e})");
                    }
                    w.aborted = true;
                    drop(w);
                    self.requeue(wid, ss);
                    break;
                }
            };
            let took = t0.elapsed().as_secs_f64();
            let bytes = {
                let mut w = self.work.lock().unwrap();
                // Đọc điểm cuối trong khóa: luồng khác có thể vừa lấy nửa sau của đoạn này
                let [ss, se] = self.current(wid, ss);
                let bytes = se - ss + 1;
                w.running[wid] = None;
                w.active -= 1;
                self.seg_progress[wid].store(0, Ordering::Relaxed);
                if ok {
                    w.completed.push([ss, se]);
                    w.fail_streak = 0;
                    self.base_done.fetch_add(bytes, Ordering::Relaxed);
                } else {
                    w.pending.push([ss, se]);
                    w.pending.sort_by_key(|x| x[0]);
                    w.fail_streak += 1;
                    if w.fail_streak >= self.max_fail_streak && !w.aborted {
                        w.aborted = true;
                        log::error!("Hủy tải: {} range thất bại liên tiếp, link có thể đã chết.", w.fail_streak);
                    }
                }
                bytes
            };
            if ok {
                log::debug!("{tag}Worker {wid} xong {} trong {took:.2}s | {}/s", format_size(bytes as f64), format_size(bytes as f64 / took.max(0.001)));
            }
            chunk = if ok {
                let speed = bytes as f64 / took.max(0.001);
                if speed > 5.0 * 1024.0 * 1024.0 {
                    ((chunk as f64 * 1.5) as u64).min(MAX_CHUNK)
                } else if speed < 1024.0 * 1024.0 {
                    (chunk / 2).max(MIN_CHUNK)
                } else {
                    chunk
                }
            } else {
                (chunk / 2).max(MIN_CHUNK)
            };
        }
    }

    /// Đẩy dữ liệu xuống đĩa rồi mới ghi checkpoint; ghi trước thì mất điện sẽ để lại
    /// đoạn "đã xong" toàn byte 0.
    async fn flush_and_checkpoint(&self, ckpt: &Path, total: u64) {
        let done_now = self.work.lock().unwrap().completed.clone();
        let Ok(f) = self.file.try_clone() else { return };
        if tokio::task::spawn_blocking(move || f.sync_data()).await.ok().and_then(|r| r.ok()).is_none() {
            return;
        }
        write_checkpoint(ckpt, total, &done_now);
    }
}

/// Tự chỉnh số luồng: tăng từng luồng khi tốc độ còn lên rõ, dừng tăng khi hết lên,
/// giảm khi server báo bận. Không xuống dưới số luồng người dùng cài.
struct Tuner {
    n: usize,
    min: usize,
    max: usize,
    last_speed: f64,
    growing: bool,
}

impl Tuner {
    fn new(min: usize, max: usize) -> Self {
        Tuner { n: min, min, max, last_speed: 0.0, growing: true }
    }

    fn step(&mut self, speed: f64, busy_hits: u64) -> usize {
        if busy_hits > 0 {
            self.n = (self.n - 1).max(self.min);
            self.growing = false;
        } else if self.growing && self.n < self.max {
            if speed > self.last_speed * 1.05 {
                self.n += 1;
            } else {
                // Luồng vừa thêm không làm nhanh hơn: bỏ nó và giữ nguyên từ đây
                self.n = (self.n - 1).max(self.min);
                self.growing = false;
            }
        }
        self.last_speed = speed;
        self.n
    }
}

/// Tải `file_path` (dung lượng `file_size`) từ một hoặc nhiều URL (các account khác nhau
/// cùng một file), mỗi URL dùng chung `num_conn` luồng. Err(DiskFull) khi ổ đầy.
#[allow(clippy::too_many_arguments)]
pub async fn multi_conn_download(
    ctx: &Ctx,
    urls: Vec<String>,
    headers: HeaderMap,
    file_path: &Path,
    file_size: u64,
    num_conn: usize,
    fresh: FreshUrls,
) -> Result<bool, SegError> {
    let urls: Vec<String> = urls.into_iter().filter(|u| !u.is_empty()).collect();
    if urls.is_empty() {
        return Ok(false);
    }
    let ckpt = ckpt_path(file_path);
    let mut completed = load_checkpoint(&ckpt, file_size);

    let size_ok = std::fs::metadata(file_path).map(|m| m.len() == file_size).unwrap_or(false);
    if !size_ok {
        completed.clear();
        // Checkpoint rỗng phải có TRƯỚC file đã cấp phát đủ dung lượng, nếu không
        // lần chạy sau sẽ tưởng file tạm toàn byte 0 là đã tải xong
        let res = std::fs::write(&ckpt, json!({"total": file_size, "completed_ranges": []}).to_string())
            .and_then(|_| File::create(file_path)?.set_len(file_size));
        if let Err(e) = res {
            if is_disk_full(&e) {
                log::error!("Ổ cứng đầy, không tạo được file tạm: {e}");
                ctx.set_status("Disk Full");
                ctx.cancel.store(true, Ordering::SeqCst);
            } else {
                ctx.set_status("Disk Error");
            }
            return Ok(false);
        }
    }

    let pending = get_gaps(file_size, &completed);
    let base_done: u64 = merge_ranges(&completed).iter().map(|r| r[1] - r[0] + 1).sum();
    if pending.is_empty() {
        return Ok(true);
    }

    let file = match OpenOptions::new().read(true).write(true).open(file_path) {
        Ok(f) => f,
        Err(e) => {
            log::error!("Lỗi mở file tạm: {e}");
            ctx.set_status("Disk Error");
            return Ok(false);
        }
    };
    ctx.set_status(&format!("DL x{} acc", urls.len()));
    // Bắt đầu với số luồng đã cài, tự tăng tới mức này khi tốc độ còn lên
    let max_conn = (num_conn * urls.len().max(2)).clamp(num_conn, 64);

    let shared = Arc::new(Shared {
        ctx: ctx.clone(),
        file,
        headers,
        urls: Mutex::new(urls.into_iter().map(Some).collect()),
        work: Mutex::new(Work {
            pending,
            running: vec![None; max_conn],
            completed,
            active: 0,
            fail_streak: 0,
            aborted: false,
            disk_full: false,
        }),
        seg_progress: (0..max_conn).map(|_| AtomicU64::new(0)).collect(),
        seg_end: (0..max_conn).map(|_| AtomicU64::new(0)).collect(),
        allowed: AtomicUsize::new(num_conn),
        busy_hits: AtomicU64::new(0),
        base_done: AtomicU64::new(base_done),
        max_fail_streak: (num_conn * 2).max(10),
        fresh,
    });

    let flusher = {
        let (s, ckpt) = (shared.clone(), ckpt.clone());
        tokio::spawn(async move {
            while !s.ctx.cancelled() {
                tokio::time::sleep(Duration::from_secs(4)).await;
                s.flush_and_checkpoint(&ckpt, file_size).await;
            }
        })
    };
    let monitor = {
        let s = shared.clone();
        tokio::spawn(async move {
            let (mut last_t, mut last_d, mut speed) = (Instant::now(), base_done, 0.0f64);
            let mut tuner = Tuner::new(num_conn, max_conn);
            let mut tick = 0u32;
            while !s.ctx.cancelled() {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let done = s.base_done.load(Ordering::Relaxed)
                    + s.seg_progress.iter().map(|x| x.load(Ordering::Relaxed)).sum::<u64>();
                let dt = last_t.elapsed().as_secs_f64();
                if dt > 0.0 {
                    let inst = done.saturating_sub(last_d) as f64 / dt;
                    speed = if speed == 0.0 { inst } else { speed * 0.7 + inst * 0.3 };
                }
                (last_t, last_d) = (Instant::now(), done);
                tick += 1;
                if tick % TUNE_TICKS == 0 {
                    let n = tuner.step(speed, s.busy_hits.swap(0, Ordering::Relaxed));
                    if n != s.allowed.swap(n, Ordering::Relaxed) {
                        log::debug!("Tự chỉnh số luồng: {n} ({}/s)", format_size(speed));
                    }
                }
                if let Some(p) = s.ctx.progress.lock().unwrap().get_mut(&s.ctx.thread_id) {
                    p.done_bytes = done;
                    p.speed = speed;
                    p.percent = if file_size > 0 { (done as f64 / file_size as f64 * 100.0).min(100.0) } else { 0.0 };
                    p.eta = if speed > 0.0 { file_size.saturating_sub(done) as f64 / speed } else { 0.0 };
                    if p.status.starts_with("DL") {
                        p.status = format!("DL x{}conn", s.allowed.load(Ordering::Relaxed));
                    }
                }
                if done >= file_size {
                    break;
                }
            }
        })
    };

    let workers: Vec<_> = (0..max_conn).map(|i| tokio::spawn(shared.clone().worker(i))).collect();
    for w in workers {
        let _ = w.await;
    }
    flusher.abort();
    monitor.abort();
    shared.flush_and_checkpoint(&ckpt, file_size).await;

    let (disk_full, aborted) = {
        let w = shared.work.lock().unwrap();
        (w.disk_full, w.aborted)
    };
    if disk_full {
        return Err(SegError::DiskFull);
    }
    if ctx.cancelled() || aborted {
        return Ok(false);
    }
    Ok(std::fs::metadata(file_path).map(|m| m.len() == file_size).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn gaps_and_merge() {
        assert_eq!(merge_ranges(&[[10, 19], [0, 9], [30, 39]]), vec![[0, 19], [30, 39]]);
        assert_eq!(get_gaps(50, &[[0, 9], [20, 29]]), vec![[10, 19], [30, 49]]);
        assert_eq!(get_gaps(10, &[]), vec![[0, 9]]);
        assert!(get_gaps(10, &[[0, 9]]).is_empty());
    }

    #[test]
    fn tuner_grows_while_faster_then_stops_and_backs_off_on_503() {
        let mut t = Tuner::new(4, 8);
        assert_eq!(t.step(10.0, 0), 5);
        assert_eq!(t.step(20.0, 0), 6);
        assert_eq!(t.step(20.5, 0), 5); // không nhanh hơn: bỏ luồng vừa thêm
        assert_eq!(t.step(40.0, 0), 5); // đã dừng tăng
        assert_eq!(t.step(40.0, 3), 4);
        assert_eq!(t.step(40.0, 3), 4); // không dưới mức cài
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Ok,
        ShortOnce,
        IgnoreRange,
        Busy,
    }

    struct Stats {
        requests: AtomicU64,
        seen: Mutex<HashSet<(u64, u64)>>,
    }

    fn test_data() -> Arc<Vec<u8>> {
        Arc::new((0..5 * 1024 * 1024 + 123u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect())
    }

    /// Server HTTP/1.1 tối giản: trả đúng Range, hoặc giả lập các lỗi theo `mode`.
    async fn serve(mode: Mode, data: Arc<Vec<u8>>, stats: Arc<Stats>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let (data, stats) = (data.clone(), stats.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    loop {
                        let mut tmp = [0u8; 4096];
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        while let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                            buf.drain(..p + 4);
                            stats.requests.fetch_add(1, Ordering::SeqCst);
                            let range = head.lines().find_map(|l| l.strip_prefix("range: bytes=")).and_then(|r| {
                                let (a, b) = r.trim().split_once('-')?;
                                Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))
                            });
                            let (status, body): (&str, Vec<u8>) = match (mode, range) {
                                (Mode::Busy, _) => ("503 Busy", Vec::new()),
                                (Mode::IgnoreRange, _) | (_, None) => ("200 OK", data.to_vec()),
                                (_, Some((s, e))) => {
                                    let mut b = data[s as usize..=e as usize].to_vec();
                                    if mode == Mode::ShortOnce && stats.seen.lock().unwrap().insert((s, e)) {
                                        b.truncate(b.len() / 2);
                                    }
                                    ("206 Partial Content", b)
                                }
                            };
                            let resp = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n", body.len());
                            if sock.write_all(resp.as_bytes()).await.is_err() || sock.write_all(&body).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        format!("http://{addr}/f")
    }

    async fn run(mode: Mode, path: &Path, num_conn: usize) -> (bool, Arc<Stats>, Arc<Vec<u8>>) {
        let data = test_data();
        let stats = Arc::new(Stats { requests: AtomicU64::new(0), seen: Mutex::new(HashSet::new()) });
        let url = serve(mode, data.clone(), stats.clone()).await;
        let ctx = Ctx {
            client: Client::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(BTreeMap::from([(1, Progress::default())]))),
            thread_id: 1,
        };
        let u2 = url.clone();
        let fresh: FreshUrls = Arc::new(move || {
            let u = u2.clone();
            Box::pin(async move { vec![Some(u)] })
        });
        let ok = multi_conn_download(&ctx, vec![url], HeaderMap::new(), path, data.len() as u64, num_conn, fresh)
            .await
            .unwrap();
        (ok, stats, data)
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pp_seg_{}", fastrand::u64(..)));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    #[tokio::test]
    async fn normal_download() {
        let p = tmp("f.tmp");
        let (ok, _, data) = run(Mode::Ok, &p, 3).await;
        assert!(ok);
        assert_eq!(std::fs::read(&p).unwrap(), *data);
    }

    #[tokio::test]
    async fn idle_workers_split_running_segments() {
        let p = tmp("f.tmp");
        // 5MB, đoạn đầu 4MB: 8 luồng chỉ có 2 đoạn, các luồng rảnh phải chia đôi đoạn đang chạy
        let (ok, stats, data) = run(Mode::Ok, &p, 8).await;
        assert!(ok);
        assert_eq!(std::fs::read(&p).unwrap(), *data);
        assert!(stats.requests.load(Ordering::SeqCst) > 2);
    }

    #[tokio::test]
    async fn short_response_is_retried_not_marked_done() {
        let p = tmp("f.tmp");
        let (ok, _, data) = run(Mode::ShortOnce, &p, 3).await;
        assert!(ok);
        assert_eq!(std::fs::read(&p).unwrap(), *data);
    }

    #[tokio::test]
    async fn server_ignoring_range_gives_up_fast_without_corruption() {
        let p = tmp("f.tmp");
        let (ok, stats, data) = run(Mode::IgnoreRange, &p, 3).await;
        assert!(!ok);
        // Bỏ cuộc ngay để nhánh gọi chuyển sang tải 1 luồng, không thử lại hàng chục lần
        assert!(stats.requests.load(Ordering::SeqCst) <= 6);
        let ck: Value = serde_json::from_str(&std::fs::read_to_string(ckpt_path(&p)).unwrap()).unwrap();
        let got = std::fs::read(&p).unwrap();
        for r in ck["completed_ranges"].as_array().unwrap() {
            let (s, e) = (r[0].as_u64().unwrap() as usize, r[1].as_u64().unwrap() as usize);
            assert_eq!(got[s..=e], data[s..=e]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn checkpoint_exists_when_download_fails() {
        let p = tmp("f.tmp");
        let (ok, _, data) = run(Mode::Busy, &p, 2).await;
        assert!(!ok);
        assert_eq!(std::fs::metadata(&p).unwrap().len(), data.len() as u64);
        let ck: Value = serde_json::from_str(&std::fs::read_to_string(ckpt_path(&p)).unwrap()).unwrap();
        assert_eq!(ck, json!({"total": data.len(), "completed_ranges": []}));
    }
}
