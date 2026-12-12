# pikpak-dl

[English](README.md) | **Tiếng Việt**

> **Beta** — `0.1.0-beta.1`. Bản viết lại bằng Rust của [PikPakDownloader](https://github.com/SakerLy/PikPakDownloader), giao diện toàn màn hình trong terminal.

Tải file và thư mục từ link chia sẻ PikPak, mỗi file chia nhiều luồng, nhiều tài khoản chạy song song để cộng dồn tốc độ.

## Tính năng

- **Giao diện TUI toàn màn hình**: menu bên trái, bảng tiến độ trực tiếp, điều khiển hoàn toàn bằng bàn phím.
- **Nhiều link một lần**: dán nhiều link (cách nhau bằng dấu cách, dấu phẩy hoặc xuống dòng). Link có mật khẩu cũng tải được.
- **Chọn file trước khi tải**: tick từng file hoặc chọn tất cả, có hiện tổng dung lượng.
- **Tải nhiều luồng, tải tiếp được**: mỗi file chia thành nhiều đoạn tải song song. Số luồng tự tăng khi tốc độ còn lên và giảm khi server báo bận. Luồng rảnh chia đôi đoạn của luồng chậm để cuối file không bị chậm lại. App bị tắt hoặc mất điện giữa chừng thì lần sau tải tiếp từ chỗ dừng (file `.ckpt`).
- **Nhiều tài khoản**: thêm tài khoản phụ, mỗi tài khoản cộng thêm khoảng 11 MB/s. File từ 200 MB được tải cùng lúc từ tối đa 8 tài khoản. File kế tiếp được chuẩn bị sẵn trong lúc đang tải file trước. Tài khoản hỏng được báo rõ cách sửa.
- **Tự dọn file tạm**: file chép về cloud để lấy link tải được xóa sau khi xong. File còn sót từ lần chạy trước bị lỗi được dọn khi khởi động.
- **Proxy**: HTTP, HTTPS, SOCKS5. Có thể dán nguyên chuỗi proxy và kiểm tra ngay trong app.
- **Một file `.exe` duy nhất**: không cần cài Python hay thư viện nào.
- **Song ngữ** Tiếng Việt / English.

## Cài đặt

Tải `PikPakDownloader.exe` ở trang [Releases](https://github.com/SakerLy/pikpak-dl/releases), đặt vào một thư mục riêng rồi chạy.
`config.json`, `logs/`, `.cache/` và thư mục tải mặc định được tạo ngay cạnh file `.exe`.

Đang dùng bản Python? Chép file `.exe` vào cạnh `config.json` cũ là dùng tiếp được tài khoản và cài đặt cũ.

## Sử dụng

| Màn hình | Phím |
|---|---|
| Menu bên trái | `↑` `↓` hoặc `1`–`5` để chọn, `Enter` để vào, `Q` để thoát |
| **Tải xuống** | Dán link, `Tab` chuyển ô, `Enter` để phân tích |
| Chọn file | `Space` tick/bỏ tick, `A` chọn tất cả, `Enter` bắt đầu tải |
| Đang tải | `Q` hoặc `Esc` để hủy |
| Kết quả | `R` tải lại các file lỗi, `Enter` tải link mới |
| **Tài khoản** | `Enter` đăng nhập, `A` thêm tài khoản phụ, `D` xóa, `T` kiểm tra |
| **Cài đặt** | `Enter` sửa, `←` `→` đổi nhanh. Mọi thay đổi được lưu ngay |
| **Cache & Log** | `C` xóa cache, `O` mở thư mục log |

`Esc` luôn quay về menu, `Ctrl+C` thoát.

Lần đầu dùng: vào **Tài khoản**, chọn dòng `MAIN` và đăng nhập. Muốn nhanh hơn thì thêm tài khoản phụ.

### Cài đặt chính

| Mục | Mặc định | Ý nghĩa |
|---|---|---|
| Luồng mỗi file | 8 | Số kết nối ban đầu cho một file (1–64) |
| File cùng lúc | 3 | Số file tải song song (1–32) |
| Timeout | 30s | Thời gian chờ mỗi request |
| Premium Transfer Mode | Tắt | Tắt: chỉ chép video/zip/rar/iso lên cloud trước khi tải. Bật: chép mọi loại file |

## Build từ mã nguồn

Cần [Rust](https://rustup.rs) 1.80 trở lên.

```powershell
cargo build --release
```

File chạy nằm ở `target/release/PikPakDownloader.exe`.

```powershell
cargo test
```

## Khác với bản Python

- Giao diện TUI toàn màn hình thay cho menu gõ số.
- Không tự cập nhật mã nguồn. Khi có bản mới, app hỏi để mở trang Releases. Bản beta cũng nhận được thông báo khi có beta mới.
- Proxy loại `https` có kiểm tra chứng chỉ của proxy.

## Giấy phép

[GPL-3.0](LICENSE)
