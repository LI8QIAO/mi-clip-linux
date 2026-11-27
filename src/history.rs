//! Local clipboard history for Linux. Newline-delimited JSON plus PNG blobs;
//! bounded by entry count and total bytes, with atomic private writes.
use crate::private;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_ENTRIES: usize = 500;
pub const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub timestamp: i64,
    /// `text` or `image`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    pub size: u64,
    pub hash: String,
}

impl Entry {
    pub fn is_image(&self) -> bool {
        self.kind == "image"
    }

    pub fn preview(&self, width: usize) -> String {
        let raw = match (&self.text, self.is_image()) {
            (Some(text), _) => text.clone(),
            (None, true) => format!("[图片 {}]", human_size(self.size)),
            _ => String::new(),
        };
        let mut preview = String::with_capacity(width.min(raw.len()));
        let mut last_space = false;
        for character in raw.chars() {
            let character = if character.is_control() {
                ' '
            } else {
                character
            };
            if character == ' ' {
                if last_space {
                    continue;
                }
                last_space = true;
            } else {
                last_space = false;
            }
            preview.push(character);
            if preview.chars().count() >= width {
                preview.push('…');
                break;
            }
        }
        preview.trim().to_owned()
    }
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

fn hash(prefix: &[u8], bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(prefix);
    digest.update(bytes);
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open(dir: PathBuf) -> anyhow::Result<Self> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.join("blobs"))?;
        Ok(Self { dir })
    }

    pub fn default_store() -> anyhow::Result<Self> {
        Self::open(crate::paths::ensure_dir()?)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn history_path(&self) -> PathBuf {
        self.dir.join("history.jsonl")
    }

    fn blob_dir(&self) -> PathBuf {
        self.dir.join("blobs")
    }

    fn blob_path(&self, name: &str) -> PathBuf {
        self.blob_dir().join(name)
    }

    fn lock(&self) -> anyhow::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("history.lock"))?;
        file.lock()?;
        Ok(file)
    }

    fn load(&self) -> Vec<Entry> {
        let Ok(bytes) = fs::read(self.history_path()) else {
            return Vec::new();
        };
        bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .filter_map(|line| serde_json::from_slice(line).ok())
            .collect()
    }

    fn save(&self, entries: &[Entry]) -> anyhow::Result<()> {
        let mut bytes = Vec::new();
        for entry in entries {
            bytes.extend(serde_json::to_vec(entry)?);
            bytes.push(b'\n');
        }
        private::save(&self.history_path(), &bytes)
    }

    fn prune(&self, entries: &mut Vec<Entry>) {
        let mut total: u64 = entries.iter().map(|entry| entry.size).sum();
        let mut removed = Vec::new();
        while entries.len() > MAX_ENTRIES
            || (total > MAX_TOTAL_BYTES && !entries.is_empty())
        {
            let entry = entries.remove(0);
            total = total.saturating_sub(entry.size);
            removed.push(entry);
        }
        for entry in &removed {
            self.remove_blob_if_unused(entries, entry);
        }
    }

    fn remove_blob_if_unused(&self, remaining: &[Entry], entry: &Entry) {
        let Some(blob) = entry.blob.as_deref() else {
            return;
        };
        if remaining.iter().any(|other| other.blob.as_deref() == Some(blob)) {
            return;
        }
        let _ = fs::remove_file(self.blob_path(blob));
    }

    fn insert(&self, mut entry: Entry) -> anyhow::Result<()> {
        let _lock = self.lock()?;
        let mut entries = self.load();
        if let Some(index) = entries.iter().position(|existing| existing.hash == entry.hash) {
            let removed = entries.remove(index);
            if removed.blob != entry.blob {
                self.remove_blob_if_unused(&entries, &removed);
            }
        }
        entry.id = entries.iter().map(|existing| existing.id).max().unwrap_or(0) + 1;
        entry.timestamp = now();
        entries.push(entry);
        self.prune(&mut entries);
        self.save(&entries)
    }

    pub fn add_text(&self, text: &str) -> anyhow::Result<()> {
        if text.is_empty() || text.len() > MAX_TEXT_BYTES {
            return Ok(());
        }
        self.insert(Entry {
            id: 0,
            timestamp: 0,
            kind: "text".into(),
            text: Some(text.to_owned()),
            blob: None,
            size: text.len() as u64,
            hash: hash(b"text", text.as_bytes()),
        })
    }

    pub fn add_image(&self, png: &[u8]) -> anyhow::Result<()> {
        if png.is_empty() || png.len() > crate::clipboard::MAX_IMAGE_BYTES {
            return Ok(());
        }
        let hash = hash(b"image", png);
        let name = format!("{hash}.png");
        let path = self.blob_path(&name);
        if !path.is_file() {
            private::save(&path, png)?;
        }
        self.insert(Entry {
            id: 0,
            timestamp: 0,
            kind: "image".into(),
            text: None,
            blob: Some(name),
            size: png.len() as u64,
            hash,
        })
    }

    /// Newest first.
    pub fn entries(&self) -> Vec<Entry> {
        let _lock = self.lock();
        let mut entries = self.load();
        entries.reverse();
        entries
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<Entry> {
        let query = query.to_lowercase();
        self.entries()
            .into_iter()
            .filter(|entry| {
                query.is_empty()
                    || entry
                        .text
                        .as_deref()
                        .is_some_and(|text| text.to_lowercase().contains(query.as_str()))
                    || entry.kind.contains(query.as_str())
            })
            .take(limit)
            .collect()
    }

    pub fn find(&self, id: &str) -> anyhow::Result<Entry> {
        let entries = self.entries();
        if let Some(entry) = entries.iter().find(|entry| entry.id.to_string() == id) {
            return Ok(entry.clone());
        }
        let matches: Vec<_> = entries
            .iter()
            .filter(|entry| entry.id.to_string().starts_with(id))
            .cloned()
            .collect();
        match matches.len() {
            1 => Ok(matches.into_iter().next().unwrap()),
            0 => anyhow::bail!("没有找到编号 {id} 的历史记录"),
            _ => anyhow::bail!("编号 {id} 不唯一，请输入完整编号"),
        }
    }

    pub fn read_blob(&self, entry: &Entry) -> anyhow::Result<Vec<u8>> {
        let blob = entry
            .blob
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("该记录没有图片内容"))?;
        Ok(fs::read(self.blob_path(blob))?)
    }

    pub fn delete(&self, id: u64) -> anyhow::Result<bool> {
        let _lock = self.lock()?;
        let mut entries = self.load();
        let Some(index) = entries.iter().position(|entry| entry.id == id) else {
            return Ok(false);
        };
        let removed = entries.remove(index);
        self.remove_blob_if_unused(&entries, &removed);
        self.save(&entries)?;
        Ok(true)
    }

    pub fn clear(&self) -> anyhow::Result<()> {
        let _lock = self.lock()?;
        let entries = self.load();
        for entry in &entries {
            self.remove_blob_if_unused(&[], entry);
        }
        self.save(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> Store {
        let dir = std::env::temp_dir().join(format!(
            "miclip-history-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        Store::open(dir).unwrap()
    }

    #[test]
    fn text_roundtrip_and_duplicate_moves_to_top() {
        let store = temp_store("text");
        store.add_text("first").unwrap();
        store.add_text("second").unwrap();
        let entries = store.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].text.as_deref(), Some("second"));
        store.add_text("first").unwrap();
        let entries = store.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].text.as_deref(), Some("first"));
        store.clear().unwrap();
        assert!(store.entries().is_empty());
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn image_blob_is_written_and_removed_with_entry() {
        let store = temp_store("image");
        let png = [0_u8, 1, 2, 3];
        store.add_image(&png).unwrap();
        let entry = store.entries().remove(0);
        assert!(entry.is_image());
        assert_eq!(store.read_blob(&entry).unwrap(), png);
        assert!(store.delete(entry.id).unwrap());
        assert!(!store.blob_path(entry.blob.as_deref().unwrap()).exists());
        let _ = fs::remove_dir_all(store.dir());
    }
}
