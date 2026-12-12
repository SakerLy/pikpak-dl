//! Đăng nhập PikPak, refresh token và các API drive/share.
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use reqwest::Method;
use serde_json::{json, Value};

use crate::config::{self, tr};
use crate::net::{self, Body, Headers};
use crate::pikpak::ledger;
use crate::cache;

pub const USER_API: &str = "https://user.mypikpak.com";
pub const BASE_URL: &str = "https://api-drive.mypikpak.com";
const CLIENT_ID: &str = "YNxT9w7GMdWvEOKa";
const CLIENT_SECRET: &str = "dbw2OtmVEeuUvIptb1Coyg";
const CLIENT_VERSION: &str = "1.47.1";
const PACKAGE_NAME: &str = "com.pikcloud.pikpak";
const SDK_VERSION: &str = "8.1.4";
const SALTS: [&str; 15] = [
    "Gez0T9ijiI9WCeTsKSg3SMlx",
    "zQdbalsolyb1R/",
    "ftOjr52zt51JD68C3s",
    "yeOBMH0JkbQdEFNNwQ0RI9T3wU/v",
    "BRJrQZiTQ65WtMvwO",
    "je8fqxKPdQVJiy1DM6Bc9Nb1",
    "niV",
    "9hFCW2R1",
    "sHKHpe2i96",
    "p7c5E6AcXQ/IJUuAEC9W6",
    "",
    "aRv9hjc9P+Pbn+u3krN6",
    "BzStcgE8qVdqjEH16l4",
    "SqgeZvL5j9zoHP95xWHt",
    "zVof5yaJkPe3VFpadPof",
];
const TOKEN_TTL: Duration = Duration::from_secs(20 * 60);

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()
}

