#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

const YTDLP_RELEASE_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const BROWSERS: &[&str] = &["chrome", "edge", "firefox", "brave", "opera", "vivaldi", "chromium"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quality {
    Best,
    P1080,
    P720,
    P480,
    AudioOriginal,
    AudioMp3,
}

impl Quality {
    const ALL: [Quality; 6] = [
        Quality::Best,
        Quality::P1080,
        Quality::P720,
        Quality::P480,
        Quality::AudioOriginal,
        Quality::AudioMp3,
    ];

    fn label(self) -> &'static str {
        match self {
            Quality::Best => "Best (auto)",
            Quality::P1080 => "1080p",
            Quality::P720 => "720p",
            Quality::P480 => "480p",
            Quality::AudioOriginal => "Audio only (original)",
            Quality::AudioMp3 => "Audio only (MP3)",
        }
    }

    fn needs_ffmpeg(self) -> bool {
        matches!(
            self,
            Quality::Best | Quality::P1080 | Quality::P720 | Quality::P480 | Quality::AudioMp3
        )
    }

    fn args(self) -> Vec<String> {
        match self {
            Quality::Best => fmt("bv*+ba/b"),
            Quality::P1080 => fmt("bestvideo[height<=1080]+bestaudio/best[height<=1080]/b"),
            Quality::P720 => fmt("bestvideo[height<=720]+bestaudio/best[height<=720]/b"),
            Quality::P480 => fmt("bestvideo[height<=480]+bestaudio/best[height<=480]/b"),
            Quality::AudioOriginal => fmt("bestaudio/best"),
            Quality::AudioMp3 => vec![
                "-x".into(),
                "--audio-format".into(),
                "mp3".into(),
                "--audio-quality".into(),
                "0".into(),
                "-f".into(),
                "bestaudio/best".into(),
            ],
        }
    }

    fn fallback_args(self) -> Vec<String> {
        match self {
            Quality::AudioMp3 | Quality::AudioOriginal => fmt("bestaudio/best"),
            _ => fmt("b"),
        }
    }
}

fn fmt(f: &str) -> Vec<String> {
    vec!["-f".to_string(), f.to_string()]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CookieMode {
    None,
    Browser,
    File,
}

impl CookieMode {
    const ALL: [CookieMode; 3] = [CookieMode::None, CookieMode::Browser, CookieMode::File];

    fn label(self) -> &'static str {
        match self {
            CookieMode::None => "None",
            CookieMode::Browser => "Browser",
            CookieMode::File => "cookies.txt",
        }
    }
}

enum Msg {
    Line(String),
    Status(String),
    FoundYtdlp(String),
    FailedYtdlp(String),
    FfmpegOk(bool),
}

struct App {
    url: String,
    quality: Quality,
    cookie_mode: CookieMode,
    browser: usize,
    cookies_path: String,
    outdir: String,
    playlist: bool,
    ytdlp: Option<String>,
    ffmpeg_ok: bool,
    downloading: bool,
    cancelling: bool,
    progress: f32,
    speed: String,
    eta: String,
    current_file: String,
    saved: Vec<String>,
    status: String,
    log: String,
    rx: Receiver<Msg>,
    child: Option<Child>,
    tx: Sender<Msg>,
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([780.0, 660.0])
            .with_min_inner_size([560.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "yt-dlp downloader",
        options,
        Box::new(|_cc| Ok(Box::new(App::new()))),
    )
}

impl App {
    fn new() -> Self {
        let (tx, rx) = channel();
        let app = App {
            url: String::new(),
            quality: Quality::Best,
            cookie_mode: CookieMode::None,
            browser: 0,
            cookies_path: String::new(),
            outdir: default_outdir(),
            playlist: false,
            ytdlp: None,
            ffmpeg_ok: false,
            downloading: false,
            cancelling: false,
            progress: 0.0,
            speed: String::new(),
            eta: String::new(),
            current_file: String::new(),
            saved: Vec::new(),
            status: "idle".to_string(),
            log: String::new(),
            rx,
            child: None,
            tx: tx.clone(),
        };
        locate_worker(tx.clone());
        thread::spawn(move || {
            let ok = hidden_command("ffmpeg")
                .arg("-version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            let _ = tx.send(Msg::FfmpegOk(ok));
        });
        app
    }

    fn push_log(&mut self, line: &str) {
        self.log.push_str(line);
        self.log.push('\n');
        while self.log.len() > 300_000 {
            match self.log.find('\n') {
                Some(i) => {
                    self.log.drain(..=i);
                }
                None => {
                    self.log.clear();
                    break;
                }
            }
        }
    }

    fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Line(line) => {
                if let Some((pct, speed, eta)) = parse_progress(&line) {
                    self.progress = pct;
                    self.speed = speed;
                    self.eta = eta;
                } else {
                    if let Some(name) = line.strip_prefix("[download] Destination: ") {
                        self.current_file = name.trim().to_string();
                    }
                    self.push_log(&line);
                }
            }
            Msg::Status(s) => self.push_log(&s),
            Msg::FoundYtdlp(p) => {
                self.push_log(&format!("[app] yt-dlp ready: {p}"));
                self.ytdlp = Some(p);
            }
            Msg::FailedYtdlp(e) => {
                self.push_log(&format!("[app] yt-dlp unavailable: {e}"));
                self.status = "yt-dlp missing".to_string();
            }
            Msg::FfmpegOk(ok) => {
                self.ffmpeg_ok = ok;
                self.push_log(if ok {
                    "[app] ffmpeg found"
                } else {
                    "[app] ffmpeg NOT found - HD merge and MP3 will use fallback formats"
                });
            }
        }
    }

