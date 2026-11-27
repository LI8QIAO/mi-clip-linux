pub mod account;
pub mod advertisement;
#[cfg(feature = "analytics")]
pub mod analytics;
#[cfg(any(feature = "clipboard", feature = "linux"))]
pub mod auth_cli;
#[cfg(target_os = "macos")]
pub mod clipboard;
#[cfg(target_os = "linux")]
#[path = "clipboard_linux.rs"]
pub mod clipboard;
#[cfg(feature = "file-sharing")]
mod clipboard_files;
#[cfg(target_os = "macos")]
pub mod discovery;
#[cfg(target_os = "linux")]
#[path = "discovery_linux.rs"]
pub mod discovery;
mod file_channel;
pub mod file_feedback;
#[cfg(any(feature = "file-sharing", test))]
mod file_protocol;
#[cfg(any(feature = "file-sharing", test))]
mod file_store;
#[cfg(any(feature = "file-sharing", test))]
mod file_stream;
#[cfg(any(feature = "file-sharing", test))]
mod file_transport;
pub mod handshake;
#[cfg(feature = "linux")]
pub mod history;
mod http;
pub mod message_center;
pub mod networking;
#[cfg(feature = "linux")]
pub mod paths;
pub mod private;
#[cfg(feature = "research")]
mod notifications;
#[cfg(feature = "file-sharing")]
pub mod share_queue;
#[cfg(feature = "file-sharing")]
mod share_sender;
pub mod transport;
mod update_key;
pub mod updater;
pub mod wire;
