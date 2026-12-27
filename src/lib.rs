//! ammonite-splash: a lean, zero-flicker boot splash for Ammonite / IndianaDell.
pub mod chime;
pub mod crt;
pub mod drm;
pub mod fbdev;
pub mod ipc;
pub mod mixer;
pub mod output;
pub mod pack;
pub mod pipewire;
pub mod render;
pub mod rootfollow;
pub mod scale;
pub mod server;
pub mod shutdown;
pub mod theme;
pub mod vt;
pub mod wav;

pub const DEFAULT_SOCKET: &str = "/run/ammonite-splash.sock";
pub const DEFAULT_THEMES_DIR: &str = "/usr/share/ammonite-splash/themes";
pub const DEFAULT_CHIME: &str = "/usr/share/ammonite-splash/chime.wav";

/// Log a line to stderr with a stable prefix (journal / initrd log friendly).
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { eprintln!("ammonite-splash: {}", format!($($arg)*)) };
}