    fn start_download(&mut self) {
        let Some(prog) = self.ytdlp.clone() else {
            self.push_log("[app] yt-dlp is not ready yet");
            return;
        };
        let url = self.url.trim().to_string();
        if url.is_empty() {
            return;
        }

        let mut args: Vec<String> = vec![
            "--newline".to_string(),
            "-P".to_string(),
            self.outdir.clone(),
        ];
        match self.cookie_mode {
            CookieMode::None => {}
            CookieMode::Browser => {
                args.push("--cookies-from-browser".to_string());
                args.push(BROWSERS[self.browser].to_string());
            }
            CookieMode::File => {
                let p = self.cookies_path.trim().to_string();
                if p.is_empty() {
                    self.push_log("[app] cookies.txt path is empty");
                    return;
                }
                args.push("--cookies".to_string());
                args.push(p);
            }
        }
        if self.ffmpeg_ok || !self.quality.needs_ffmpeg() {
            args.extend(self.quality.args());
        } else {
            self.push_log("[app] ffmpeg not found - using fallback format (best single file)");
            args.extend(self.quality.fallback_args());
        }
        if !self.playlist {
            args.push("--no-playlist".to_string());
        }
        args.push(url);

        self.push_log(&format!("[app] $ {prog} {}", args.join(" ")));
        let mut cmd = hidden_command(&prog);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                if let Some(out) = child.stdout.take() {
                    pipe_reader(out, self.tx.clone());
                }
                if let Some(err) = child.stderr.take() {
                    pipe_reader(err, self.tx.clone());
                }
                self.child = Some(child);
                self.downloading = true;
                self.cancelling = false;
                self.progress = 0.0;
                self.speed.clear();
                self.eta.clear();
                self.current_file.clear();
                self.status = "downloading".to_string();
            }
            Err(e) => {
                self.push_log(&format!("[app] failed to start yt-dlp: {e}"));
                self.status = "error".to_string();
            }
        }
    }

    fn cancel(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            self.cancelling = true;
            self.status = "cancelling".to_string();
        }
    }

    fn finish_download(&mut self, status: ExitStatus) {
        self.downloading = false;
        self.child = None;
        if self.cancelling {
            self.cancelling = false;
            self.status = "cancelled".to_string();
            self.push_log("[app] download cancelled");
        } else if status.success() {
            self.progress = 100.0;
            self.status = "done".to_string();
            self.saved = recent_files(Path::new(&self.outdir), 15);
            self.push_log("[app] finished");
        } else {
            self.status = format!("failed ({status})");
            self.push_log(&format!("[app] yt-dlp exited with {status}"));
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        loop {
            match self.rx.try_recv() {
                Ok(msg) => self.handle_msg(msg),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }

        if self.downloading {
            enum Wait {
                Running,
                Exited(ExitStatus),
                Error(String),
            }
            let wait = match self.child.as_mut() {
                Some(c) => match c.try_wait() {
                    Ok(Some(s)) => Wait::Exited(s),
                    Ok(None) => Wait::Running,
                    Err(e) => Wait::Error(e.to_string()),
                },
                None => Wait::Running,
            };
            match wait {
                Wait::Exited(s) => self.finish_download(s),
                Wait::Error(e) => {
                    self.push_log(&format!("[app] error waiting for yt-dlp: {e}"));
                    self.downloading = false;
                    self.child = None;
                }
                Wait::Running => {}
            }
            ctx.request_repaint_after(Duration::from_millis(150));
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(8.0);
            ui.heading("yt-dlp downloader");

            ui.add(
                egui::TextEdit::singleline(&mut self.url)
                    .hint_text("Paste a video or playlist URL...")
                    .desired_width(f32::INFINITY),
            );

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("Quality:");
                egui::ComboBox::from_id_salt("quality")
                    .selected_text(self.quality.label())
                    .show_ui(ui, |ui| {
                        for q in Quality::ALL {
                            ui.selectable_value(&mut self.quality, q, q.label());
                        }
                    });

                ui.label("Cookies:");
                egui::ComboBox::from_id_salt("cookies")
                    .selected_text(self.cookie_mode.label())
                    .show_ui(ui, |ui| {
                        for m in CookieMode::ALL {
                            ui.selectable_value(&mut self.cookie_mode, m, m.label());
                        }
                    });

                if self.cookie_mode == CookieMode::Browser {
                    egui::ComboBox::from_id_salt("browser")
                        .selected_text(BROWSERS[self.browser])
                        .show_ui(ui, |ui| {
                            for (i, b) in BROWSERS.iter().enumerate() {
                                ui.selectable_value(&mut self.browser, i, *b);
                            }
                        });
                }
            });

            ui.horizontal_wrapped(|ui| {
                if self.cookie_mode == CookieMode::File {
                    ui.label("cookies.txt:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cookies_path)
                            .hint_text("path to cookies.txt")
                            .desired_width(280.0),
                    );
                    if ui.button("Browse...").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("Cookies", &["txt"])
                            .pick_file()
                        {
                            self.cookies_path = p.to_string_lossy().into_owned();
                        }
                    }
                }
                ui.label("Save to:");
                ui.add(egui::TextEdit::singleline(&mut self.outdir).desired_width(240.0));
                if ui.button("Browse...").clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .set_directory(&self.outdir)
                        .pick_folder()
                    {
                        self.outdir = p.to_string_lossy().into_owned();
                    }
                }
                if ui.button("Open").clicked() {
                    open_folder(&self.outdir);
                }
                ui.checkbox(&mut self.playlist, "playlist");
            });

            if !self.ffmpeg_ok {
                ui.colored_label(
                    egui::Color32::YELLOW,
                    "ffmpeg not found - install it for HD merge and MP3 (fallback formats will be used)",
                );
            }
            if self.cookie_mode == CookieMode::Browser {
                ui.small("Tip: if cookie extraction fails, close the browser completely and retry.");
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let ready = self.ytdlp.is_some() && !self.url.trim().is_empty();
                let label = if self.downloading {
                    "Downloading..."
                } else {
                    "Download"
                };
                if ui
                    .add_enabled(!self.downloading && ready, egui::Button::new(label))
                    .clicked()
                {
                    self.start_download();
                }
                if self.downloading && ui.button("Cancel").clicked() {
                    self.cancel();
                }
                if !self.downloading && ui.button("Locate yt-dlp").clicked() {
                    locate_worker(self.tx.clone());
                }
                ui.label(self.status.as_str());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(if self.ytdlp.is_some() {
                        "yt-dlp: ready"
                    } else {
                        "yt-dlp: not ready"
                    });
                });
            });

            if self.downloading || self.progress > 0.0 {
                ui.add_space(4.0);
                ui.add(
                    egui::ProgressBar::new((self.progress / 100.0).clamp(0.0, 1.0))
                        .text(format!("{:.1}%", self.progress)),
                );
                let mut parts: Vec<String> = Vec::new();
                if !self.current_file.is_empty() {
                    parts.push(self.current_file.clone());
                }
                if !self.speed.is_empty() {
                    parts.push(self.speed.clone());
                }
                if !self.eta.is_empty() {
                    parts.push(format!("ETA {}", self.eta));
                }
                if !parts.is_empty() {
                    ui.small(parts.join("   "));
                }
            }

            if !self.saved.is_empty() {
                ui.add_space(4.0);
                ui.label("Recent files:");
                for f in self.saved.iter().take(8) {
                    ui.monospace(f.as_str());
                }
            }

            ui.add_space(6.0);
            ui.label("Log");
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, true])
                .max_height(320.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(self.log.as_str())
                                .monospace()
                                .size(11.5),
                        )
                        .wrap()
                        .selectable(true),
                    );
                });
        });
    }
}

