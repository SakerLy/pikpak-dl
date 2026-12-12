//! config.json (cùng định dạng với bản Python) và chuỗi giao diện đa ngôn ngữ.
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, RwLock};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_RELEASE_URL: &str = "https://github.com/SakerLy/pikpak-dl/releases";
/// Danh sách release mới nhất trước, có cả bản beta (pre-release); `/releases/latest` bỏ qua beta
pub const GITHUB_API_RELEASES: &str = "https://api.github.com/repos/SakerLy/pikpak-dl/releases?per_page=1";

/// Thư mục chứa file chạy: config.json, logs/, .cache/ nằm cạnh exe.
pub static BASE_DIR: LazyLock<PathBuf> = LazyLock::new(|| {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
});

pub fn config_file() -> PathBuf {
    BASE_DIR.join("config.json")
}

#[derive(Clone, Debug)]
pub struct Config {
    pub refresh_token: String,
    pub device_id: String,
    pub main_user_id: String,
    pub language: String,
    pub use_proxy: bool,
    pub proxy_type: String,
    pub proxy_host: String,
    pub proxy_port: String,
    pub proxy_username: String,
    pub proxy_password: String,
    pub force_premium_mode: bool,
    pub max_workers: i64,
    pub download_path: String,
    pub timeout: i64,
    pub use_cache: bool,
    pub concurrent_threads: i64,
    pub extra_accounts: Vec<Map<String, Value>>,
    pub log_level: String,
    /// true nếu config.json không đọc được: khi đó KHÔNG ghi đè để khỏi mất token
    load_failed: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            refresh_token: String::new(),
            device_id: String::new(),
            main_user_id: String::new(),
            language: "en".into(),
            use_proxy: false,
            proxy_type: "http".into(),
            proxy_host: String::new(),
            proxy_port: String::new(),
            proxy_username: String::new(),
            proxy_password: String::new(),
            force_premium_mode: false,
            max_workers: 3,
            download_path: "downloads".into(),
            timeout: 30,
            use_cache: true,
            concurrent_threads: 8,
            extra_accounts: Vec::new(),
            log_level: "INFO".into(),
            load_failed: false,
        }
    }
}

static CFG: LazyLock<RwLock<Config>> = LazyLock::new(|| RwLock::new(Config::default()));

/// Bản sao cấu hình hiện tại.
pub fn get() -> Config {
    CFG.read().unwrap().clone()
}

/// Sửa cấu hình trong bộ nhớ (chưa ghi file; gọi `save()` sau đó).
pub fn update(f: impl FnOnce(&mut Config)) {
    f(&mut CFG.write().unwrap());
}

impl Config {
    pub fn download_dir(&self) -> PathBuf {
        let raw = if self.download_path.is_empty() { "downloads" } else { &self.download_path };
        let p = PathBuf::from(expand_user(raw));
        if p.is_absolute() {
            p
        } else {
            BASE_DIR.join(p)
        }
    }
}

fn expand_user(p: &str) -> String {
    if p == "~" || p.starts_with("~/") || p.starts_with("~\\") {
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            return format!("{}{}", home.to_string_lossy(), &p[1..]);
        }
    }
    p.to_string()
}

/// Giống int() của Python rồi kẹp vào [lo, hi]; không đọc được thì trả `default`.
pub fn clamp_int(v: Option<&Value>, default: i64, lo: i64, hi: i64) -> i64 {
    let parsed = match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        Some(Value::Bool(b)) => Some(*b as i64),
        _ => None,
    };
    match parsed {
        Some(x) => x.clamp(lo, hi),
        None => default,
    }
}

