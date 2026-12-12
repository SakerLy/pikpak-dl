//! HTTP client dùng chung + cấu hình proxy (http/https/socks4/socks5).
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use reqwest::{Client, Method};
use serde_json::Value;

use crate::config::{self, tr, Config};

pub const PROXY_TYPES: [&str; 4] = ["http", "https", "socks4", "socks5"];

#[derive(Debug, PartialEq)]
pub struct ProxyInfo {
    pub ptype: Option<String>,
    pub host: String,
    pub port: String,
    pub username: String,
    pub password: String,
}

fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Giống urllib.parse.quote(s, safe="").
pub fn quote(s: &str) -> String {
    s.bytes()
        .map(|c| {
            if c.is_ascii_alphanumeric() || b"_.-~".contains(&c) {
                (c as char).to_string()
            } else {
                format!("%{c:02X}")
            }
        })
        .collect()
}

/// Tách "host:port" (có thể là [IPv6]:port).
fn split_host_port(addr: &str) -> (String, String) {
    if let Some(rest) = addr.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let port = rest[end + 1..].strip_prefix(':').unwrap_or("");
            return (rest[..end].to_string(), port.to_string());
        }
    }
    match addr.rfind(':') {
        Some(i) => (addr[..i].to_string(), addr[i + 1..].to_string()),
        None => (addr.to_string(), String::new()),
    }
}

/// Nhận các dạng proxy phổ biến:
/// `socks5://user:pass@host:port`, `user:pass@host:port`, `host:port`, `host:port:user:pass`.
pub fn parse_proxy_string(text: &str) -> Result<ProxyInfo, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("empty".into());
    }
    let scheme_re = regex::Regex::new(r"(?i)^([a-z0-9]+)://").unwrap();
    let (ptype, host, port, user, pwd);
    if let Some(m) = scheme_re.captures(text) {
        let mut t = m[1].to_lowercase();
        if t == "socks5h" {
            t = "socks5".into();
        }
        if t == "socks4a" {
            t = "socks4".into();
        }
        if !PROXY_TYPES.contains(&t.as_str()) {
            return Err(format!("unsupported type: {t}"));
        }
        let rest = &text[m[0].len()..];
        let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
        let (cred, addr) = match netloc.rfind('@') {
            Some(i) => (&netloc[..i], &netloc[i + 1..]),
            None => ("", netloc),
        };
        let (u, p) = cred.split_once(':').unwrap_or((cred, ""));
        (host, port) = split_host_port(addr);
        user = unquote(u);
        pwd = unquote(p);
        ptype = Some(t);
    } else if let Some(i) = text.rfind('@') {
        let (cred, addr) = (&text[..i], &text[i + 1..]);
        let (u, p) = cred.split_once(':').unwrap_or((cred, ""));
        (host, port) = split_host_port(addr);
        user = u.to_string();
        pwd = p.to_string();
        ptype = None;
    } else {
        let pieces: Vec<&str> = text.split(':').collect();
        match pieces.len() {
            2 => {
                (host, port, user, pwd) =
                    (pieces[0].into(), pieces[1].into(), String::new(), String::new())
            }
            4 => {
                (host, port, user, pwd) =
                    (pieces[0].into(), pieces[1].into(), pieces[2].into(), pieces[3].into())
            }
            _ => return Err("unrecognized format".into()),
        }
        ptype = None;
    }
    let host = host.trim().trim_matches(['[', ']']).to_string();
    let port: u32 = port.trim().parse().map_err(|_| "invalid port".to_string())?;
    if host.is_empty() || !(1..=65535).contains(&port) {
        return Err("invalid host/port".into());
    }
    Ok(ProxyInfo { ptype, host, port: port.to_string(), username: user, password: pwd })
}

pub fn is_enabled(c: &Config) -> bool {
    c.use_proxy && !c.proxy_host.trim().is_empty() && !c.proxy_port.trim().is_empty()
}

pub fn display_url(c: &Config, mask_password: bool) -> String {
    let ptype = if c.proxy_type.is_empty() { "http".to_string() } else { c.proxy_type.to_lowercase() };
    let mut auth = String::new();
    if !c.proxy_username.is_empty() {
        let pwd = if mask_password { "****".to_string() } else { quote(&c.proxy_password) };
        auth = format!("{}:{}@", quote(&c.proxy_username), pwd);
    }
    format!("{ptype}://{auth}{}:{}", c.proxy_host, c.proxy_port)
}