fn parse_progress(line: &str) -> Option<(f32, String, String)> {
    if !line.contains("[download]") || !line.contains('%') {
        return None;
    }
    let before_pct = line.split('%').next()?;
    let pct_str = before_pct.rsplit(char::is_whitespace).next()?;
    let pct: f32 = pct_str.parse().ok()?;
    if !(0.0..=100.0).contains(&pct) {
        return None;
    }

    let speed = line
        .find(" at ")
        .map(|i| {
            let s = &line[i + 4..];
            let s = s.find(" ETA").map(|k| &s[..k]).unwrap_or(s);
            s.trim().to_string()
        })
        .unwrap_or_default();
    let eta = line
        .find("ETA ")
        .map(|i| line[i + 4..].trim().to_string())
        .unwrap_or_default();
    Some((pct, speed, eta))
}

fn pipe_reader(pipe: impl std::io::Read + Send + 'static, tx: Sender<Msg>) {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            match line {
                Ok(l) => {
                    if tx.send(Msg::Line(l)).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
}

fn hidden_command<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn ytdlp_name() -> &'static str {
    if cfg!(windows) {
        "yt-dlp.exe"
    } else {
        "yt-dlp"
    }
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|p| p.to_path_buf())
}

fn default_outdir() -> String {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE")
            .map(|h| format!("{h}\\Downloads"))
            .unwrap_or_else(|_| ".".to_string())
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .map(|h| format!("{h}/Downloads"))
            .unwrap_or_else(|_| ".".to_string())
    }
}

