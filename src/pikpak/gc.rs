//! Dọn các file tạm mà tool đã restore lên cloud nhưng chưa kịp xóa (tắt ngang,
//! mất mạng...). Chỉ xóa file có trong cloud ledger — không đụng file của người dùng.
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use serde_json::json;

use crate::net::{self, Body};
use crate::pikpak::api::{PikPakApi, BASE_URL};
use crate::pikpak::{ledger, pool};

const BATCH_SIZE: usize = 50;
const MAX_CONCURRENT: usize = 3;

pub async fn run() -> usize {
    let apis = pool::get_pool().all_apis();
    if apis.is_empty() {
        log::info!("Garbage Collector: Không có tài khoản nào sẵn sàng.");
        return 0;
    }
    if !apis.iter().any(|a| !ledger::get(&a.account_key()).is_empty()) {
        return 0;
    }
    let none = HashSet::new();
    let jobs = apis.iter().enumerate().map(|(i, api)| {
        let name = if i == 0 { "MAIN".to_string() } else { format!("EXTRA_{i}") };
        let none = &none;
        async move { clean_account(api, &name, none).await }
    });
    futures::future::join_all(jobs).await.into_iter().sum()
}

pub async fn clean_account(api: &Arc<PikPakApi>, acc_name: &str, exclude: &HashSet<String>) -> usize {
    let key = api.account_key();
    let temp_ids: Vec<String> = ledger::get(&key).into_iter().filter(|i| !exclude.contains(i)).collect();
    if temp_ids.is_empty() {
        return 0;
    }
    log::info!("[{acc_name}] Có {} file tạm của tool còn trên cloud. Đang dọn dẹp...", temp_ids.len());
    let sem = tokio::sync::Semaphore::new(MAX_CONCURRENT);
    let batches: Vec<Vec<String>> = temp_ids.chunks(BATCH_SIZE).map(|c| c.to_vec()).collect();
    let jobs = batches.iter().map(|batch| {
        let (sem, key) = (&sem, &key);
        async move {
            let _p = sem.acquire().await.ok()?;
            for attempt in 0..3u64 {
                let (code, _, _) = net::request(
                    Method::POST,
                    &format!("{BASE_URL}/drive/v1/files:batchDelete"),
                    &api.headers(),
                    &[],
                    Body::Json(json!({ "ids": batch })),
                    None,
                )
                .await;
                match code {
                    200 => {
                        ledger::remove(key, batch);
                        return Some(batch.len());
                    }
                    429 | 503 => tokio::time::sleep(Duration::from_secs(2 * (attempt + 1))).await,
                    400 | 404 => {
                        // File đã bị xóa từ trước: bỏ khỏi sổ để khỏi thử mãi
                        ledger::remove(key, batch);
                        return None;
                    }
                    _ => return None,
                }
            }
            None
        }
    });
    let freed: usize = futures::future::join_all(jobs).await.into_iter().flatten().sum();
    if freed > 0 {
        log::info!("[{acc_name}] Đã xóa {freed} file tạm.");
    }
    freed
}