/// Proxy cho reqwest; DNS do proxy phân giải (socks5h/socks4a) như rdns=True của bản Python.
// shortcut: proxy loại https dùng chung kiểm tra chứng chỉ của client (bản Python bỏ qua
// chứng chỉ của proxy); nếu gặp proxy https tự ký thì cần thêm client riêng cho nó.
fn proxy_of(c: &Config) -> Option<reqwest::Proxy> {
    if !is_enabled(c) {
        return None;
    }
    let scheme = match c.proxy_type.as_str() {
        "socks5" => "socks5h",
        "socks4" => "socks4a",
        "https" => "https",
        _ => "http",
    };
    let auth = if c.proxy_username.is_empty() {
        String::new()
    } else {
        format!("{}:{}@", quote(&c.proxy_username), quote(&c.proxy_password))
    };
    let url = format!("{scheme}://{auth}{}:{}", c.proxy_host.trim(), c.proxy_port.trim());
    match reqwest::Proxy::all(&url) {
        Ok(p) => Some(p),
        Err(e) => {
            log::warn!("Proxy không hợp lệ ({}): {e}", display_url(c, true));
            None
        }
    }
}

fn proxy_sig(c: &Config) -> String {
    if is_enabled(c) {
        display_url(c, false)
    } else {
        String::new()
    }
}

type Cached = Mutex<Option<(String, Client)>>;
static API_CLIENT: LazyLock<Cached> = LazyLock::new(|| Mutex::new(None));
static DL_CLIENT: LazyLock<Cached> = LazyLock::new(|| Mutex::new(None));

fn cached(slot: &Cached, build: impl FnOnce(&Config) -> Client) -> Client {
    let c = config::get();
    let sig = proxy_sig(&c);
    let mut g = slot.lock().unwrap();
    match g.as_ref() {
        Some((s, client)) if *s == sig => client.clone(),
        _ => {
            let client = build(&c);
            *g = Some((sig, client.clone()));
            client
        }
    }
}

/// Client cho API PikPak (một connection pool dùng chung, đổi proxy thì tạo lại).
pub fn api_client() -> Client {
    cached(&API_CLIENT, |c| {
        let mut b = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(64);
        if let Some(p) = proxy_of(c) {
            b = b.proxy(p);
        }
        b.build().expect("http client")
    })
}

/// Client tải file: giữ kết nối keep-alive cho mọi file trong một lượt tải,
/// không giới hạn tổng thời gian, chỉ cắt khi kết nối/đọc bị treo.
pub fn dl_client() -> Client {
    cached(&DL_CLIENT, |c| {
        let mut b = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(c.timeout.max(60) as u64))
            .pool_idle_timeout(Duration::from_secs(60))
            .local_address(Some(std::net::Ipv4Addr::UNSPECIFIED.into()))
            // shortcut: không kiểm tra chứng chỉ của CDN file (giống bản Python); client này
            // không mang token đăng nhập, chỉ có URL file đã ký. Bỏ khi chứng chỉ CDN ổn định.
            .danger_accept_invalid_certs(true);
        if let Some(p) = proxy_of(c) {
            b = b.proxy(p);
        }
        b.build().expect("download client")
    })
}

pub enum Body {
    None,
    Json(Value),
    Form(Vec<(String, String)>),
}

pub type Headers = Vec<(String, String)>;

/// Một request API: trả (mã HTTP, JSON nếu đọc được, nội dung thô). Lỗi mạng → mã 0.
pub async fn request(
    method: Method,
    url: &str,
    headers: &Headers,
    params: &[(&str, String)],
    body: Body,
    timeout: Option<u64>,
) -> (u16, Option<Value>, String) {
    log::debug!("HTTP request {method} {url}");
    let total = timeout.unwrap_or_else(|| config::get().timeout as u64);
    let mut req = api_client().request(method.clone(), url).timeout(Duration::from_secs(total));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    if !params.is_empty() {
        req = req.query(params);
    }
    req = match body {
        Body::None => req,
        Body::Json(v) => req.json(&v),
        Body::Form(f) => req.form(&f),
    };
    let res = async {
        let r = req.send().await?;
        let status = r.status().as_u16();
        let text = r.text().await?;
        Ok::<_, reqwest::Error>((status, text))
    }
    .await;
    match res {
        Ok((status, text)) => {
            let data = if text.is_empty() { None } else { serde_json::from_str(&text).ok() };
            if status >= 400 {
                let head: String = text.chars().take(300).collect();
                log::debug!("HTTP {method} {url} -> {status}: {head}");
            }
            (status, data, text)
        }
        Err(e) => {
            // Lỗi mạng thường chỉ là tạm thời và được gọi lại, nên là WARNING
            let msg = error_chain(&e);
            log::warn!("HTTP request failed {method} {url}: {msg}");
            (0, None, msg)
        }
    }
}