fn find_yt_dlp() -> Option<String> {
    if hidden_command(ytdlp_name())
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some(ytdlp_name().to_string());
    }
    if let Some(dir) = exe_dir() {
        let local = dir.join(ytdlp_name());
        if local.exists() {
            return Some(local.to_string_lossy().into_owned());
        }
    }
    None
}

fn download_yt_dlp(dest: &Path) -> Result<(), String> {
    let url = format!("{YTDLP_RELEASE_URL}/{}", ytdlp_name());
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(300))
        .build();
    let resp = agent
        .get(&url)
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let mut reader = resp.into_reader();
    let mut out = std::fs::File::create(dest)
        .map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
    std::io::copy(&mut reader, &mut out).map_err(|e| e.to_string())?;
    Ok(())
}

fn locate_worker(tx: Sender<Msg>) {
    thread::spawn(move || {
        tx.send(Msg::Status("[app] locating yt-dlp...".to_string()));
        if let Some(p) = find_yt_dlp() {
            tx.send(Msg::FoundYtdlp(p));
            return;
        }
        let Some(dir) = exe_dir() else {
            tx.send(Msg::FailedYtdlp("cannot determine app directory".to_string()));
            return;
        };
        let dest = dir.join(ytdlp_name());
        tx.send(Msg::Status(format!(
            "[app] yt-dlp not found - downloading to {}",
            dest.display()
        )));
        match download_yt_dlp(&dest) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
                }
                let ok = hidden_command(&dest)
                    .arg("--version")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if ok {
                    tx.send(Msg::FoundYtdlp(dest.to_string_lossy().into_owned()));
                } else {
                    tx.send(Msg::FailedYtdlp(
                        "downloaded yt-dlp failed verification".to_string(),
                    ));
                }
            }
            Err(e) => {
                let _ = tx.send(Msg::FailedYtdlp(e));
            }
        }
    });
}

fn recent_files(dir: &Path, within_minutes: u64) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let cutoff = Duration::from_secs(within_minutes * 60);
    let mut files: Vec<(std::time::SystemTime, String)> = entries
        .flatten()
        .filter_map(|e| {
            let md = e.metadata().ok()?;
            if !md.is_file() {
                return None;
            }
            let m = md.modified().ok()?;
            let age = m.elapsed().ok()?;
            if age <= cutoff {
                Some((m, e.path().to_string_lossy().into_owned()))
            } else {
                None
            }
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().take(8).map(|(_, p)| p).collect()
}

fn open_folder(dir: &str) {
    #[cfg(windows)]
    {
        let _ = Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("xdg-open").arg(dir).spawn();
    }
}
