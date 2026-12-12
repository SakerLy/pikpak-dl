//! Sổ ghi các file mà TOOL đã restore lên cloud, theo từng account (device_id).
//! Garbage Collector chỉ được xóa file có trong sổ này, để không bao giờ đụng
//! tới file riêng của người dùng nằm trong thư mục gốc PikPak.
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());

pub fn ledger_file() -> PathBuf {
    crate::config::BASE_DIR.join("cloud_temp.json")
}

fn load(path: &Path) -> Map<String, Value> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Map::new(),
        Err(e) => {
            log::error!("Không đọc được cloud ledger: {e}");
            return Map::new();
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => m.into_iter().filter(|(_, v)| v.is_array()).collect(),
        Ok(_) => Map::new(),
        Err(e) => {
            log::error!("Không đọc được cloud ledger: {e}");
            Map::new()
        }
    }
}

fn save(path: &Path, data: Map<String, Value>) {
    let data: Map<String, Value> = data
        .into_iter()
        .filter(|(_, v)| v.as_array().is_some_and(|a| !a.is_empty()))
        .collect();
    let tmp = path.with_extension("json.tmp");
    let res = serde_json::to_string_pretty(&Value::Object(data))
        .map_err(std::io::Error::other)
        .and_then(|t| std::fs::write(&tmp, t))
        .and_then(|_| std::fs::rename(&tmp, path));
    if let Err(e) = res {
        log::error!("Không ghi được cloud ledger: {e}");
    }
}

fn ids_of(m: &Map<String, Value>, key: &str) -> Vec<String> {
    m.get(key)
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

pub fn add_at(path: &Path, account_key: &str, file_id: &str) {
    if account_key.is_empty() || file_id.is_empty() {
        return;
    }
    let _g = LOCK.lock().unwrap();
    let mut data = load(path);
    let mut ids = ids_of(&data, account_key);
    if !ids.iter().any(|i| i == file_id) {
        ids.push(file_id.to_string());
        data.insert(account_key.into(), ids.into());
        save(path, data);
    }
}

pub fn remove_at(path: &Path, account_key: &str, file_ids: &[String]) {
    if account_key.is_empty() {
        return;
    }
    let _g = LOCK.lock().unwrap();
    let mut data = load(path);
    if !data.contains_key(account_key) {
        return;
    }
    let kept: Vec<String> = ids_of(&data, account_key).into_iter().filter(|i| !file_ids.contains(i)).collect();
    data.insert(account_key.into(), kept.into());
    save(path, data);
}

pub fn get_at(path: &Path, account_key: &str) -> Vec<String> {
    let _g = LOCK.lock().unwrap();
    ids_of(&load(path), account_key)
}

pub fn add(account_key: &str, file_id: &str) {
    add_at(&ledger_file(), account_key, file_id)
}

pub fn remove(account_key: &str, file_ids: &[String]) {
    remove_at(&ledger_file(), account_key, file_ids)
}

pub fn get(account_key: &str) -> Vec<String> {
    get_at(&ledger_file(), account_key)
}

pub fn contains(account_key: &str, file_id: &str) -> bool {
    get(account_key).iter().any(|i| i == file_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let p = std::env::temp_dir().join(format!("pp_ledger_{}.json", fastrand::u64(..)));
        add_at(&p, "dev1", "f1");
        add_at(&p, "dev1", "f1");
        add_at(&p, "dev1", "f2");
        assert_eq!(get_at(&p, "dev1"), vec!["f1", "f2"]);
        remove_at(&p, "dev1", &["f1".into()]);
        assert_eq!(get_at(&p, "dev1"), vec!["f2"]);
        remove_at(&p, "dev1", &["f2".into()]);
        assert!(get_at(&p, "dev1").is_empty());
        // Account không còn file nào thì bị bỏ khỏi sổ
        assert_eq!(std::fs::read_to_string(&p).unwrap().trim(), "{}");
        let _ = std::fs::remove_file(p);
    }
}
