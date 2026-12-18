//! /dev/fb0 fallback (32 bpp only; single buffered with an off-screen back buffer).
use crate::output::{Canvas, Output};
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::Path;

const FBIOGET_VSCREENINFO: u64 = 0x4600;
const FBIOGET_FSCREENINFO: u64 = 0x4602;

#[repr(C)] #[derive(Default, Clone, Copy)]
struct Bitfield { offset: u32, length: u32, msb_right: u32 }
#[repr(C)] #[derive(Default, Clone, Copy)]
struct VarInfo { xres: u32, yres: u32, xres_virtual: u32, yres_virtual: u32, xoffset: u32, yoffset: u32,
    bits_per_pixel: u32, grayscale: u32, red: Bitfield, green: Bitfield, blue: Bitfield, transp: Bitfield,
    nonstd: u32, activate: u32, height: u32, width: u32, accel_flags: u32, pixclock: u32, left_margin: u32,
    right_margin: u32, upper_margin: u32, lower_margin: u32, hsync_len: u32, vsync_len: u32, sync: u32,
    vmode: u32, rotate: u32, colorspace: u32, reserved: [u32; 4] }
#[repr(C)] #[derive(Default, Clone, Copy)]
struct FixInfo { id: [u8; 16], smem_start: libc::c_ulong, smem_len: u32, type_: u32, type_aux: u32, visual: u32,
    xpanstep: u16, ypanstep: u16, ywrapstep: u16, line_length: u32, mmio_start: libc::c_ulong, mmio_len: u32,
    accel: u32, capabilities: u16, reserved: [u16; 2] }

pub struct FbOutput { _file: File, map: *mut u8, len: usize, w: u32, h: u32, line: usize, yoff: usize, swap_rb: bool, back: Vec<u32>, started: bool }

impl FbOutput {
    pub fn open(path: &Path) -> Result<FbOutput, String> {
        let file = OpenOptions::new().read(true).write(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let fd = file.as_raw_fd();
        let mut v = VarInfo::default();
        let mut f = FixInfo::default();
        // SAFETY: correctly sized structs for these fbdev ioctls.
        if unsafe { libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut v) } != 0 || unsafe { libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut f) } != 0 {
            return Err(format!("{}: fbdev ioctl: {}", path.display(), std::io::Error::last_os_error()));
        }
        if v.bits_per_pixel != 32 { return Err(format!("{}: {} bpp unsupported", path.display(), v.bits_per_pixel)); }
        let len = f.smem_len as usize;
        // SAFETY: mapping the framebuffer memory exposed by the driver.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        if map == libc::MAP_FAILED { return Err(format!("mmap fb: {}", std::io::Error::last_os_error())); }
        let (w, h) = (v.xres, v.yres);
        Ok(FbOutput { _file: file, map: map as *mut u8, len, w, h, line: f.line_length as usize, yoff: v.yoffset as usize,
            swap_rb: v.red.offset == 0 && v.blue.offset == 16, back: vec![0; w as usize * h as usize], started: false })
    }
}

impl Output for FbOutput {
    fn name(&self) -> &'static str { "fbdev" }
    fn size(&self) -> (u32, u32) { (self.w, self.h) }
    fn render(&mut self, draw: &mut dyn FnMut(&mut Canvas, bool)) -> Result<(), String> {
        let fresh = !self.started;
        self.started = true;
        draw(&mut Canvas { w: self.w, h: self.h, stride: self.w as usize, pixels: &mut self.back }, fresh);
        for y in 0..self.h as usize {
            let off = (y + self.yoff) * self.line;
            if off + self.w as usize * 4 > self.len { break; }
            let row = &self.back[y * self.w as usize..(y + 1) * self.w as usize];
            // SAFETY: bounds checked against the mapping length above.
            let dst = unsafe { std::slice::from_raw_parts_mut(self.map.add(off) as *mut u32, self.w as usize) };
            if self.swap_rb {
                for (d, s) in dst.iter_mut().zip(row) { *d = (s & 0xff00) | ((s >> 16) & 0xff) | ((s & 0xff) << 16); }
            } else { dst.copy_from_slice(row); }
        }
        Ok(())
    }
    fn deactivate(&mut self) -> Result<(), String> { Ok(()) }
}

impl Drop for FbOutput {
    fn drop(&mut self) {
        // SAFETY: our own mapping.
        unsafe { libc::munmap(self.map as *mut libc::c_void, self.len) };
    }
}