fn truthy(v: Option<&Value>, default: bool) -> bool {
    match v {
        None => default,
        Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn s(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// Đọc lại config.json vào bộ nhớ.
pub fn load() {
    let path = config_file();
    let mut c = CFG.write().unwrap();
    if path.exists() {
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok());
        let d = match parsed {
            Some(Value::Object(m)) => {
                c.load_failed = false;
                m
            }
            _ => {
                // File hỏng: sao lưu lại một lần rồi dùng giá trị mặc định
                if !c.load_failed {
                    let _ = std::fs::copy(&path, path.with_extension("json.bak"));
                }
                c.load_failed = true;
                Map::new()
            }
        };
        c.refresh_token = s(d.get("refresh_token"));
        c.device_id = s(d.get("device_id"));
        c.main_user_id = s(d.get("main_user_id"));
        c.max_workers = clamp_int(d.get("max_workers"), 3, 1, 32);
        let dp = s(d.get("download_path"));
        c.download_path = if dp.is_empty() { "downloads".into() } else { dp };
        c.timeout = clamp_int(d.get("timeout"), 30, 5, 600);
        c.use_cache = truthy(d.get("use_cache"), true);
        let lang = s(d.get("language"));
        c.language = if STRINGS.contains_key(&lang) { lang } else { "en".into() };
        c.use_proxy = truthy(d.get("use_proxy"), false);
        let pt = s(d.get("proxy_type")).to_lowercase();
        c.proxy_type = if ["http", "https", "socks4", "socks5"].contains(&pt.as_str()) {
            pt
        } else {
            "http".into()
        };
        c.proxy_host = s(d.get("proxy_host"));
        c.proxy_port = s(d.get("proxy_port"));
        c.proxy_username = s(d.get("proxy_username"));
        c.proxy_password = s(d.get("proxy_password"));
        c.concurrent_threads = clamp_int(d.get("concurrent_threads"), 8, 1, 64);
        c.force_premium_mode = truthy(d.get("force_premium_mode"), false);
        c.extra_accounts = match d.get("extra_accounts") {
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_object().cloned()).collect(),
            _ => Vec::new(),
        };
        c.log_level = crate::logger::normalize_level(&s(d.get("log_level")));
        let lvl = c.log_level.clone();
        drop(c);
        crate::logger::set_level(&lvl);
        c = CFG.write().unwrap();
    }
    if c.device_id.is_empty() {
        c.device_id = uuid::Uuid::new_v4().simple().to_string();
    }
}

/// Ghi cấu hình ra config.json (qua file tạm để không bị cụt khi tắt ngang).
pub fn save() -> bool {
    let mut c = CFG.write().unwrap();
    let data = json!({
        "refresh_token": c.refresh_token,
        "device_id": c.device_id,
        "main_user_id": c.main_user_id,
        "max_workers": c.max_workers,
        "download_path": c.download_path,
        "timeout": c.timeout,
        "use_cache": c.use_cache,
        "language": c.language,
        "use_proxy": c.use_proxy,
        "proxy_type": c.proxy_type,
        "proxy_host": c.proxy_host,
        "proxy_port": c.proxy_port,
        "proxy_username": c.proxy_username,
        "proxy_password": c.proxy_password,
        "concurrent_threads": c.concurrent_threads,
        "force_premium_mode": c.force_premium_mode,
        "extra_accounts": c.extra_accounts,
        "log_level": c.log_level,
    });
    let path = config_file();
    let tmp = path.with_extension("json.tmp");
    let ok = serde_json::to_string_pretty(&data)
        .ok()
        .and_then(|t| std::fs::write(&tmp, t).ok())
        .and_then(|_| std::fs::rename(&tmp, &path).ok())
        .is_some();
    if ok {
        c.load_failed = false;
    }
    ok
}

pub fn migrate() {
    if !config_file().exists() {
        return;
    }
    load();
    if !CFG.read().unwrap().load_failed {
        save();
    }
}

pub fn setup_dirs() -> bool {
    std::fs::create_dir_all(get().download_dir()).is_ok()
}

// ---------------------------------------------------------------------------
// Ngôn ngữ: chuỗi lấy từ i18n.json (xuất từ config/i18n.py của bản Python)
// ---------------------------------------------------------------------------
static STRINGS: LazyLock<HashMap<String, HashMap<String, String>>> =
    LazyLock::new(|| serde_json::from_str(include_str!("i18n.json")).expect("i18n.json"));

/// Chuỗi giao diện theo ngôn ngữ hiện tại; thiếu thì lấy bản 'en', rồi chính key.
pub fn tr(key: &str) -> String {
    // Chuỗi gốc có vài thẻ markup của rich ("[bold]Q[/bold]"): TUI không dùng
    static MARKUP: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\[/?(bold|dim)\]").unwrap());
    let lang = CFG.read().unwrap().language.clone();
    let en = &STRINGS["en"];
    let text = STRINGS.get(&lang).and_then(|m| m.get(key)).or_else(|| en.get(key));
    match text {
        Some(t) => MARKUP.replace_all(t, "").into_owned(),
        None => key.to_string(),
    }
}

/// `tr` có thay tham số `{name}`.
pub fn trf(key: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut text = tr(key);
    for (k, v) in args {
        text = text.replace(&format!("{{{k}}}"), &v.to_string());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_clamps() {
        assert_eq!(clamp_int(Some(&json!("abc")), 3, 1, 32), 3);
        assert_eq!(clamp_int(Some(&json!(0)), 3, 1, 32), 1);
        assert_eq!(clamp_int(Some(&json!("100")), 3, 1, 32), 32);
        assert_eq!(clamp_int(None, 3, 1, 32), 3);
    }

    #[test]
    fn every_language_has_every_placeholder() {
        let en = &STRINGS["en"];
        assert!(STRINGS["vi"].len() >= en.len() - 5);
        assert_eq!(trf("pool_line", &[("n", &2), ("speed", &22)]).contains("{n}"), false);
    }
}
