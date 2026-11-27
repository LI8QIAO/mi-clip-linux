//! Linux clipboard backend (X11 / XWayland through arboard).
//!
//! A dedicated worker owns the platform clipboard handle so that the protocol
//! thread and the history monitor can share one connection. Text is preferred
//! for the inline Xiaomi channel, images are captured from any image clipboard,
//! and `text/uri-list` is read over X11 so copied files can be offered too.
use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, mpsc},
    time::{Duration, Instant},
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, Window, WindowClass,
};
use x11rb::protocol::Event;

pub enum Content {
    Text(String),
    Files(Vec<PathBuf>),
    Image(Image),
    Unsupported,
}

pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

pub struct Image {
    pub name: &'static str,
    pub bytes: Vec<u8>,
}

enum Kind {
    Text,
    Files,
    Image,
}

enum Request {
    Snapshot(mpsc::SyncSender<(isize, Content)>),
    Write(String, mpsc::SyncSender<Result<isize, String>>),
    WriteImage(Vec<u8>, mpsc::SyncSender<Result<isize, String>>),
}

struct Worker {
    clipboard: Option<arboard::Clipboard>,
    x11: Option<X11Reader>,
    x11_retry: Option<Instant>,
    counter: isize,
    hash: Option<[u8; 32]>,
    kind: Option<Kind>,
    reported: bool,
    retry_after: Option<Instant>,
}

impl Worker {
    fn clipboard(&mut self) -> Result<&mut arboard::Clipboard, String> {
        if self.clipboard.is_none() {
            if self.retry_after.is_some_and(|at| at > std::time::Instant::now()) {
                return Err("clipboard unavailable".into());
            }
            match arboard::Clipboard::new() {
                Ok(clipboard) => {
                    self.clipboard = Some(clipboard);
                    self.retry_after = None;
                }
                Err(error) => {
                    self.retry_after = Some(std::time::Instant::now() + std::time::Duration::from_secs(10));
                    if !self.reported {
                        self.reported = true;
                        eprintln!(
                            "Mi Clip: clipboard unavailable ({error}); is a graphical session running?"
                        );
                    }
                    return Err(error.to_string());
                }
            }
        }
        Ok(self.clipboard.as_mut().unwrap())
    }

    fn ensure_x11(&mut self) -> bool {
        if self.x11.is_none() {
            if self.x11_retry.is_some_and(|at| at > Instant::now()) {
                return false;
            }
            match X11Reader::new() {
                Ok(reader) => {
                    self.x11 = Some(reader);
                    self.x11_retry = None;
                }
                Err(_) => {
                    self.x11_retry = Some(Instant::now() + Duration::from_secs(10));
                    return false;
                }
            }
        }
        true
    }

    fn x11_flags(&mut self) -> (bool, bool) {
        if !self.ensure_x11() {
            return (false, false);
        }
        self.x11.as_mut().unwrap().flags()
    }

    fn read_files(&mut self) -> Vec<PathBuf> {
        if !self.ensure_x11() {
            return Vec::new();
        }
        self.x11.as_mut().unwrap().files()
    }

    fn snapshot(&mut self) -> (isize, Content) {
        let (has_files, sensitive) = self.x11_flags();
        if sensitive {
            // Password managers mark clipboard content this way. Never sync or
            // retain it; the system clipboard itself still works normally.
            return (self.counter, Content::Unsupported);
        }
        let files = if has_files {
            self.read_files()
        } else {
            Vec::new()
        };
        let Ok(clipboard) = self.clipboard() else {
            return (self.counter, Content::Unsupported);
        };
        let content = if !files.is_empty() {
            // Files win over any accompanying filename text, matching macOS.
            Content::Files(files)
        } else {
            match clipboard.get_text() {
                Ok(text) if !text.is_empty() => {
                    // Nautilus and some toolkits also expose copied files as
                    // plain-text absolute paths. Never announce those as text.
                    let files = files_from_text(&text);
                    if files.is_empty() {
                        Content::Text(text)
                    } else {
                        Content::Files(files)
                    }
                }
                _ => match clipboard.get_image() {
                    Ok(image) => match encode_png(image.width, image.height, &image.bytes) {
                        Some(bytes) if !bytes.is_empty() && bytes.len() <= MAX_IMAGE_BYTES => {
                            Content::Image(Image {
                                name: "Clipboard.png",
                                bytes,
                            })
                        }
                        _ => Content::Unsupported,
                    },
                    Err(_) => Content::Unsupported,
                },
            }
        };
        let (hash, kind) = match &content {
            Content::Text(text) => (hash_bytes(b"text", text.as_bytes()), Kind::Text),
            Content::Image(image) => (hash_bytes(b"image", &image.bytes), Kind::Image),
            Content::Files(paths) => {
                let mut bytes = Vec::new();
                for path in paths {
                    bytes.extend_from_slice(path.to_string_lossy().as_bytes());
                    bytes.push(0);
                }
                (hash_bytes(b"files", &bytes), Kind::Files)
            }
            _ => ([0; 32], Kind::Image),
        };
        if !matches!(&content, Content::Unsupported) && self.hash != Some(hash) {
            self.hash = Some(hash);
            self.kind = Some(kind);
            self.counter = self.counter.wrapping_add(1);
        }
        (self.counter, content)
    }

