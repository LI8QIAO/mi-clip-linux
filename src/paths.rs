//! Linux filesystem locations. Credentials and history never leave this machine.
use std::{
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub fn data_dir() -> PathBuf {
    if let Some(value) = std::env::var_os("MI_CLIP_DIR") {
        return PathBuf::from(value);
    }
    if let Some(value) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(value).join("mi-clip");
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join(".local/share/mi-clip")
}

pub fn ensure_dir() -> std::io::Result<PathBuf> {
    let dir = data_dir();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn resolve(base: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}
