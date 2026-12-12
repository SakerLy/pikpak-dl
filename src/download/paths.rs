use std::path::PathBuf;

const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

fn is_reserved(stem: &str) -> bool {
    let up = stem.to_uppercase();
    if RESERVED.contains(&up.as_str()) {
        return true;
    }
    let b = up.as_bytes();
    b.len() == 4 && (up.starts_with("COM") || up.starts_with("LPT")) && (b'1'..=b'9').contains(&b[3])
}

/// Tên file/thư mục hợp lệ trên Windows/Android/iOS, không thoát ra ngoài thư mục tải.
pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) || (c as u32) < 0x20 { '_' } else { c })
        .collect();
    let mut name = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if name.is_empty() || name == "." || name == ".." {
        name = "_".into();
    }
    if is_reserved(name.split('.').next().unwrap_or("")) {
        name = format!("_{name}");
    }
    // Giới hạn 200 byte để còn chỗ cho hậu tố .tmp/.ckpt
    while name.len() > 200 {
        match name.rfind('.') {
            Some(i) if i > 0 && name[i + 1..].chars().count() <= 10 => {
                let (stem, ext) = name.split_at(i);
                let mut stem = stem.to_string();
                stem.pop();
                name = format!("{stem}{ext}");
            }
            _ => {
                name.pop();
            }
        }
    }
    name
}

/// Thư mục con (đã làm sạch) từ đường dẫn "Thư mục/Con/file.ext" (luôn dùng "/").
pub fn safe_rel_dir(path: &str) -> PathBuf {
    let parts: Vec<&str> = path.split('/').collect();
    let dirs = &parts[..parts.len().saturating_sub(1)];
    dirs.iter().filter(|p| !p.is_empty()).map(|p| safe_name(p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(safe_name("phim: tập 1?.mp4"), "phim_ tập 1_.mp4");
        assert_eq!(safe_name(".."), "_");
        assert_eq!(safe_name(""), "_");
        assert_eq!(safe_name("CON.txt"), "_CON.txt");
        assert_eq!(safe_name("com1"), "_com1");
        assert_eq!(safe_name("name. "), "name");
    }

    #[test]
    fn limits_bytes_and_keeps_ext() {
        let out = safe_name(&format!("{}.mkv", "á".repeat(300)));
        assert!(out.len() <= 200);
        assert!(out.ends_with(".mkv"));
    }

    #[test]
    fn rel_dir_drops_filename_and_traversal() {
        let p = safe_rel_dir("../A/B:C/file.mp4");
        let parts: Vec<_> = p.iter().map(|x| x.to_string_lossy().to_string()).collect();
        assert_eq!(parts, ["_", "A", "B_C"]);
        assert_eq!(safe_rel_dir("file.mp4"), PathBuf::new());
    }
}
