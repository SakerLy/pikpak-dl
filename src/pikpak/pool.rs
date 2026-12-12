//! Pool nhiều account PikPak: account chính + extra_accounts, chia file xoay vòng.
use std::sync::{Arc, LazyLock, Mutex};

use crate::config;
use crate::pikpak::api::PikPakApi;

#[derive(Clone)]
pub struct Slot {
    pub index: usize,
    pub api: Arc<PikPakApi>,
    pub ready: bool,
    pub error: String,
}

#[derive(Default)]
pub struct AccountPool {
    inner: Mutex<(Vec<Slot>, usize)>,
}

static POOL: LazyLock<AccountPool> = LazyLock::new(AccountPool::default);

pub fn get_pool() -> &'static AccountPool {
    &POOL
}

pub async fn reload_pool() -> usize {
    POOL.load().await
}

impl AccountPool {
    pub async fn load(&self) -> usize {
        config::load();
        let c = config::get();
        let mut apis = Vec::new();
        if !c.refresh_token.is_empty() {
            apis.push((0, Arc::new(PikPakApi::for_slot(0, &c.refresh_token, &c.device_id))));
        }
        for (i, acc) in c.extra_accounts.iter().enumerate() {
            let get = |k: &str| acc.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let rt = get("refresh_token");
            if !rt.is_empty() {
                apis.push((i + 1, Arc::new(PikPakApi::for_slot(i + 1, &rt, &get("device_id")))));
            }
        }
        let results = futures::future::join_all(apis.iter().map(|(_, a)| a.refresh_token())).await;
        let slots: Vec<Slot> = apis
            .into_iter()
            .zip(results)
            .map(|((index, api), ok)| {
                let error = if ok {
                    String::new()
                } else {
                    let e = api.last_error();
                    if e.is_empty() { "Token refresh failed".into() } else { e }
                };
                Slot { index, api, ready: ok, error }
            })
            .collect();
        let ready = slots.iter().filter(|s| s.ready).count();
        *self.inner.lock().unwrap() = (slots, 0);
        log::info!("Account pool loaded: {ready} ready");
        ready
    }

    /// Các account không xác thực được ở lần load gần nhất.
    pub fn failed(&self) -> Vec<Slot> {
        self.inner.lock().unwrap().0.iter().filter(|s| !s.ready).cloned().collect()
    }

    pub fn slot_by_index(&self, index: usize) -> Option<Slot> {
        self.inner.lock().unwrap().0.iter().find(|s| s.index == index).cloned()
    }

    pub fn size(&self) -> usize {
        self.inner.lock().unwrap().0.iter().filter(|s| s.ready).count()
    }

    pub fn all_apis(&self) -> Vec<Arc<PikPakApi>> {
        self.inner.lock().unwrap().0.iter().filter(|s| s.ready).map(|s| s.api.clone()).collect()
    }

    /// Account kế tiếp theo vòng tròn.
    pub fn acquire(&self) -> Option<Arc<PikPakApi>> {
        let mut g = self.inner.lock().unwrap();
        let ready: Vec<Arc<PikPakApi>> = g.0.iter().filter(|s| s.ready).map(|s| s.api.clone()).collect();
        if ready.is_empty() {
            return None;
        }
        let idx = g.1 % ready.len();
        g.1 = (g.1 + 1) % ready.len();
        Some(ready[idx].clone())
    }
}
