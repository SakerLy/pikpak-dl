//! Trạng thái kết thúc của từng file trên bảng tiến độ.

pub const DONE_STATUS: &str = "Done";
pub const SKIP_STATUS: &str = "Skipped";
// Trạng thái kết thúc lỗi (so bằng starts_with vì có dạng "Err 403")
const FAIL_STATUSES: [&str; 9] =
    ["Failed", "Restore Fail", "No Link", "No URL", "Auth Fail", "Err ", "Error", "Disk Full", "Disk Error"];

pub fn is_good(s: &str) -> bool {
    s == DONE_STATUS || s == SKIP_STATUS
}

pub fn is_fail(s: &str) -> bool {
    FAIL_STATUSES.iter().any(|f| s.starts_with(f))
}
