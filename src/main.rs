mod cache;
mod config;
mod download;
mod logger;
mod net;
mod pikpak;
mod ui;
mod updater;

use std::sync::LazyLock;

/// Runtime chạy các tác vụ mạng; giao diện chạy trên luồng chính.
pub(crate) static RT: LazyLock<tokio::runtime::Runtime> =
    LazyLock::new(|| tokio::runtime::Runtime::new().expect("tokio runtime"));

fn main() {
    logger::init();
    log::info!("Starting PikPak Downloader");
    log::info!("Version {}", config::APP_VERSION);
    cache::init();
    config::migrate();
    config::load();
    config::setup_dirs();

    // ratatui::init() đã cài panic hook trả terminal về bình thường trước khi in lỗi
    if let Err(e) = std::panic::catch_unwind(ui::run) {
        let msg = e
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        log::error!("Unhandled panic: {msg}");
        log::logger().flush();
        println!("An unexpected error occurred:\n{msg}\nPress Enter to exit...");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    log::info!("Thoát chương trình");
    log::logger().flush();
}
