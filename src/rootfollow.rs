//! Follow PID 1 across switch_root.
//!
//! A splash started in the initrd keeps running after switch_root (it is part of a unit with the
//! same name on the real root, and argv[0] starts with '@'), but its root directory is still the
//! old, now-emptied initramfs: /dev, /run, /proc and /sys were moved away under it. So /dev/dri,
//! /dev/snd and libasound vanish from its view. We keep an fd on /proc opened at start (it stays
//! valid across the mount move); when /proc/1/root no longer matches our "/", we chroot into
//! PID 1's root, which drops every reference to the old initramfs except our own executable.
use std::ffi::CString;
use std::io;

pub struct RootFollower { proc_fd: i32 }

fn stat_id(st: &libc::stat) -> (u64, u64) { (st.st_dev as u64, st.st_ino as u64) }

/// True when PID 1's root differs from ours (we are a leftover of the initrd).
pub fn roots_differ(ours: (u64, u64), pid1: (u64, u64)) -> bool { ours != pid1 }

impl RootFollower {
    pub fn new() -> io::Result<RootFollower> {
        let p = CString::new("/proc").unwrap();
        // SAFETY: plain open(2) of a directory with a valid C string.
        let fd = unsafe { libc::open(p.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        Ok(RootFollower { proc_fd: fd })
    }

    fn pid1_root(&self) -> io::Result<(u64, u64)> {
        let rel = CString::new("1/root").unwrap();
        // SAFETY: zeroed stat buffer filled by fstatat on our own fd.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(self.proc_fd, rel.as_ptr(), &mut st, 0) } != 0 { return Err(io::Error::last_os_error()); }
        Ok(stat_id(&st))
    }

    fn our_root() -> io::Result<(u64, u64)> {
        let slash = CString::new("/").unwrap();
        // SAFETY: as above.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::stat(slash.as_ptr(), &mut st) } != 0 { return Err(io::Error::last_os_error()); }
        Ok(stat_id(&st))
    }

    /// If PID 1 switched root, chroot into its root. Returns a log line when it did.
    pub fn check(&mut self) -> Option<String> {
        let (ours, pid1) = (Self::our_root().ok()?, self.pid1_root().ok()?);
        if !roots_differ(ours, pid1) { return None; }
        let rel = CString::new("1/root").unwrap();
        let dot = CString::new(".").unwrap();
        let slash = CString::new("/").unwrap();
        // SAFETY: open/fchdir/chroot/chdir with valid fds and C strings; we close what we open.
        unsafe {
            let fd = libc::openat(self.proc_fd, rel.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC);
            if fd < 0 { return Some(format!("switch_root seen but cannot open /proc/1/root: {}", io::Error::last_os_error())); }
            let ok = libc::fchdir(fd) == 0 && libc::chroot(dot.as_ptr()) == 0 && libc::chdir(slash.as_ptr()) == 0;
            let err = io::Error::last_os_error();
            libc::close(fd);
            if !ok { return Some(format!("switch_root seen but chroot into PID 1's root failed: {err}")); }
        }
        Some("followed switch_root: now using the real root's /dev, /run and libraries".into())
    }
}

impl Drop for RootFollower {
    // SAFETY: closing our own fd.
    fn drop(&mut self) { unsafe { libc::close(self.proc_fd); } }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_root_is_a_no_op() {
        assert!(!roots_differ((1, 2), (1, 2)));
        assert!(roots_differ((1, 2), (1, 3)) && roots_differ((5, 2), (1, 2)));
        // In a normal (non-initrd) process our root is PID 1's root: check() must do nothing.
        // (/proc/1/root may be unreadable without root: that also means "do nothing".)
        let mut f = RootFollower::new().unwrap();
        assert_eq!(f.check(), None);
    }
}
