# ytdlp-egui

Lightweight yt-dlp GUI built with Rust + egui. Single native window, no lag — yt-dlp runs as a
background subprocess and progress is streamed into the UI over a channel.

## Features

- Paste a video/playlist URL, pick quality (Best / 1080p / 720p / 480p / audio-only)
- Account cookies, two modes:
  - **Browser** — extracts cookies straight from Chrome / Edge / Firefox / Brave / Opera / Vivaldi / Chromium
    (`--cookies-from-browser`)
  - **cookies.txt** — point at a Netscape-format cookies file exported from a browser extension
- Auto-downloads `yt-dlp.exe` next to the app on first run (or uses one already on PATH)
- Live progress bar (percent / speed / ETA), cancel button, scrolling log, recent-files list
- Playlist support toggle (`--no-playlist` by default)

## Requirements

- **ffmpeg** is optional but recommended — needed for merging HD streams and MP3 extraction.
  Without it the app automatically falls back to best single-file formats.
- For browser cookie extraction on recent Chrome/Edge versions, fully close the browser before
  downloading or extraction may fail (app-bound encryption).

## Build

```sh
cargo build --release
```

The binary is `target/release/ytdlp-egui.exe`. Drop a `yt-dlp.exe` next to it, or let the app
download one automatically on first launch.

## CI

GitHub Actions builds the Windows release on every push to `main` (artifact) and creates a
GitHub Release with `ytdlp-egui-windows.zip` when you push a `v*` tag.