    fn write(&mut self, text: String) -> Result<isize, String> {
        let hash = hash_bytes(b"text", text.as_bytes());
        if matches!(&self.kind, Some(Kind::Text)) && self.hash == Some(hash) {
            return Ok(self.counter);
        }
        let clipboard = self.clipboard()?;
        clipboard.set_text(text).map_err(|error| error.to_string())?;
        // Leave the cache untouched so the history monitor observes this write
        // once. The protocol layer remembers the text it wrote to avoid echoes.
        Ok(self.counter)
    }

    fn write_image(&mut self, png_bytes: Vec<u8>) -> Result<isize, String> {
        let (width, height, rgba) = decode_png(&png_bytes)?;
        let clipboard = self.clipboard()?;
        clipboard
            .set_image(arboard::ImageData {
                width,
                height,
                bytes: rgba.into(),
            })
            .map_err(|error| error.to_string())?;
        Ok(self.counter)
    }
}

static REQUESTS: OnceLock<Mutex<mpsc::Sender<Request>>> = OnceLock::new();

fn requests() -> &'static Mutex<mpsc::Sender<Request>> {
    REQUESTS.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("miclip-clipboard".into())
            .spawn(move || {
                let mut worker = Worker {
                    clipboard: None,
                    x11: None,
                    x11_retry: None,
                    counter: 0,
                    hash: None,
                    kind: None,
                    reported: false,
                    retry_after: None,
                };
                while let Ok(request) = receiver.recv() {
                    match request {
                        Request::Snapshot(reply) => {
                            let _ = reply.send(worker.snapshot());
                        }
                        Request::Write(text, reply) => {
                            let _ = reply.send(worker.write(text));
                        }
                        Request::WriteImage(bytes, reply) => {
                            let _ = reply.send(worker.write_image(bytes));
                        }
                    }
                }
            })
            .expect("clipboard worker thread");
        Mutex::new(sender)
    })
}

fn call(request: Request) -> bool {
    let sender = requests().lock().unwrap_or_else(|poison| poison.into_inner());
    sender.send(request).is_ok()
}

pub fn read_content() -> (isize, Content) {
    let (sender, receiver) = mpsc::sync_channel(0);
    if call(Request::Snapshot(sender)) {
        receiver.recv().unwrap_or((0, Content::Unsupported))
    } else {
        (0, Content::Unsupported)
    }
}

pub fn read_update(previous: isize, initial: bool) -> Option<(isize, Content)> {
    let (count, content) = read_content();
    if count == previous && !initial {
        return None;
    }
    // Reoffer an existing image on reconnect, without replaying old text.
    (count != previous || matches!(content, Content::Image(_))).then_some((count, content))
}

pub fn read() -> (isize, Option<String>) {
    let (count, content) = read_content();
    (
        count,
        match content {
            Content::Text(text) => Some(text),
            _ => None,
        },
    )
}

pub fn change_count() -> isize {
    read_content().0
}

pub fn write(text: &str) -> anyhow::Result<isize> {
    let (sender, receiver) = mpsc::sync_channel(0);
    if !call(Request::Write(text.to_owned(), sender)) {
        anyhow::bail!("clipboard worker unavailable");
    }
    match receiver.recv() {
        Ok(Ok(count)) => Ok(count),
        Ok(Err(error)) => anyhow::bail!("clipboard write failed: {error}"),
        Err(_) => anyhow::bail!("clipboard worker stopped"),
    }
}

/// Restore a PNG snapshot from local history to the system clipboard.
pub fn write_image_png(bytes: &[u8]) -> anyhow::Result<isize> {
    let (sender, receiver) = mpsc::sync_channel(0);
    if !call(Request::WriteImage(bytes.to_vec(), sender)) {
        anyhow::bail!("clipboard worker unavailable");
    }
    match receiver.recv() {
        Ok(Ok(count)) => Ok(count),
        Ok(Err(error)) => anyhow::bail!("clipboard write failed: {error}"),
        Err(_) => anyhow::bail!("clipboard worker stopped"),
    }
}

fn hash_bytes(prefix: &[u8], bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(prefix);
    hash.update(bytes);
    hash.finalize().into()
}

/// Minimal X11 selection reader for `text/uri-list`. arboard itself uses X11
/// (XWayland) on this system, so the same bridge exposes copied files.
struct X11Reader {
    conn: x11rb::rust_connection::RustConnection,
    win: Window,
    clipboard: Atom,
    uri: Atom,
    gnome: Atom,
    sensitive: Atom,
    sensitive_app: Atom,
    targets: Atom,
    property: Atom,
}

