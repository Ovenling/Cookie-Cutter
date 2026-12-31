//! Native PNG plus a top-down DIBV5, matching Rolling Pin's clipboard format.
use cookie_cutter_render::Image;
use std::{io, mem, ptr, slice, thread, time::Duration};
use windows_sys::{
    Win32::{
        Foundation::{GlobalFree, HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::CF_DIBV5,
        },
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
    },
    core::w,
};

struct Clipboard(HWND);

impl Clipboard {
    fn open() -> Result<Self, String> {
        // SAFETY: the built-in STATIC class requires no creation data. Use a
        // private, message-only owner even if a save dialog took activation.
        let window = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        for _ in 0..16 {
            // SAFETY: this thread owns the live window until clipboard close.
            if unsafe { OpenClipboard(window) } != 0 {
                return Ok(Self(window));
            }
            thread::sleep(Duration::from_millis(8));
        }
        // SAFETY: no clipboard ownership was acquired.
        unsafe { DestroyWindow(window) };
        Err("The Windows clipboard is busy. Please retry.".into())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: both operations run on the owning thread. All published
        // formats are eager HGLOBAL copies and survive destruction of the owner.
        unsafe {
            CloseClipboard();
            DestroyWindow(self.0);
        }
    }
}

struct Block(HGLOBAL);

impl Block {
    fn new(size: usize, fill: impl FnOnce(&mut [u8])) -> Result<Self, String> {
        // SAFETY: use movable, initialized memory as required by SetClipboardData.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size) };
        if handle.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        let block = Self(handle);
        // SAFETY: this block exclusively owns the size-byte allocation until
        // publication. The writable slice does not outlive the lock.
        unsafe {
            let data = GlobalLock(handle).cast::<u8>();
            if data.is_null() {
                return Err(io::Error::last_os_error().to_string());
            }
            fill(slice::from_raw_parts_mut(data, size));
            GlobalUnlock(handle);
        }
        Ok(block)
    }

    fn publish(mut self, _clipboard: &Clipboard, format: u32) -> Result<(), String> {
        // SAFETY: the current thread owns the open clipboard and this unlocked
        // HGLOBAL. On success Windows takes ownership, even after we exit.
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        self.0 = ptr::null_mut();
        Ok(())
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: only blocks not transferred to the clipboard remain.
            unsafe { GlobalFree(self.0) };
        }
    }
}

pub(super) fn copy(image: &Image, png: &[u8]) -> Result<(), String> {
    // SAFETY: static nul-terminated UTF-16 string.
    let format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if format == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let dib_size = u32::try_from(image.as_rgba().len())
        .map_err(|_| "The image exceeds the Windows clipboard size limit.")?;
    // Acquire and fill both blocks before replacing the previous clipboard.
    let png = Block::new(png.len(), |target| target.copy_from_slice(png))?;
    let dib = Block::new(DIB_HEADER + dib_size as usize, |target| {
        write_dib(target, image)
    })?;
    let clipboard = Clipboard::open()?;
    // SAFETY: called only on the thread that successfully opened the clipboard.
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    png.publish(&clipboard, format)?;
    dib.publish(&clipboard, u32::from(CF_DIBV5))
}

// Top-down BITMAPV5HEADER with explicit BGRA masks and sRGB color space.
// Windows can synthesize CF_DIB and CF_BITMAP for older consumers.
const DIB_HEADER: usize = 124;

fn write_dib(target: &mut [u8], image: &Image) {
    let (header, pixels) = target.split_at_mut(DIB_HEADER);
    for (offset, value) in [
        (0, 124u32),
        (4, image.width()),
        (8, image.height().wrapping_neg()),
        (12, (32 << 16) | 1), // 32 bits per pixel, one plane
        (16, 3),              // BI_BITFIELDS
        (
            20,
            u32::try_from(pixels.len()).expect("bounded RGBA buffer"),
        ),
        (40, 0x00ff_0000),
        (44, 0x0000_ff00),
        (48, 0x0000_00ff),
        (52, 0xff00_0000),
        (56, 0x7352_4742), // LCS_sRGB
        (108, 4),          // LCS_GM_IMAGES
    ] {
        header[offset..offset + mem::size_of::<u32>()].copy_from_slice(&value.to_le_bytes());
    }
    for (bgra, rgba) in pixels
        .chunks_exact_mut(4)
        .zip(image.as_rgba().chunks_exact(4))
    {
        bgra.copy_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_preserves_alpha_and_top_down_pixel_order() {
        let image = Image::from_rgba(1, 2, vec![200, 7, 0, 128, 5, 0, 255, 40]).unwrap();
        let mut dib = [0u8; DIB_HEADER + 8];
        write_dib(&mut dib, &image);
        assert_eq!(&dib[8..12], &(-2i32).to_le_bytes());
        assert_eq!(&dib[52..56], &0xff00_0000u32.to_le_bytes());
        assert_eq!(&dib[DIB_HEADER..], &[0, 7, 200, 128, 255, 0, 5, 40]);
    }
}
