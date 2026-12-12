# pikpak-dl

**English** | [Tiếng Việt](README.vi.md)

> **Beta** — `0.1.0-beta.1`. A Rust rewrite of [PikPakDownloader](https://github.com/SakerLy/PikPakDownloader) with a full-screen terminal UI.

Download files and folders from PikPak share links. Each file is split across many connections, and several accounts run in parallel to add up their speed.

## Features

- **Full-screen TUI**: sidebar menu, live progress table, fully keyboard-driven.
- **Many links at once**: paste several links (separated by spaces, commas or new lines). Password-protected links work too.
- **Pick files before downloading**: tick single files or select all, with the total size shown.
- **Multi-connection, resumable downloads**: each file is split into ranges downloaded in parallel. The connection count grows while speed keeps rising and drops when the server reports it is busy. Idle connections take over half of a slow connection's range, so the end of a file does not slow down. If the app is closed or the power goes out, the next run resumes where it stopped (`.ckpt` file).
- **Multiple accounts**: add extra accounts; each adds about 11 MB/s. Files of 200 MB or more are downloaded from up to 8 accounts at once. The next file is prepared while the current ones download. Broken accounts are reported with how to fix them.
- **Cleans up after itself**: files copied to your cloud to get a download link are deleted when done. Leftovers from a failed earlier run are removed at startup.
- **Proxy**: HTTP, HTTPS, SOCKS5. Paste a full proxy string and test it inside the app.
- **Single `.exe`**: no Python or libraries to install.
- **Bilingual**: English / Tiếng Việt.

## Install

Download `PikPakDownloader.exe` from [Releases](https://github.com/SakerLy/pikpak-dl/releases), put it in its own folder and run it.
`config.json`, `logs/`, `.cache/` and the default download folder are created next to the `.exe`.

Coming from the Python version? Put the `.exe` next to your old `config.json` to keep your accounts and settings.

## Usage

| Screen | Keys |
|---|---|
| Sidebar | `↑` `↓` or `1`–`5` to choose, `Enter` to open, `Q` to quit |
| **Download** | Paste links, `Tab` to switch fields, `Enter` to analyze |
| Pick files | `Space` toggle, `A` select all, `Enter` start |
| Downloading | `Q` or `Esc` to cancel |
| Result | `R` retry failed files, `Enter` new download |
| **Accounts** | `Enter` log in, `A` add extra account, `D` remove, `T` test |
| **Settings** | `Enter` edit, `←` `→` quick change. Changes are saved at once |
| **Cache & Logs** | `C` clear cache, `O` open log folder |

`Esc` always goes back to the sidebar, `Ctrl+C` quits.

First run: open **Accounts**, select the `MAIN` row and log in. Add extra accounts for more speed.

### Main settings

| Setting | Default | Meaning |
|---|---|---|
| Threads per file | 8 | Starting connection count per file (1–64) |
| Concurrent files | 3 | Files downloaded in parallel (1–32) |
| Timeout | 30s | Timeout per request |
| Premium Transfer Mode | Off | Off: only video/zip/rar/iso are copied to the cloud before downloading. On: every file type is |

## Build from source

Needs [Rust](https://rustup.rs) 1.80 or newer.

```powershell
cargo build --release
```

The binary is `target/release/PikPakDownloader.exe`.

```powershell
cargo test
```

## Differences from the Python version

- Full-screen TUI instead of a numbered menu.
- No self-updating source code. When a new version is out, the app offers to open the Releases page. Beta builds are also told about newer betas.
- `https` proxies have their certificate checked.

## License

[GPL-3.0](LICENSE)
