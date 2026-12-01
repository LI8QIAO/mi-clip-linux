//! Mi Clip for Linux: Xiaomi shared clipboard plus local clipboard history.
//!
//! Subcommands:
//!   login             scan a QR code once and store the account credentials
//!   daemon            discover phones, sync text, record history (default)
//!   history           list or search history
//!   copy ID           restore one history item to the system clipboard
//!   pick              choose an item in a zenity window (or a terminal prompt)
//!   delete ID         remove one item
//!   clear [--yes]     remove all history
//!   discover          one-shot mDNS scan
//!   status            local diagnostics
//!   install-service   write a systemd user unit
//!   install-desktop   write a desktop entry for a keyboard shortcut
use anyhow::{Context, Result};
use mi_clip::{
    account, clipboard,
    clipboard::Content,
    discovery,
    handshake::{self, SyncEvent},
    history::{Entry, Store},
    paths, private,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{IsTerminal, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn main() {
    if let Err(error) = run() {
        eprintln!("miclip: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str);
    match command {
        None | Some("daemon") | Some("run") => daemon(),
        Some("login") => login(),
        Some("history") | Some("list") => history_list(&args[1..]),
        Some("copy") => history_copy(&args[1..]),
        Some("put") => put_text(&args[1..]),
        Some("put-image") => put_image(&args[1..]),        Some("pick") => history_pick(&args[1..]),
        Some("delete") | Some("rm") => history_delete(&args[1..]),
        Some("clear") => history_clear(&args[1..]),
        Some("discover") | Some("devices") => discover_command(),
        Some("status") | Some("doctor") => status(),
        Some("install-service") => install_service(),
        Some("install-desktop") => install_desktop(),
        Some("enable") => {
            discovery::set_enabled(true)?;
            println!("已开启局域网发现");
            Ok(())
        }
        Some("disable") => {
            discovery::set_enabled(false)?;
            println!("已关闭局域网发现（已有连接不受影响）");
            Ok(())
        }
        Some("--version") | Some("-V") => {
            println!("miclip {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help") | Some("-h") | Some("help") => {
            print_help();
            Ok(())
        }
        Some(other) => anyhow::bail!("未知命令 {other}；运行 miclip --help 查看用法"),
    }
}

fn print_help() {
    println!(
        "miclip {} — 小米共享剪贴板 + 剪贴板历史（Linux）

常驻运行时显示系统托盘图标；左键打开历史，右键菜单可查看状态、暂停记录、
清空历史或退出。

用法:
  miclip login             扫码登录小米账号（只需一次）
  miclip                   启动常驻同步与历史记录（默认命令）
  miclip history [-n N] [--search 关键词]
                           查看剪贴板历史
  miclip copy ID           把历史记录写回系统剪贴板
  miclip put 文本          写入系统剪贴板并短暂保持（便于脚本/测试）
  miclip put-image 图片.png
                           写入图片剪贴板并短暂保持（测试手机粘贴）
  miclip pick              用 zenity 弹窗选择并复制
  miclip delete ID         删除一条历史
  miclip clear [--yes]     清空历史
  miclip discover          一次性扫描局域网手机
  miclip status            显示配置、剪贴板、发现与历史状态
  miclip install-service   安装 systemd 用户服务
  miclip install-desktop   安装桌面项，便于绑定快捷键
  miclip enable|disable    开关局域网发现

环境变量:
  MI_CLIP_DIR              账号与历史目录（默认 ~/.local/share/mi-clip）
  MICLIP_ALLOW_PLAINTEXT   设为 0/false/off 时拒绝手机未加密剪贴板消息（默认允许）

协议由 handshake::sync_target 复用本项目跨平台实现；手机端使用系统内置互联，
本机不加载任何小米官方库。文本上限 3072 字节。",
        env!("CARGO_PKG_VERSION")
    );
}

// ---------------------------------------------------------------------------
// login

fn login() -> Result<()> {
    let dir = paths::ensure_dir()?;
    let state = dir.join("qr-state.json");
    let qr_png = dir.join("qr.png");
    let grant = dir.join("grant.json");
    let session = dir.join("session.json");
    let account_pem = dir.join("account.pem");
    let identity_dir = dir.join("device");
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(&identity_dir);
    }

    let login_url = account::prepare_qr_value(&state, &qr_png)?;
    println!("用手机上的「小米互联」或系统扫一扫扫描下面的二维码：\n");
    match terminal_qr(&login_url) {
        Ok(art) => println!("{art}"),
        Err(error) => eprintln!("终端二维码渲染失败：{error:#}"),
    }
    println!("二维码图片：{}", qr_png.display());
    println!("二维码约 5 分钟过期；扫码后在手机上确认登录。\n");
    let _ = Command::new("xdg-open").arg(&qr_png).spawn();

    let expires_at = read_expiry(&state).unwrap_or_else(|| now() + 300.0);
    let grant = loop {
        if now() >= expires_at {
            anyhow::bail!("二维码已过期，请重新运行 miclip login");
        }
        match account::poll_qr(&state, &grant) {
            Ok(()) => break grant,
            Err(error) => {
                eprintln!("等待扫码确认…（{error:#}）");
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    };
    println!("扫码成功，正在兑换服务凭证…");
    account::redeem_grant(&grant, &session).context("兑换登录凭证失败，二维码授权只能使用一次")?;
    let session_data = account::read_session(&session)?;
    println!("正在申请账号证书与设备证书…");
    account::account_certificate(&session_data, &account_pem)?;
    account::device_certificate(&session_data, &identity_dir)?;

    let config = serde_json::json!({
        "session": "session.json",
        "identity": "device/device.json",
        "account_certificate": "account.pem",
    });
    private::save(&paths::config_path(), &serde_json::to_vec_pretty(&config)?)?;
    let _ = fs::remove_file(&grant);
    let _ = fs::remove_file(&state);
    let _ = fs::remove_file(&qr_png);
    println!(
        "登录完成。配置保存在 {}（权限 0600）。\n下一步：运行 `miclip` 启动同步，或 `miclip install-service` 安装常驻服务。",
        paths::config_path().display()
    );
    Ok(())
}

fn read_expiry(state: &Path) -> Option<f64> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(state).ok()?).ok()?;
    value.get("expiresAt")?.as_f64()
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or_default()
}

/// Render a QR code with half-block characters for 80x24 terminals.
fn terminal_qr(value: &str) -> Result<String> {
    let code = qrcode::QrCode::with_error_correction_level(value, qrcode::EcLevel::M)?;
    let width = code.width();
    let quiet = 2isize;
    let side = width as isize + quiet * 2;
    let dark = |x: isize, y: isize| -> bool {
        let x = x - quiet;
        let y = y - quiet;
        x >= 0
            && y >= 0
            && (x as usize) < width
            && (y as usize) < width
            && code[(x as usize, y as usize)] == qrcode::Color::Dark
    };
    let mut out = String::new();
    let mut y = 0;
    while y < side {
        for x in 0..side {
            let top = dark(x, y);
            let bottom = dark(x, y + 1);
            out.push(match (top, bottom) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        out.push('\n');
        y += 2;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// daemon

#[derive(Deserialize)]
struct Config {
    session: String,
    identity: String,
    account_certificate: String,
}

fn check_config(path: &Path) -> Result<()> {
    handshake::validate_config(path)?;
    let config: Config = serde_json::from_slice(&fs::read(path)?)?;
    let base = path
        .canonicalize()?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow::anyhow!("配置文件路径无效"))?;
    for (label, value) in [
        ("session", &config.session),
        ("identity", &config.identity),
        ("account_certificate", &config.account_certificate),
    ] {
        let resolved = paths::resolve(&base, value);
        anyhow::ensure!(
            resolved.is_file(),
            "{label} 文件不存在：{}；请重新运行 miclip login",
            resolved.display()
        );
    }
    let identity = paths::resolve(&base, &config.identity);
    let certificate = identity
        .parent()
        .map(|parent| parent.join("device-cert.pem"))
        .ok_or_else(|| anyhow::anyhow!("身份文件路径无效"))?;
    anyhow::ensure!(
        certificate.is_file(),
        "设备证书不存在：{}；请重新运行 miclip login",
        certificate.display()
    );
    Ok(())
}

fn lock_instance(dir: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("instance.lock"))?;
    if file.try_lock().is_err() {
        anyhow::bail!("另一个 miclip 进程正在运行");
    }
    Ok(file)
}

fn daemon() -> Result<()> {
    let dir = paths::ensure_dir()?;
    let _instance = lock_instance(&dir)?;
    let config = paths::config_path();
    if check_config(&config).is_err() {
        eprintln!(
            "尚未登录：{} 不可用。历史记录仍会运行；请先运行 `miclip login`。",
            config.display()
        );
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        eprintln!("警告：未检测到 DISPLAY/WAYLAND_DISPLAY，剪贴板可能不可用。");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let devices = Arc::new(Mutex::new(Vec::new()));

    {
        let stop = stop.clone();
        std::thread::Builder::new()
            .name("miclip-history".into())
            .spawn(move || history_monitor(stop))?;
    }
    {
        let stop = stop.clone();
        let devices = devices.clone();
        std::thread::Builder::new()
            .name("miclip-discovery".into())
            .spawn(move || discovery_loop(stop, devices))?;
    }

    println!("miclip 已启动：剪贴板历史 + 小米共享剪贴板。Ctrl-C 退出。");
    let _tray = start_tray();
    supervise(config, devices, stop)
}

fn history_paused() -> bool {
    paths::data_dir().join("history-paused").is_file()
}

fn set_history_paused(paused: bool) {
    let path = paths::data_dir().join("history-paused");
    if paused {
        let _ = private::save(&path, b"1\n");
    } else {
        let _ = fs::remove_file(path);
    }
}

#[derive(Debug)]
struct MiclipTray {
    exe: PathBuf,
    paused: Arc<AtomicBool>,
}

impl ksni::Tray for MiclipTray {
    fn id(&self) -> String {
        "mi-clip".into()
    }

    fn title(&self) -> String {
        if self.paused.load(Ordering::Relaxed) {
            "Mi Clip（历史已暂停）".into()
        } else {
            "Mi Clip".into()
        }
    }

    fn icon_name(&self) -> String {
        if self.paused.load(Ordering::Relaxed) {
            "media-playback-pause".into()
        } else {
            "edit-paste".into()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        open_history_window(&self.exe);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
        let paused = self.paused.load(Ordering::Relaxed);
        vec![
            StandardItem {
                label: "剪贴板历史".into(),
                icon_name: "edit-paste".into(),
                activate: Box::new(|this: &mut Self| open_history_window(&this.exe)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "状态".into(),
                icon_name: "dialog-information".into(),
                activate: Box::new(|this: &mut Self| show_status_window(&this.exe)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            CheckmarkItem {
                label: "暂停记录历史".into(),
                checked: paused,
                activate: Box::new(|this: &mut Self| {
                    let paused = !this.paused.load(Ordering::Relaxed);
                    this.paused.store(paused, Ordering::Relaxed);
                    set_history_paused(paused);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "清空历史…".into(),
                icon_name: "edit-clear".into(),
                activate: Box::new(|_: &mut Self| clear_history_confirmed()),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "退出".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|_: &mut Self| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

fn start_tray() -> Option<ksni::blocking::Handle<MiclipTray>> {
    use ksni::blocking::TrayMethods;
    let exe = std::env::current_exe().ok()?;
    let tray = MiclipTray {
        exe,
        paused: Arc::new(AtomicBool::new(history_paused())),
    };
    match tray.spawn() {
        Ok(handle) => Some(handle),
        Err(error) => {
            eprintln!("系统托盘不可用（{error}）；继续以无界面模式运行");
            None
        }
    }
}

fn open_history_window(exe: &Path) {
    if let Ok(mut child) = Command::new(exe)
        .arg("pick")
        .stdin(Stdio::null())
        .spawn()
    {
        // Reap the child; otherwise every tray click leaves a zombie because
        // the long-running daemon never waits on it.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn show_status_window(exe: &Path) {
    let Ok(output) = Command::new(exe).arg("status").output() else {
        notify("无法读取 Mi Clip 状态");
        return;
    };
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    if which("zenity") {
        let child = Command::new("zenity")
            .args([
                "--text-info",
                "--title=Mi Clip 状态",
                "--width=760",
                "--height=540",
            ])
            .stdin(Stdio::piped())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    } else {
        notify(&text.lines().take(6).collect::<Vec<_>>().join("\n"));
    }
}

fn clear_history_confirmed() {
    if !which("zenity") {
        return;
    }
    let confirmed = Command::new("zenity")
        .args([
            "--question",
            "--title=Mi Clip",
            "--text=确定清空全部剪贴板历史？",
        ])
        .status()
        .is_ok_and(|status| status.success());
    if !confirmed {
        return;
    }
    match Store::default_store().and_then(|store| store.clear()) {
        Ok(()) => notify("剪贴板历史已清空"),
        Err(error) => notify(&format!("清空失败：{error:#}")),
    }
}

fn history_monitor(stop: Arc<AtomicBool>) {
    let store = match Store::default_store() {
        Ok(store) => store,
        Err(error) => {
            eprintln!("历史记录不可用：{error:#}");
            return;
        }
    };
    let mut last_text: Option<[u8; 32]> = None;
    let mut last_image: Option<[u8; 32]> = None;
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(500));
        let (_, content) = clipboard::read_content();
        let paused = history_paused();
        match content {
            Content::Text(text) => {
                let digest = digest(b"text", text.as_bytes());
                if last_text != Some(digest) {
                    if !paused
                        && let Err(error) = store.add_text(&text)
                    {
                        eprintln!("写入剪贴板历史失败：{error:#}");
                    }
                    last_text = Some(digest);
                    last_image = None;
                }
            }
            Content::Image(image) => {
                let digest = digest(b"image", &image.bytes);
                if last_image != Some(digest) {
                    if !paused
                        && let Err(error) = store.add_image(&image.bytes)
                    {
                        eprintln!("写入图片历史失败：{error:#}");
                    }
                    last_image = Some(digest);
                    last_text = None;
                }
            }
            _ => (),
        }
    }
}

fn digest(prefix: &[u8], bytes: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(prefix);
    digest.update(bytes);
    digest.finalize().into()
}

fn discovery_loop(stop: Arc<AtomicBool>, devices: Arc<Mutex<Vec<discovery::Endpoint>>>) {
    let mut last_names: Vec<String> = Vec::new();
    let mut error_reported = false;
    while !stop.load(Ordering::Relaxed) {
        match discovery::discover(Duration::from_secs(4)) {
            Ok(found) => {
                error_reported = false;
                let names: Vec<_> = found
                    .iter()
                    .map(|endpoint| {
                        endpoint
                            .model
                            .clone()
                            .unwrap_or_else(|| endpoint.host.clone())
                    })
                    .collect();
                if names != last_names {
                    eprintln!(
                        "[{}] 局域网设备：{}",
                        timestamp(),
                        if names.is_empty() {
                            "暂无".to_owned()
                        } else {
                            names.join("、")
                        }
                    );
                    last_names = names;
                }
                *devices.lock().unwrap_or_else(|poison| poison.into_inner()) = found.clone();
                if !found.is_empty() {
                    let lines: Vec<_> = found
                        .iter()
                        .filter_map(|endpoint| endpoint.remote_addresses().next())
                        .map(|address| address.to_string())
                        .collect();
                    if !lines.is_empty() {
                        let _ = private::save(
                            &paths::data_dir().join("last-endpoint.txt"),
                            format!("{}\n", lines.join("\n")).as_bytes(),
                        );
                    }
                }
            }
            Err(error) => {
                if !error_reported {
                    error_reported = true;
                    eprintln!("[{}] 设备发现失败：{error:#}", timestamp());
                }
            }
        }
        for _ in 0..20 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

struct Session {
    handle: std::thread::JoinHandle<()>,
}

fn supervise(
    config: PathBuf,
    devices: Arc<Mutex<Vec<discovery::Endpoint>>>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let mut sessions: HashMap<SocketAddr, Session> = HashMap::new();
    let mut config_report = Instant::now() - Duration::from_secs(60);
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if sessions.len() < 16 {
            let mut targets: Vec<SocketAddr> = devices
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .iter()
                .filter_map(|endpoint| endpoint.remote_addresses().next())
                .collect();
            if targets.is_empty() {
                targets = cached_targets();
            }
            if !targets.is_empty() {
                match check_config(&config) {
                    Ok(()) => {
                        for target in targets {
                            if sessions.contains_key(&target) {
                                continue;
                            }
                            let stop = stop.clone();
                            let config = config.clone();
                            let handle = std::thread::Builder::new()
                                .name("miclip-sync".into())
                                .spawn(move || session_loop(config, target, stop))?;
                            eprintln!("[{}] 连接设备 {target}", timestamp());
                            sessions.insert(target, Session { handle });
                        }
                    }
                    Err(error) => {
                        if config_report.elapsed() >= Duration::from_secs(60) {
                            config_report = Instant::now();
                            eprintln!("等待登录配置：{error:#}");
                        }
                    }
                }
            }
        }
        // Reap threads that ended (only when their own stop flag is set or after fatal I/O).
        sessions.retain(|_, session| !session.handle.is_finished());
        std::thread::sleep(Duration::from_millis(500));
    }
    for (_, session) in sessions.drain() {
        let _ = session.handle.join();
    }
    Ok(())
}

fn cached_targets() -> Vec<SocketAddr> {
    let Ok(text) = fs::read_to_string(paths::data_dir().join("last-endpoint.txt")) else {
        return Vec::new();
    };
    let mut targets: Vec<SocketAddr> = text
        .lines()
        .filter_map(|line| line.trim().parse::<SocketAddr>().ok())
        .filter(|address| !discovery::is_local_address(*address))
        .take(4)
        .collect();
    targets.sort_by_key(|address| !address.is_ipv4());
    targets
}

fn session_loop(config: PathBuf, target: SocketAddr, stop: Arc<AtomicBool>) {
    let mut backoff = 2u64;
    while !stop.load(Ordering::Relaxed) {
        let result = handshake::sync_target(&config, target, &stop, &|event| log_event(target, &event));
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if let Err(error) = result {
            eprintln!("[{}] 设备 {target} 连接中断：{error:#}", timestamp());
        }
        let mut waited = 0u64;
        while waited < backoff * 1000 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
            waited += 250;
        }
        backoff = (backoff * 2).min(30);
    }
}

fn log_event(target: SocketAddr, event: &SyncEvent) {
    let message = match event {
        SyncEvent::Connecting(_) => "建立设备通道".to_owned(),
        SyncEvent::Authenticating => "设备认证中".to_owned(),
        SyncEvent::Connected => "已连接，开始同步".to_owned(),
        SyncEvent::Received(bytes) => format!("手机 → 本机：文本 {bytes} 字节"),
        SyncEvent::Sent(bytes) => format!("本机 → 手机：文本 {bytes} 字节"),
        SyncEvent::Unsupported => "内容为空或超过 3072 字节，未同步".to_owned(),
        SyncEvent::UnsupportedClipboard => "手机复制的富文本/图片暂不支持同步".to_owned(),
        SyncEvent::FileClipboardSkipped => "文件/图片剪贴板暂不可用".to_owned(),
        SyncEvent::ImageClipboardOffered => "图片已就绪，可在手机兼容应用粘贴".to_owned(),
        SyncEvent::FileClipboardOffered(files) => {
            format!("{files} 个文件已就绪，可在手机兼容应用粘贴")
        }
        SyncEvent::FileClipboardRequested => "设备正在取用复制的文件".to_owned(),
        SyncEvent::FileClipboardSent(files) => format!("已向设备发送 {files} 个文件"),
        SyncEvent::FileClipboardFailed => "文件取用失败，请重新复制后粘贴".to_owned(),
        SyncEvent::ShareStarted => "开始文件分享".to_owned(),
        SyncEvent::ShareCompleted(_) => "文件分享完成".to_owned(),
        SyncEvent::ShareFailed => "文件分享失败".to_owned(),
        SyncEvent::File(event) => format!("文件事件：{event:?}"),
    };
    eprintln!("[{}] {target} {message}", timestamp());
}

fn timestamp() -> String {
    chrono::Local::now().format("%m-%d %H:%M:%S").to_string()
}

// ---------------------------------------------------------------------------
// history commands

fn history_list(args: &[String]) -> Result<()> {
    let mut limit = 25usize;
    let mut search = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-n" | "--limit" => {
                index += 1;
                limit = args
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("--limit 需要一个数字"))?
                    .parse()?;
            }
            value if value.starts_with("--limit=") => {
                limit = value["--limit=".len()..].parse()?;
            }
            "--search" | "-s" => {
                index += 1;
                search = args.get(index).cloned();
            }
            value if value.starts_with("--search=") => {
                search = Some(value["--search=".len()..].to_owned());
            }
            other => anyhow::bail!("未知参数 {other}"),
        }
        index += 1;
    }
    let store = Store::default_store()?;
    let entries = match search {
        Some(query) => store.search(&query, limit),
        None => store.search("", limit),
    };
    if entries.is_empty() {
        println!("没有历史记录。");
        return Ok(());
    }
    println!("{:>5}  {:<16} {:<4} {}", "ID", "时间", "类型", "内容");
    for entry in &entries {
        println!(
            "{:>5}  {:<16} {:<4} {}",
            entry.id,
            format_time(entry.timestamp),
            if entry.is_image() { "图片" } else { "文本" },
            entry.preview(80)
        );
    }
    println!("\n共 {} 条；使用 `miclip copy ID` 或 `miclip pick` 恢复。", entries.len());
    Ok(())
}

fn format_time(timestamp: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(timestamp, 0)
        .single()
        .map(|time| time.format("%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| timestamp.to_string())
}

fn put_text(args: &[String]) -> Result<()> {
    let mut hold = 3u64;
    let mut text = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--hold" => {
                index += 1;
                hold = args
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("--hold 需要秒数"))?
                    .parse()?;
            }
            value if value.starts_with("--hold=") => {
                hold = value["--hold=".len()..].parse()?;
            }
            value => text.push(value.to_owned()),
        }
        index += 1;
    }
    let text = text.join(" ");
    anyhow::ensure!(!text.is_empty(), "用法：miclip put [--hold 秒] 文本");
    clipboard::write(&text)?;
    println!("已写入剪贴板（保持 {hold} 秒以便同步）：{}", text.len());
    std::thread::sleep(Duration::from_secs(hold));
    Ok(())
}

fn put_image(args: &[String]) -> Result<()> {
    let mut hold = 10u64;
    let mut path = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--hold" => {
                index += 1;
                hold = args
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("--hold 需要秒数"))?
                    .parse()?;
            }
            value if value.starts_with("--hold=") => {
                hold = value["--hold=".len()..].parse()?;
            }
            value => path = Some(value.to_owned()),
        }
        index += 1;
    }
    let path = path.ok_or_else(|| anyhow::anyhow!("用法：miclip put-image [--hold 秒] 图片.png"))?;
    let bytes = fs::read(&path)?;
    clipboard::write_image_png(&bytes)?;
    println!("已写入图片剪贴板（{}，{} 字节，保持 {hold} 秒）", path, bytes.len());
    std::thread::sleep(Duration::from_secs(hold));
    Ok(())
}

fn history_copy(args: &[String]) -> Result<()> {    let id = args
        .first()
        .ok_or_else(|| anyhow::anyhow!("用法：miclip copy ID（可用 miclip history 查看 ID）"))?;
    let store = Store::default_store()?;
    let entry = store.find(id)?;
    restore(&store, &entry)?;
    println!(
        "已复制 #{}（{}）到系统剪贴板。",
        entry.id,
        if entry.is_image() { "图片" } else { "文本" }
    );
    notify("已复制到剪贴板");
    Ok(())
}

fn restore(store: &Store, entry: &Entry) -> Result<()> {
    if entry.is_image() {
        let png = store.read_blob(entry)?;
        clipboard::write_image_png(&png)?;
    } else {
        let text = entry
            .text
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("该记录没有文本内容"))?;
        clipboard::write(text)?;
    }
    Ok(())
}

fn history_pick(args: &[String]) -> Result<()> {
    let limit = args
        .first()
        .map(|value| value.parse::<usize>())
        .transpose()?
        .unwrap_or(200);
    let store = Store::default_store()?;
    let entries = store.search("", limit);
    if entries.is_empty() {
        println!("没有历史记录。");
        return Ok(());
    }
    let id = if gui_available() {
        pick_zenity(&entries)?
    } else {
        pick_terminal(&entries)?
    };
    let Some(id) = id else {
        return Ok(());
    };
    let entry = store.find(&id)?;
    restore(&store, &entry)?;
    notify(&format!(
        "已复制 #{}：{}",
        entry.id,
        entry.preview(40)
    ));
    Ok(())
}

fn gui_available() -> bool {
    (std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some())
        && which("zenity")
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|path| path.join(name).is_file())
        })
        .unwrap_or(false)
}

fn pick_zenity(entries: &[Entry]) -> Result<Option<String>> {
    let mut command = Command::new("zenity");
    command.args([
        "--list",
        "--title=剪贴板历史",
        "--text=双击或选中后确认，内容会写入系统剪贴板",
        "--column=ID",
        "--column=时间",
        "--column=类型",
        "--column=内容",
        "--hide-column=1",
        "--print-column=1",
        "--width=960",
        "--height=620",
    ]);
    for entry in entries {
        command
            .arg(entry.id.to_string())
            .arg(format_time(entry.timestamp))
            .arg(if entry.is_image() { "图片" } else { "文本" })
            .arg(zenity_cell(entry.preview(100)));
    }
    let output = match command.output() {
        Ok(output) => output,
        Err(error) => {
            eprintln!("无法启动 zenity（{error}），改用终端选择。");
            return pick_terminal(entries);
        }
    };
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next().unwrap_or("").split('|').next().unwrap_or("").trim();
    if first.is_empty() {
        return Ok(None);
    }
    Ok(Some(first.to_owned()))
}

fn zenity_cell(value: String) -> String {
    // zenity parses remaining arguments with GOption; a cell beginning with
    // "-" can be mistaken for an option. A zero-width space keeps the visible
    // text unchanged while preventing option parsing. Do not add a "--"
    // separator: zenity treats it as the first data cell and shifts columns.
    if value.starts_with('-') {
        format!("\u{200B}{value}")
    } else {
        value
    }
}

fn pick_terminal(entries: &[Entry]) -> Result<Option<String>> {
    if !std::io::stdin().is_terminal() {
        anyhow::bail!("没有图形环境且标准输入不是终端；请使用 miclip copy ID");
    }
    let shown: Vec<_> = entries.iter().take(40).collect();
    for (index, entry) in shown.iter().enumerate() {
        println!(
            "{:>3}. [{:>5}] {:<4} {}",
            index + 1,
            entry.id,
            if entry.is_image() { "图片" } else { "文本" },
            entry.preview(70)
        );
    }
    print!("\n输入序号复制（直接回车取消）：");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let index: usize = line.parse().context("请输入列表中的序号")?;
    let entry = shown
        .get(index.saturating_sub(1))
        .ok_or_else(|| anyhow::anyhow!("序号超出范围"))?;
    Ok(Some(entry.id.to_string()))
}

fn notify(message: &str) {
    if which("notify-send") {
        let _ = Command::new("notify-send")
            .args(["Mi Clip", message])
            .status();
    }
}

fn history_delete(args: &[String]) -> Result<()> {
    let id = args
        .first()
        .ok_or_else(|| anyhow::anyhow!("用法：miclip delete ID"))?;
    let store = Store::default_store()?;
    let entry = store.find(id)?;
    if store.delete(entry.id)? {
        println!("已删除 #{}", entry.id);
    } else {
        println!("没有找到 #{}", entry.id);
    }
    Ok(())
}

fn history_clear(args: &[String]) -> Result<()> {
    let store = Store::default_store()?;
    if !args.iter().any(|arg| arg == "--yes" || arg == "-y") {
        if !std::io::stdin().is_terminal() {
            anyhow::bail!("非交互环境请使用 miclip clear --yes");
        }
        print!("确定清空全部剪贴板历史？[y/N] ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("已取消");
            return Ok(());
        }
    }
    store.clear()?;
    println!("历史已清空");
    Ok(())
}

// ---------------------------------------------------------------------------
// diagnostics and integration

fn discover_command() -> Result<()> {
    println!("正在扫描 _lyra-mdns._udp（8 秒）…");
    let endpoints = discovery::discover(Duration::from_secs(8))?;
    if endpoints.is_empty() {
        println!("未发现设备。请确认手机与电脑在同一局域网，并打开手机的「互联」功能。");
        return Ok(());
    }
    for endpoint in &endpoints {
        let addresses: Vec<String> = endpoint
            .remote_addresses()
            .map(|address| address.to_string())
            .collect();
        println!(
            "- {}（类型 {}，端口 {}，{}{}）",
            endpoint.model.as_deref().unwrap_or("未命名设备"),
            endpoint.device_type,
            endpoint.kcp_port,
            endpoint.host,
            if addresses.is_empty() {
                String::new()
            } else {
                format!("，{}", addresses.join(", "))
            }
        );
    }
    println!("\n共 {} 台。", endpoints.len());
    Ok(())
}

fn status() -> Result<()> {
    let dir = paths::data_dir();
    println!("目录：{}", dir.display());
    let config = paths::config_path();
    match check_config(&config) {
        Ok(()) => println!("账号配置：正常（{}）", config.display()),
        Err(error) => println!("账号配置：未就绪（{error:#}）"),
    }
    let instance = dir.join("instance.lock");
    if let Ok(file) = OpenOptions::new().read(true).write(true).open(&instance) {
        println!(
            "常驻进程：{}",
            if file.try_lock().is_err() {
                "运行中"
            } else {
                "未运行"
            }
        );
    } else {
        println!("常驻进程：未运行");
    }
    let (_, content) = clipboard::read_content();
    match content {
        Content::Text(text) => println!("剪贴板：文本 {} 字节", text.len()),
        Content::Image(image) => println!("剪贴板：图片 {} 字节", image.bytes.len()),
        Content::Files(files) => println!("剪贴板：{} 个文件", files.len()),
        _ => println!("剪贴板：不可用（需要图形会话）"),
    }
    let store = Store::default_store()?;
    println!("历史记录：{} 条", store.entries().len());
    match discovery::discover(Duration::from_secs(3)) {
        Ok(found) if found.is_empty() => {
            let cached: Vec<_> = cached_targets().iter().map(ToString::to_string).collect();
            if cached.is_empty() {
                println!("局域网设备：0 台");
            } else {
                println!("局域网设备：0 台（正在尝试缓存地址 {}）", cached.join(", "));
            }
        }
        Ok(found) => println!("局域网设备：{} 台", found.len()),
        Err(error) => println!("局域网设备：扫描失败（{error:#}）"),
    }
    Ok(())
}

fn install_service() -> Result<()> {
    let exe = std::env::current_exe()?;
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| anyhow::anyhow!("无法确定用户配置目录"))?;
    let unit_dir = config_dir.join("systemd/user");
    fs::create_dir_all(&unit_dir)?;
    let unit = format!(
        "[Unit]\nDescription=Mi Clip Xiaomi clipboard sync\nAfter=graphical-session.target\nPartOf=graphical-session.target\n\n[Service]\nType=simple\nExecStart=\"{}\" daemon\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=graphical-session.target\n",
        exe.display()
    );
    let path = unit_dir.join("mi-clip.service");
    private::save(&path, unit.as_bytes())?;
    println!("已写入 {}", path.display());
    println!(
        "\n启用服务：\n  systemctl --user daemon-reload\n  systemctl --user enable --now mi-clip.service\n\n如果服务里读不到剪贴板，先在终端执行（登录后也可以再执行一次）：\n  systemctl --user import-environment WAYLAND_DISPLAY DISPLAY XDG_SESSION_TYPE XDG_CURRENT_DESKTOP\n  systemctl --user restart mi-clip.service\n\n查看日志：journalctl --user -u mi-clip.service -f"
    );
    Ok(())
}

fn install_desktop() -> Result<()> {
    let exe = std::env::current_exe()?;
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| anyhow::anyhow!("无法确定用户数据目录"))?;
    let applications = data_home.join("applications");
    fs::create_dir_all(&applications)?;
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Mi Clip 剪贴板历史\nComment=选择历史记录并复制\nExec=\"{}\" pick\nIcon=edit-paste\nTerminal=false\nCategories=Utility;\n",
        exe.display()
    );
    let path = applications.join("mi-clip-pick.desktop");
    fs::write(&path, entry)?;
    println!("已写入 {}", path.display());
    println!(
        "\n绑定快捷键：设置 → 键盘 → 自定义快捷键 → 新增\n命令填写：\"{}\" pick\n建议使用 Super+V 或 Ctrl+Alt+V。",
        exe.display()
    );
    Ok(())
}