fn h(pairs: &[(&str, &str)]) -> Headers {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn str_of(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(String::from)
}

/// Số nguyên từ JSON (PikPak trả size dạng chuỗi).
pub fn int_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn new_device_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub struct LoginResult {
    pub refresh_token: String,
    pub user_id: String,
    pub device_id: String,
}

pub struct PikPakLogin {
    username: String,
    password: String,
    device_id: String,
}

impl PikPakLogin {
    pub fn new(username: &str, password: &str, device_id: &str) -> Self {
        let device_id = if device_id.is_empty() { new_device_id() } else { device_id.to_string() };
        PikPakLogin { username: username.into(), password: password.into(), device_id }
    }

    fn captcha_sign(&self, timestamp: &str) -> String {
        let mut base = format!("{CLIENT_ID}{CLIENT_VERSION}{PACKAGE_NAME}{}{timestamp}", self.device_id);
        for s in SALTS {
            base = format!("{:x}", md5::compute(format!("{base}{s}")));
        }
        format!("1.{base}")
    }

    fn user_agent(&self) -> String {
        format!(
            "ANDROID-{PACKAGE_NAME}/{CLIENT_VERSION} protocolVersion/200 accesstype/ \
             clientid/{CLIENT_ID} clientversion/{CLIENT_VERSION} networktype/WIFI \
             deviceid/{} devicename/Redmi devicemodel/M2004J7AC \
             osversion/13 sdkversion/{SDK_VERSION} ",
            self.device_id
        )
    }

    async fn captcha_init(&self) -> String {
        let ts = now_ms().to_string();
        let payload = json!({
            "client_id": CLIENT_ID,
            "action": format!("POST:{USER_API}/v1/auth/signin"),
            "device_id": self.device_id,
            "meta": {
                "username": self.username,
                "captcha_sign": self.captcha_sign(&ts),
                "client_version": CLIENT_VERSION,
                "package_name": PACKAGE_NAME,
                "timestamp": ts,
                "user_id": "",
            },
        });
        let headers = h(&[
            ("Content-Type", "application/json"),
            ("User-Agent", &self.user_agent()),
            ("X-Device-Id", &self.device_id),
        ]);
        let url = format!("{USER_API}/v1/shield/captcha/init");
        let (_, data, _) = net::request(Method::POST, &url, &headers, &[], Body::Json(payload), None).await;
        data.as_ref().and_then(|d| str_of(d.get("captcha_token"))).unwrap_or_default()
    }

    pub async fn login(&self) -> Option<LoginResult> {
        let captcha = self.captcha_init().await;
        if captcha.is_empty() {
            return None;
        }
        let form = vec![
            ("client_id".into(), CLIENT_ID.into()),
            ("client_secret".into(), CLIENT_SECRET.into()),
            ("username".into(), self.username.clone()),
            ("password".into(), self.password.clone()),
            ("captcha_token".into(), captcha.clone()),
        ];
        let headers = h(&[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("User-Agent", &self.user_agent()),
            ("X-Device-Id", &self.device_id),
            ("X-Captcha-Token", &captcha),
        ]);
        let url = format!("{USER_API}/v1/auth/signin");
        let (_, data, _) = net::request(Method::POST, &url, &headers, &[], Body::Form(form), Some(20)).await;
        let d = data?;
        d.get("access_token")?;
        Some(LoginResult {
            refresh_token: str_of(d.get("refresh_token"))?,
            user_id: str_of(d.get("sub")).unwrap_or_default(),
            device_id: self.device_id.clone(),
        })
    }
}

struct ApiState {
    refresh_token: String,
    device_id: String,
    access_token: Option<String>,
    token_time: Option<Instant>,
    root_id: Option<String>,
    last_error: String,
    needs_relogin: bool,
}

pub struct PikPakApi {
    /// Account chính đọc thông tin đăng nhập từ config trước mỗi lần refresh
    is_main: bool,
    /// Vị trí trong pool (0 = account chính, i = extra_accounts[i-1]) để lưu token mới
    slot: Option<usize>,
    /// Tên hiển thị trong log ("MAIN", "#1"...)
    pub label: String,
    st: Mutex<ApiState>,
    refresh_lock: tokio::sync::Mutex<()>,
}

impl PikPakApi {
    /// Account chính, đọc refresh token từ config.
    pub fn main() -> Self {
        Self::build(true, None, "MAIN".into(), String::new(), String::new())
    }

    /// Account trong pool ở vị trí `slot`.
    pub fn for_slot(slot: usize, refresh_token: &str, device_id: &str) -> Self {
        let label = if slot == 0 { "MAIN".to_string() } else { format!("#{slot}") };
        let did = if device_id.is_empty() { new_device_id() } else { device_id.to_string() };
        Self::build(false, Some(slot), label, refresh_token.into(), did)
    }

    fn build(is_main: bool, slot: Option<usize>, label: String, rt: String, did: String) -> Self {
        PikPakApi {
            is_main,
            slot,
            label,
            st: Mutex::new(ApiState {
                refresh_token: rt,
                device_id: did,
                access_token: None,
                token_time: None,
                root_id: None,
                last_error: String::new(),
                needs_relogin: false,
            }),
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn last_error(&self) -> String {
        self.st.lock().unwrap().last_error.clone()
    }

    /// true khi PikPak đã thu hồi refresh token: chỉ đăng nhập lại mới sửa được
    pub fn needs_relogin(&self) -> bool {
        self.st.lock().unwrap().needs_relogin
    }

    /// Khóa nhận diện account trong cloud ledger (device_id).
    pub fn account_key(&self) -> String {
        self.st.lock().unwrap().device_id.clone()
    }

    pub fn headers(&self) -> Headers {
        let st = self.st.lock().unwrap();
        match &st.access_token {
            Some(t) => h(&[("Authorization", &format!("Bearer {t}")), ("x-device-id", &st.device_id)]),
            None => Vec::new(),
        }
    }

    pub fn token_valid(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.access_token.is_some() && st.token_time.is_some_and(|t| t.elapsed() < TOKEN_TTL)
    }

    fn persist_new_token(&self, new_token: &str) {
        {
            let mut st = self.st.lock().unwrap();
            if st.refresh_token == new_token {
                return;
            }
            st.refresh_token = new_token.to_string();
        }
        // Token xoay vòng: ghi lại vào config để lần chạy sau không bị chết token
        let slot = if self.is_main { Some(0) } else { self.slot };
        match slot {
            Some(0) => config::update(|c| c.refresh_token = new_token.into()),
            Some(i) => config::update(|c| {
                if let Some(acc) = c.extra_accounts.get_mut(i - 1) {
                    acc.insert("refresh_token".into(), Value::String(new_token.into()));
                }
            }),
            None => return,
        }
        if !config::save() {
            log::error!("Không thể lưu refresh token mới");
        }
    }

    /// Bảo đảm có access token còn hạn. Nhiều file cùng hết hạn token một lúc: chỉ gửi
    /// MỘT lần refresh (refresh song song bằng cùng refresh token sẽ bị PikPak từ chối).
    pub async fn ensure_token(&self) -> bool {
        if self.token_valid() {
            return true;
        }
        let _g = self.refresh_lock.lock().await;
        if self.token_valid() {
            return true;
        }
        self.refresh_token().await
    }

    pub async fn refresh_token(&self) -> bool {
        if self.is_main {
            config::load();
            let c = config::get();
            let mut st = self.st.lock().unwrap();
            st.refresh_token = c.refresh_token;
            st.device_id = c.device_id;
        }
        let (rt, did) = {
            let st = self.st.lock().unwrap();
            (st.refresh_token.clone(), st.device_id.clone())
        };
        if rt.is_empty() {
            self.st.lock().unwrap().last_error = tr("token_missing");
            log::error!("Account {}: chưa có refresh token", self.label);
            return false;
        }
        let ua = format!(
            "ANDROID-{PACKAGE_NAME}/{CLIENT_VERSION} protocolVersion/200 accesstype/ \
             clientid/{CLIENT_ID} clientversion/{CLIENT_VERSION} action_type/ networktype/WIFI \
             sessionid/ deviceid/{did} providername/NONE refresh_token/ \
             sdkversion/{SDK_VERSION} datetime/{} usrno/ \
             appname/{PACKAGE_NAME} session_origin/ grant_type/ appid/ clientip/ \
             devicename/Xiaomi osversion/13 platformversion/10 accessmode/ devicemodel/M2004J7AC",
            now_ms()
        );
        let headers = h(&[
            ("User-Agent", &ua),
            ("X-Device-Id", &did),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ]);
        let form = vec![
            ("client_id".into(), CLIENT_ID.into()),
            ("client_secret".into(), CLIENT_SECRET.into()),
            ("grant_type".into(), "refresh_token".into()),
            ("refresh_token".into(), rt),
        ];
        let url = format!("{USER_API}/v1/auth/token");
        let (code, data, text) = net::request(Method::POST, &url, &headers, &[], Body::Form(form), Some(15)).await;
        let access = data.as_ref().and_then(|d| str_of(d.get("access_token")));
        let Some(access) = access else {
            let get = |k: &str| {
                data.as_ref().and_then(|d| d.get(k)).map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                }).unwrap_or_default()
            };
            let (err, desc, err_code) = (get("error"), get("error_description"), get("error_code"));
            let last_error = if !err.is_empty() {
                format!("{err} {err_code}: {desc}").trim_matches([' ', ':']).to_string()
            } else if code != 0 {
                format!("HTTP {code}")
            } else {
                let t = if text.is_empty() { "network error".to_string() } else { text };
                t.chars().take(120).collect()
            };
            // invalid_grant = token bị thu hồi / hết hạn / đã bị thay bằng token mới hơn
            let relogin = err == "invalid_grant";
            {
                let mut st = self.st.lock().unwrap();
                st.needs_relogin = relogin;
                st.last_error = last_error.clone();
            }
            log::error!(
                "Account {}: refresh token thất bại (HTTP {code}, {last_error}){}",
                self.label,
                if relogin { " — cần đăng nhập lại" } else { "" }
            );
            return false;
        };
        {
            let mut st = self.st.lock().unwrap();
            st.needs_relogin = false;
            st.last_error.clear();
            st.access_token = Some(access);
            st.token_time = Some(Instant::now());
        }
        if let Some(new_rt) = data.as_ref().and_then(|d| str_of(d.get("refresh_token"))) {
            self.persist_new_token(&new_rt);
        }
        true
    }

    async fn get(&self, url: &str, params: &[(&str, String)]) -> (u16, Option<Value>, String) {
        net::request(Method::GET, url, &self.headers(), params, Body::None, None).await
    }

    /// Danh sách file gốc của link share và pass_code_token.
    pub async fn get_share_info(&self, share_id: &str, password: &str) -> Result<(Vec<Value>, String), String> {
        let use_cache = config::get().use_cache;
        if use_cache {
            if let Some(c) = cache::get("share_info", &[share_id, password]) {
                if let Some(files) = c.get("files").and_then(|f| f.as_array()) {
                    if !files.is_empty() {
                        let pt = str_of(c.get("pass_code_token")).unwrap_or_default();
                        return Ok((files.clone(), pt));
                    }
                }
            }
        }
        let mut all = Vec::new();
        let mut next: Option<String> = None;
        let mut last: Option<Value>;
        loop {
            let mut params = vec![
                ("share_id", share_id.to_string()),
                ("pass_code", password.to_string()),
                ("limit", "100".to_string()),
            ];
            if let Some(t) = &next {
                params.push(("page_token", t.clone()));
            }
            let (code, data, _) = self.get(&format!("{BASE_URL}/drive/v1/share"), &params).await;
            let files = data.as_ref().and_then(|d| d.get("files")).and_then(|f| f.as_array()).cloned();
            let Some(files) = files else {
                if next.is_some() {
                    // Trang sau bị lỗi: không trả (và không cache) danh sách thiếu
                    return Err(format!("share listing page failed: HTTP {code}"));
                }
                last = data;
                break;
            };
            all.extend(files);
            next = data.as_ref().and_then(|d| str_of(d.get("next_page_token")));
            last = data;
            if next.is_none() {
                break;
            }
        }
        let pass_token = last.as_ref().and_then(|d| str_of(d.get("pass_code_token"))).unwrap_or_default();
        if use_cache && !all.is_empty() {
            cache::set(
                "share_info",
                json!({"files": all, "pass_code_token": pass_token}),
                &[share_id, password],
                Some(1800),
            );
        }
        Ok((all, pass_token))
    }

    pub async fn get_folder_files(&self, share_id: &str, parent_id: &str, pass_token: &str) -> Result<Vec<Value>, String> {
        let use_cache = config::get().use_cache;
        if use_cache {
            if let Some(Value::Array(c)) = cache::get("folder_files", &[share_id, parent_id, pass_token]) {
                if !c.is_empty() {
                    return Ok(c);
                }
            }
        }
        let mut all = Vec::new();
        let mut next: Option<String> = None;
        loop {
            let mut params = vec![
                ("share_id", share_id.to_string()),
                ("parent_id", parent_id.to_string()),
                ("pass_code_token", pass_token.to_string()),
                ("limit", "100".to_string()),
            ];
            if let Some(t) = &next {
                params.push(("page_token", t.clone()));
            }
            let (code, data, _) = self.get(&format!("{BASE_URL}/drive/v1/share/detail"), &params).await;
            let Some(d) = data.filter(|d| code == 200 && d.is_object()) else {
                // Không trả (và không cache) danh sách thư mục thiếu file
                return Err(format!("folder listing failed: HTTP {code}"));
            };
            if let Some(files) = d.get("files").and_then(|f| f.as_array()) {
                all.extend(files.iter().cloned());
            }
            next = str_of(d.get("next_page_token"));
            if next.is_none() {
                break;
            }
        }
        if use_cache && !all.is_empty() {
            cache::set("folder_files", Value::Array(all.clone()), &[share_id, parent_id, pass_token], Some(1800));
        }
        Ok(all)
    }

    /// Link tải trực tiếp từ share (không cần lưu vào drive).
    pub async fn get_download_url(&self, share_id: &str, file_id: &str, pass_token: &str) -> Option<String> {
        let params = [
            ("share_id", share_id.to_string()),
            ("file_id", file_id.to_string()),
            ("pass_code_token", pass_token.to_string()),
        ];
        let (_, data, _) = self.get(&format!("{BASE_URL}/drive/v1/share/file_info"), &params).await;
        let info = data?.get("file_info")?.clone();
        str_of(info.get("download_url"))
            .or_else(|| str_of(info.get("web_content_link")))
            .or_else(|| {
                info.get("medias")?
                    .as_array()?
                    .iter()
                    .find_map(|m| str_of(m.get("link").and_then(|l| l.get("url"))))
            })
    }

    pub async fn get_root_folder_id(&self) -> String {
        if let Some(r) = self.st.lock().unwrap().root_id.clone() {
            return r;
        }
        let params = [("parent_id", "root".into()), ("limit", "1".into()), ("with_audit", "false".into())];
        let (_, data, _) = self.get(&format!("{BASE_URL}/drive/v1/files"), &params).await;
        let from_files = data
            .as_ref()
            .and_then(|d| d.get("files")?.as_array()?.first()?.get("parent_id").cloned())
            .and_then(|v| v.as_str().filter(|s| !s.is_empty()).map(String::from));
        if let Some(r) = from_files {
            self.st.lock().unwrap().root_id = Some(r.clone());
            return r;
        }
        let (code2, data2, _) = self.get(&format!("{BASE_URL}/drive/v1/about"), &[]).await;
        let from_about = data2.as_ref().and_then(|d| {
            str_of(d.get("quota").and_then(|q| q.get("root_id")))
                .or_else(|| str_of(d.get("drive").and_then(|q| q.get("root_id"))))
        });
        if let Some(r) = from_about {
            self.st.lock().unwrap().root_id = Some(r.clone());
            return r;
        }
        // Không tra được ID nhưng restore vào "root" vẫn chạy: lưu lại để khỏi tốn request
        if code2 == 200 {
            self.st.lock().unwrap().root_id = Some("root".into());
        }
        "root".into()
    }

    fn extract_error(data: &Option<Value>, fallback: &str) -> String {
        let Some(Value::Object(d)) = data else { return fallback.into() };
        let parts: Vec<String> = ["error", "error_description", "message"]
            .iter()
            .filter_map(|k| d.get(*k))
            .filter(|v| !v.is_null() && v.as_str() != Some("") && v.as_bool() != Some(false))
            .map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))
            .collect();
        if parts.is_empty() {
            fallback.into()
        } else {
            parts.join(" | ")
        }
    }

    /// Lưu file từ share vào drive của account rồi chờ task xong. Ok(file_id mới) / Err(lỗi).
    pub async fn restore_and_poll(&self, share_id: &str, file_id: &str, pass_token: &str) -> Result<String, String> {
        let root_id = self.get_root_folder_id().await;
        let payload = json!({
            "share_id": share_id,
            "pass_code_token": pass_token,
            "file_ids": [file_id],
            "to_parent_id": root_id,
            "params": {"trace_file_ids": file_id},
        });
        let (code, data, _) = net::request(
            Method::POST,
            &format!("{BASE_URL}/drive/v1/share/restore"),
            &self.headers(),
            &[],
            Body::Json(payload),
            None,
        )
        .await;
        if code != 200 || data.is_none() {
            return Err(Self::extract_error(&data, &format!("http_{code}")));
        }
        let d = data.unwrap();
        let Some(task_id) = str_of(d.get("restore_task_id")).or_else(|| str_of(d.get("task_id"))) else {
            return Err("no_task_id".into());
        };
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (code, tdata, _) = self.get(&format!("{BASE_URL}/drive/v1/tasks/{task_id}"), &[]).await;
            let Some(t) = tdata.filter(|_| code == 200) else { continue };
            match t.get("phase").and_then(|p| p.as_str()).unwrap_or("") {
                "PHASE_TYPE_ERROR" => return Err(Self::extract_error(&Some(t), "task_error")),
                "PHASE_TYPE_COMPLETE" => {
                    return match parse_new_file_id(&t, file_id) {
                        Some(new_id) => {
                            self.track_temp_file(&new_id);
                            Ok(new_id)
                        }
                        None => Err("parse_failed".into()),
                    }
                }
                _ => {}
            }
        }
        Err("timeout".into())
    }

    /// Tìm file vừa sửa gần nhất trùng tên (và dung lượng nếu có) trên drive.
    pub async fn wait_for_file(&self, filename: &str, max_retries: u32, expected_size: Option<u64>) -> Option<String> {
        for attempt in 0..max_retries {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            // PikPak không cho lọc theo "name" (trả file_invalid_file_filters),
            // nên lấy các file mới sửa gần nhất rồi so tên tại chỗ
            let params = [
                ("thumbnail_size", "SIZE_MEDIUM".to_string()),
                ("limit", "50".to_string()),
                ("with_audit", "true".to_string()),
                ("order_by", "modified_time".to_string()),
                ("sort", "desc".to_string()),
            ];
            let (_, data, _) = self.get(&format!("{BASE_URL}/drive/v1/files"), &params).await;
            if let Some(files) = data.as_ref().and_then(|d| d.get("files")).and_then(|f| f.as_array()) {
                if let Some(f) = files.iter().find(|f| match_file(f, filename, expected_size)) {
                    if let Some(id) = str_of(f.get("id")) {
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    /// Link tải của file trong drive của account.
    pub async fn get_user_file_url(&self, file_id: &str, attempts: u32) -> Option<String> {
        for attempt in 0..attempts {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(1500)).await;
            }
            let (code, data, _) = self
                .get(&format!("{BASE_URL}/drive/v1/files/{file_id}"), &[("usage", "FETCH".into())])
                .await;
            if let Some(d) = &data {
                let url = str_of(d.pointer("/links/application~1octet-stream/url"))
                    .or_else(|| str_of(d.get("web_content_link")))
                    .or_else(|| str_of(d.get("download_url")))
                    .or_else(|| str_of(d.pointer("/medias/0/link/url")));
                if url.is_some() {
                    return url;
                }
            }
            if code == 401 || code == 403 {
                // Token hỏng: thử lại với cùng token chỉ tốn thời gian
                break;
            }
        }
        None
    }

    /// Ghi nhận file do tool tạo ra để GC dọn nếu lần này bị tắt ngang.
    pub fn track_temp_file(&self, file_id: &str) {
        ledger::add(&self.account_key(), file_id);
    }

    pub fn is_temp_file(&self, file_id: &str) -> bool {
        ledger::contains(&self.account_key(), file_id)
    }

    pub async fn delete_files(&self, ids: &[String]) -> bool {
        let ids: Vec<String> = ids.iter().filter(|i| !i.is_empty()).cloned().collect();
        if ids.is_empty() {
            return true;
        }
        let (code, _, _) = net::request(
            Method::POST,
            &format!("{BASE_URL}/drive/v1/files:batchDelete"),
            &self.headers(),
            &[],
            Body::Json(json!({ "ids": ids })),
            None,
        )
        .await;
        if code == 200 {
            ledger::remove(&self.account_key(), &ids);
        }
        code == 200
    }

    pub async fn delete_file(&self, id: &str) -> bool {
        self.delete_files(&[id.to_string()]).await
    }
}

fn parse_new_file_id(task: &Value, original: &str) -> Option<String> {
    let params = task.get("params").cloned().unwrap_or(Value::Null);
    // Trường có thể là JSON lồng trong chuỗi
    let decode = |v: &Value| match v {
        Value::String(s) => serde_json::from_str::<Value>(s).ok(),
        other => Some(other.clone()),
    };
    if let Some(trace) = params.get("trace_file_ids").filter(|v| !v.is_null()) {
        if let Some(id) = decode(trace).and_then(|m| str_of(m.get(original))) {
            return Some(id);
        }
    }
    if let Some(ids) = params.get("file_ids").filter(|v| !v.is_null()) {
        if let Some(id) = decode(ids).and_then(|l| str_of(l.get(0))) {
            return Some(id);
        }
    }
    str_of(params.get("file_id")).or_else(|| str_of(task.get("created_file_ids").and_then(|c| c.get(0))))
}

fn match_file(f: &Value, filename: &str, expected_size: Option<u64>) -> bool {
    if f.get("name").and_then(|n| n.as_str()) != Some(filename) {
        return false;
    }
    if f.get("trashed").and_then(|t| t.as_bool()).unwrap_or(false) {
        return false;
    }
    match expected_size {
        None => true,
        Some(sz) => int_of(f.get("size")) == Some(sz as i64),
    }
}

// ---------------------------------------------------------------------------
// Cây thư mục của link share
// ---------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub struct FileNode {
    pub name: String,
    pub id: String,
    pub path: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Tree {
    pub folders: Vec<Folder>,
    pub files: Vec<FileNode>,
}

#[derive(Clone, Debug)]
pub struct Folder {
    pub name: String,
    pub tree: Tree,
}

pub fn build_tree<'a>(
    api: &'a PikPakApi,
    files: Vec<Value>,
    parent: String,
    share_id: &'a str,
    pass_token: &'a str,
) -> BoxFuture<'a, Result<Tree, String>> {
    Box::pin(async move {
        let mut tree = Tree::default();
        for f in files {
            let name = str_of(f.get("name")).unwrap_or_else(|| "Unknown".into());
            let id = str_of(f.get("id")).unwrap_or_default();
            let size = int_of(f.get("size")).unwrap_or(0).max(0) as u64;
            let path = format!("{parent}/{name}").trim_matches('/').to_string();
            match f.get("kind").and_then(|k| k.as_str()).unwrap_or("") {
                "drive#folder" => {
                    let sub = api.get_folder_files(share_id, &id, pass_token).await?;
                    let children = build_tree(api, sub, path.clone(), share_id, pass_token).await?;
                    tree.folders.push(Folder { name, tree: children });
                }
                "drive#file" => tree.files.push(FileNode { name, id, path, size }),
                _ => {}
            }
        }
        Ok(tree)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captcha_sign_chains_md5_over_salts() {
        let l = PikPakLogin::new("u", "p", "dev");
        let mut base = format!("{CLIENT_ID}{CLIENT_VERSION}{PACKAGE_NAME}dev123");
        for s in SALTS {
            base = format!("{:x}", md5::compute(base + s));
        }
        assert_eq!(l.captcha_sign("123"), format!("1.{base}"));
        assert_eq!(l.captcha_sign("123").len(), 34);
    }

    #[test]
    fn parses_new_file_id_variants() {
        let t = json!({"params": {"trace_file_ids": "{\"src\": \"new1\"}"}});
        assert_eq!(parse_new_file_id(&t, "src").as_deref(), Some("new1"));
        let t = json!({"params": {"file_ids": "[\"new2\"]"}});
        assert_eq!(parse_new_file_id(&t, "src").as_deref(), Some("new2"));
        let t = json!({"params": {}, "created_file_ids": ["new3"]});
        assert_eq!(parse_new_file_id(&t, "src").as_deref(), Some("new3"));
        assert_eq!(parse_new_file_id(&json!({}), "src"), None);
    }

    #[test]
    fn match_file_checks_name_trash_and_size() {
        let f = json!({"name": "a.mp4", "size": "10", "trashed": false});
        assert!(match_file(&f, "a.mp4", Some(10)));
        assert!(!match_file(&f, "a.mp4", Some(11)));
        assert!(!match_file(&json!({"name": "a.mp4", "trashed": true}), "a.mp4", None));
    }
}