impl X11Reader {
    fn new() -> Result<Self, String> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|error| error.to_string())?;
        let screen = &conn.setup().roots[screen_num];
        let win = conn.generate_id().map_err(|error| error.to_string())?;
        conn.create_window(
            x11rb::COPY_FROM_PARENT as u8,
            win,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .map_err(|error| error.to_string())?;
        conn.flush().map_err(|error| error.to_string())?;
        Ok(Self {
            clipboard: intern_atom(&conn, b"CLIPBOARD")?,
            uri: intern_atom(&conn, b"text/uri-list")?,
            gnome: intern_atom(&conn, b"x-special/gnome-copied-files")?,
            sensitive: intern_atom(&conn, b"x-kde-passwordManagerHint")?,
            sensitive_app: intern_atom(&conn, b"application/x-kde-passwordManagerHint")?,
            targets: intern_atom(&conn, b"TARGETS")?,
            property: intern_atom(&conn, b"MICLIP_SELECTION")?,
            win,
            conn,
        })
    }

    fn flags(&mut self) -> (bool, bool) {
        let Some(value) = self.request(self.targets, Duration::from_millis(120)) else {
            return (false, false);
        };
        let mut files = false;
        let mut sensitive = false;
        for atom in value.chunks_exact(4) {
            let atom = u32::from_ne_bytes([atom[0], atom[1], atom[2], atom[3]]);
            files |= atom == self.uri || atom == self.gnome;
            sensitive |= atom == self.sensitive || atom == self.sensitive_app;
        }
        (files, sensitive)
    }

    fn files(&mut self) -> Vec<PathBuf> {
        for target in [self.uri, self.gnome] {
            if let Some(value) = self.request(target, Duration::from_millis(250)) {
                let files = parse_uri_list(&value);
                if !files.is_empty() {
                    return files;
                }
            }
        }
        Vec::new()
    }

    fn request(&mut self, target: Atom, timeout: Duration) -> Option<Vec<u8>> {
        while matches!(self.conn.poll_for_event(), Ok(Some(_))) {}
        self.conn
            .convert_selection(
                self.win,
                self.clipboard,
                target,
                self.property,
                x11rb::CURRENT_TIME,
            )
            .ok()?;
        self.conn.flush().ok()?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.conn.poll_for_event() {
                Ok(Some(Event::SelectionNotify(event))) if event.requestor == self.win => {
                    if event.property == x11rb::NONE {
                        return None;
                    }
                    let reply = self
                        .conn
                        .get_property(
                            true,
                            self.win,
                            self.property,
                            AtomEnum::ANY,
                            0,
                            1_048_576,
                        )
                        .ok()?
                        .reply()
                        .ok()?;
                    return Some(reply.value);
                }
                Ok(Some(_)) => (),
                Ok(None) => std::thread::sleep(Duration::from_millis(2)),
                Err(_) => return None,
            }
        }
        None
    }
}

fn files_from_text(text: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let path = if line.starts_with("file://") {
            url::Url::parse(line)
                .ok()
                .and_then(|url| url.to_file_path().ok())
        } else if line.starts_with('/') {
            let path = Path::new(line);
            path.is_file().then(|| path.to_path_buf())
        } else {
            None
        };
        let Some(path) = path.filter(|path| path.is_file()) else {
            return Vec::new();
        };
        files.push(path);
    }
    files.sort();
    files.dedup();
    files.truncate(128);
    files
}

fn intern_atom(conn: &x11rb::rust_connection::RustConnection, name: &[u8]) -> Result<Atom, String> {
    conn.intern_atom(false, name)
        .map_err(|error| error.to_string())?
        .reply()
        .map(|reply| reply.atom)
        .map_err(|error| error.to_string())
}

fn parse_uri_list(bytes: &[u8]) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(bytes);
    let mut files = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty()
            || line.starts_with('#')
            || line == "copy"
            || line == "cut"
        {
            continue;
        }
        let Ok(url) = url::Url::parse(line) else {
            continue;
        };
        if url.scheme() != "file" {
            continue;
        }
        if let Ok(path) = url.to_file_path()
            && path.is_file()
        {
            files.push(path);
        }
    }
    files.sort();
    files.dedup();
    files.truncate(128);
    files
}

fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
        writer.finish().ok()?;
    }
    Some(output)
}

fn decode_png(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|error| error.to_string())?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buffer)
        .map_err(|error| error.to_string())?;
    let data = &buffer[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => data
            .chunks_exact(3)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect(),
        png::ColorType::Grayscale => data
            .iter()
            .flat_map(|value| [*value, *value, *value, 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .chunks_exact(2)
            .flat_map(|pixel| [pixel[0], pixel[0], pixel[0], pixel[1]])
            .collect(),
        png::ColorType::Indexed => return Err("indexed PNG was not expanded".into()),
    };
    Ok((info.width as usize, info.height as usize, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn file_lists_keep_only_existing_files() {
        let dir = std::env::temp_dir().join(format!("miclip-uri-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.txt");
        fs::write(&file, b"x").unwrap();
        let url = url::Url::from_file_path(&file).unwrap();
        let list = format!("copy\n{url}\nfile:///definitely/not/here\n");
        assert_eq!(parse_uri_list(list.as_bytes()), vec![file.clone()]);
        assert_eq!(
            files_from_text(file.to_str().unwrap()),
            vec![file.clone()]
        );
        assert!(files_from_text("hello\nworld").is_empty());
        assert!(parse_uri_list(b"#comment\n").is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
