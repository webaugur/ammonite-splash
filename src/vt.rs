//! Optional KD_GRAPHICS VT mode so fbcon never paints over the splash.
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

const KDSETMODE: u64 = 0x4B3A;
const KD_TEXT: libc::c_long = 0;
const KD_GRAPHICS: libc::c_long = 1;

pub struct KdGuard { tty: File }

impl KdGuard {
    pub fn enter(path: &Path) -> Result<KdGuard, String> {
        let tty = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: KDSETMODE takes an integer argument.
        if unsafe { libc::ioctl(tty.as_raw_fd(), KDSETMODE as _, KD_GRAPHICS) } != 0 {
            return Err(format!("KDSETMODE graphics on {}: {}", path.display(), std::io::Error::last_os_error()));
        }
        Ok(KdGuard { tty })
    }
    /// Back to text mode (only when no compositor took over the VT).
    pub fn restore_text(&self) {
        // SAFETY: as above.
        unsafe { libc::ioctl(self.tty.as_raw_fd(), KDSETMODE as _, KD_TEXT) };
    }
}
