//! Kiểm tra bản mới trên GitHub Releases và mở trang tải.
use std::time::Duration;

use std::cmp::Ordering;

use crate::config::{APP_VERSION, GITHUB_API_RELEASES, GITHUB_RELEASE_URL};

pub struct UpdateInfo {
    pub tag: String,
    pub url: String,
    pub body: String,
}

/// Phiên bản kiểu semver "a.b.c" hoặc "a.b.c-beta.N". None nếu phần số không đọc được.
fn parse_version(v: &str) -> Option<(Vec<u64>, Option<Vec<String>>)> {
    let (core, pre) = match v.trim().split_once('-') {
        Some((c, p)) => (c, Some(p.split('.').map(String::from).collect())),
        None => (v.trim(), None),
    };
    let nums = core.split('.').map(|x| x.parse::<u64>().ok()).collect::<Option<Vec<_>>>()?;
    Some((nums, pre))
}

fn cmp_pre(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(m), Ok(n)) => m.cmp(&n),
            _ => x.cmp(y),
        };
        if o.is_ne() {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// `remote` mới hơn `local`? Bản chính thức mới hơn bản beta cùng số (0.1.0 > 0.1.0-beta.3).
pub fn is_newer_version(remote: &str, local: &str) -> bool {
    let (Some((rn, rp)), Some((ln, lp))) = (parse_version(remote), parse_version(local)) else {
        return false;
    };
    match rn.cmp(&ln) {
        Ordering::Equal => match (rp, lp) {
            (None, Some(_)) => true,
            (Some(r), Some(l)) => cmp_pre(&r, &l).is_gt(),
            _ => false,
        },
        o => o.is_gt(),
    }
}

pub fn open_browser(url: &str) {
    #[cfg(windows)]
    let r = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(e) = r {
        log::warn!("Không mở được trình duyệt ({url}): {e}");
    }
}

/// Bản release mới hơn bản đang chạy, nếu có.
pub async fn check_for_updates() -> Option<UpdateInfo> {
    let r = reqwest::Client::new()
        .get(GITHUB_API_RELEASES)
        // GitHub API từ chối request không có User-Agent
        .header("User-Agent", "PikPakDownloader")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    let list: serde_json::Value = r.json().await.ok()?;
    let data = list.get(0)?;
    let s = |k: &str| data.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from);
    let tag = s("tag_name").unwrap_or_else(|| "0.0.0".into()).trim_start_matches('v').to_string();
    if !is_newer_version(&tag, APP_VERSION) {
        return None;
    }
    log::info!("Có bản mới v{tag}");
    Some(UpdateInfo {
        tag,
        url: s("html_url").unwrap_or_else(|| GITHUB_RELEASE_URL.into()),
        body: s("body").unwrap_or_else(|| "No description".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::is_newer_version;

    #[test]
    fn versions() {
        assert!(is_newer_version("0.0.10", "0.0.9"));
        assert!(is_newer_version("0.1", "0.0.9"));
        assert!(!is_newer_version("0.0.9", "0.0.9"));
        assert!(!is_newer_version("0.0.8", "0.0.9"));
        assert!(is_newer_version("0.1.0", "0.1.0-beta.1"));
        assert!(is_newer_version("0.1.0-beta.2", "0.1.0-beta.1"));
        assert!(is_newer_version("0.1.0-beta.10", "0.1.0-beta.9"));
        assert!(!is_newer_version("0.1.0-beta.1", "0.1.0"));
        assert!(!is_newer_version("0.1.0-beta.1", "0.1.0-beta.1"));
        assert!(!is_newer_version("x.y", "0.0.9"));
    }
}