/// Lỗi kèm toàn bộ nguyên nhân bên trong (reqwest chỉ in câu chung chung).
pub fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(inner) = src {
        s.push_str(": ");
        s.push_str(&inner.to_string());
        src = inner.source();
    }
    s
}

fn explain(e: &reqwest::Error) -> String {
    let err = error_chain(e);
    let low = err.to_lowercase();
    if err.contains("407") || low.contains("authentication") || (low.contains("auth") && low.contains("fail")) {
        return tr("px_err_auth");
    }
    if e.is_timeout() || low.contains("timeout") || low.contains("timed out") {
        return tr("px_err_timeout");
    }
    if low.contains("refused") || low.contains("cannot connect") || low.contains("dns") {
        return tr("px_err_refused");
    }
    if low.contains("ssl") || low.contains("tls") || low.contains("tunnel") || low.contains("connect") {
        return tr("px_err_tunnel");
    }
    err.chars().take(160).collect()
}

/// Kiểm tra proxy lần lượt HTTP → HTTPS → PikPak: list (tên bước, ok, chi tiết).
pub async fn test_proxy() -> Vec<(String, bool, String)> {
    let c = config::get();
    let Some(proxy) = proxy_of(&c) else {
        return vec![("Proxy".into(), false, tr("px_not_configured"))];
    };
    let client = match Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(10))
        .build()
    {
        Ok(cl) => cl,
        Err(e) => return vec![("Proxy".into(), false, error_chain(&e))],
    };
    let steps = [
        ("HTTP", "http://api.ipify.org?format=json"),
        ("HTTPS", "https://api.ipify.org?format=json"),
        ("PikPak", "https://api-drive.mypikpak.com/drive/v1/about"),
    ];
    let mut results = Vec::new();
    for (name, url) in steps {
        let t0 = Instant::now();
        match client.get(url).send().await {
            Ok(r) => {
                let status = r.status().as_u16();
                let body = r.text().await.unwrap_or_default();
                let ms = t0.elapsed().as_millis();
                if name == "PikPak" {
                    // Chưa gửi token nên 401 vẫn là kết nối thành công
                    results.push((name.into(), status < 500, format!("HTTP {status} · {ms} ms")));
                } else {
                    let ok = status == 200;
                    let ip = serde_json::from_str::<Value>(&body)
                        .ok()
                        .and_then(|v| v.get("ip").and_then(|x| x.as_str()).map(String::from))
                        .unwrap_or_else(|| body.chars().take(40).collect());
                    let detail = if ok { format!("IP {ip} · {ms} ms") } else { format!("HTTP {status}") };
                    results.push((name.into(), ok, detail));
                }
            }
            Err(e) => {
                results.push((name.into(), false, explain(&e)));
                // HTTP đã hỏng thì các bước sau chắc chắn hỏng, dừng sớm
                if name == "HTTP" {
                    break;
                }
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> (Option<String>, String, String, String, String) {
        let d = parse_proxy_string(s).unwrap();
        (d.ptype, d.host, d.port, d.username, d.password)
    }

    #[test]
    fn parses_proxy_strings() {
        let s = |x: &str| x.to_string();
        assert_eq!(t("socks5://u:p%40ss@1.2.3.4:1080"), (Some(s("socks5")), s("1.2.3.4"), s("1080"), s("u"), s("p@ss")));
        assert_eq!(t("socks5h://h:1"), (Some(s("socks5")), s("h"), s("1"), s(""), s("")));
        assert_eq!(t("u:p@ss@host:8080"), (None, s("host"), s("8080"), s("u"), s("p@ss")));
        assert_eq!(t("host:3128"), (None, s("host"), s("3128"), s(""), s("")));
        assert_eq!(t("host:3128:u:p"), (None, s("host"), s("3128"), s("u"), s("p")));
        assert_eq!(t("socks5://[::1]:1080"), (Some(s("socks5")), s("::1"), s("1080"), s(""), s("")));
    }

    #[test]
    fn rejects_bad_proxy_strings() {
        for bad in ["", "ftp://h:1", "host", "host:99999", "a:b:c"] {
            assert!(parse_proxy_string(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn quote_roundtrip() {
        assert_eq!(quote("p@ss:w/rd"), "p%40ss%3Aw%2Frd");
        assert_eq!(unquote("p%40ss%3Aw%2Frd"), "p@ss:w/rd");
        assert_eq!(unquote("100%"), "100%");
    }
}
