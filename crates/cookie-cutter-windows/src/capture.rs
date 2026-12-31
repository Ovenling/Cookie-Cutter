//! Capture virtual-desktop pixels before creating any editor HWND. Work in
//! physical units throughout so a selection spanning different DPIs stays sharp.
use cookie_cutter_core::{Config, GlobalLogical, Point, Rect};
use std::{
    io::{self, Read},
    mem::size_of,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::*,
    },
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Bounds = Rect<GlobalLogical>;
pub struct Capture {
    pub size: [u32; 2],
    pub rgba: Vec<u8>,
    pub bounds: [i32; 4],
    pub active: Bounds,
    pub monitors: Vec<Bounds>,
    /// Visible top-level window rectangles in front-to-back order.
    pub windows: Vec<Bounds>,
}
pub fn desktop() -> [i32; 4] {
    // SAFETY: all indices are documented virtual-screen metrics.
    unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ]
    }
}
pub fn init_dpi() -> Result<()> {
    // SAFETY: this is the first call before creating any windows.
    unsafe {
        // The process default can already be locked by a manifest or a DLL.
        // Both GDI and the overlay HWND must use the same physical desktop.
        let mode = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
        SetProcessDpiAwarenessContext(mode);
        if SetThreadDpiAwarenessContext(mode).is_null() {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}
fn rect(r: RECT) -> Bounds {
    Rect {
        min: Point::new(f64::from(r.left), f64::from(r.top)),
        max: Point::new(f64::from(r.right), f64::from(r.bottom)),
    }
}
unsafe extern "system" fn monitor(_: HMONITOR, _: HDC, r: *mut RECT, ctx: LPARAM) -> i32 {
    // SAFETY: EnumDisplayMonitors borrows the output list synchronously.
    unsafe {
        (*(ctx as *mut Vec<Bounds>)).push(rect(*r));
    }
    1
}
unsafe extern "system" fn window(hwnd: HWND, ctx: LPARAM) -> i32 {
    // SAFETY: the callback accesses only window geometry and visibility, with
    // synchronous output pointers. No titles or accessibility data are read.
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let mut hidden = 0u32;
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&raw mut hidden).cast(),
            size_of::<u32>() as u32,
        );
        if hidden != 0 {
            return 1;
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        ) < 0
            && GetWindowRect(hwnd, &mut r) == 0
        {
            return 1;
        }
        if r.right > r.left && r.bottom > r.top {
            let windows = &mut *(ctx as *mut Vec<Bounds>);
            windows.push(rect(r));
            // Match the maximum desktop snapshot size of the Wayland providers.
            if windows.len() == 4096 {
                return 0;
            }
        }
    }
    1
}
fn check(config: &Config, w: u32, h: u32) -> Result<usize> {
    let limits = &config.limits;
    let count = u64::from(w) * u64::from(h);
    if count == 0
        || w.max(h) > limits.maximum_image_dimension
        || count > u64::from(limits.maximum_capture_megapixels) * 1_000_000
        || count > (u64::from(limits.maximum_image_memory_mib) << 20) / 16
    {
        return Err("Image exceeds configured capture or memory limits".into());
    }
    Ok(usize::try_from(count * 4)?)
}
pub fn take(config: &Config, import: bool) -> Result<Capture> {
    let bounds = desktop();
    let [x, y, w, h] = bounds;
    let mut monitors = Vec::new();
    let mut windows = Vec::new();
    // SAFETY: both callbacks complete before their stack-owned lists expire.
    unsafe {
        if EnumDisplayMonitors(
            null_mut(),
            std::ptr::null(),
            Some(monitor),
            (&raw mut monitors) as _,
        ) == 0
            || monitors.is_empty()
        {
            return Err(io::Error::last_os_error().into());
        }
        if !import
            && (config.capture.easy_window_selection
                || config.capture.easy_window_section_selection)
        {
            EnumWindows(Some(window), (&raw mut windows) as _);
        }
    }
    let mut pos = Default::default();
    // SAFETY: valid output pointer for the current screen position.
    unsafe {
        GetCursorPos(&mut pos);
    }
    let active = *monitors
        .iter()
        .find(|m: &&Bounds| m.contains(Point::new(f64::from(pos.x), f64::from(pos.y))))
        .unwrap_or(&monitors[0]);
    if import {
        let mut bytes = Vec::new();
        const LIMIT: u64 = 64 * 1024 * 1024;
        io::stdin().lock().take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err("Imported image exceeds 64 MiB".into());
        }
        let mut reader = image::ImageReader::new(io::Cursor::new(&bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(config.limits.maximum_image_dimension);
        limits.max_image_height = limits.max_image_width;
        limits.max_alloc = Some((u64::from(config.limits.maximum_image_memory_mib) << 20) / 2);
        reader.limits(limits);
        let decoder = reader.into_decoder()?;
        use image::ImageDecoder;
        let (iw, ih) = decoder.dimensions();
        check(config, iw, ih)?;
        let rgba = image::DynamicImage::from_decoder(decoder)?
            .into_rgba8()
            .into_raw();
        bytes.fill(0);
        return Ok(Capture {
            size: [iw, ih],
            rgba,
            bounds: [
                active.min.x as i32,
                active.min.y as i32,
                active.width() as i32,
                active.height() as i32,
            ],
            active,
            monitors: vec![],
            windows,
        });
    }
    let length = check(config, w.try_into()?, h.try_into()?)?;
    let mut rgba = vec![0; length];
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: this top-down 32-bit DIB has exactly w*h*4 bytes. Flush all
    // writes before borrowing its pixels. Always deselect before deletion.
    let ok = unsafe {
        let dc = GetDC(null_mut());
        if dc.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let mem = CreateCompatibleDC(dc);
        let mut data = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut data, null_mut(), 0);
        let mut ok = false;
        if !mem.is_null() && !bitmap.is_null() && !data.is_null() {
            let old = SelectObject(mem, bitmap);
            if !old.is_null() {
                if BitBlt(mem, 0, 0, w, h, dc, x, y, SRCCOPY | CAPTUREBLT) != 0 {
                    if config.capture.include_cursor {
                        draw_cursor(mem, x, y);
                    }
                    if GdiFlush() != 0 {
                        rgba.copy_from_slice(std::slice::from_raw_parts(data.cast::<u8>(), length));
                        ok = true;
                    }
                }
                SelectObject(mem, old);
            }
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !mem.is_null() {
            DeleteDC(mem);
        }
        ReleaseDC(null_mut(), dc);
        ok
    };
    if !ok {
        return Err("Windows could not capture this desktop".into());
    }
    for p in rgba.chunks_exact_mut(4) {
        p.swap(0, 2);
        p[3] = 255;
    }
    // Keep the physical offset of disconnected outputs without exporting
    // imaginary opaque pixels between them.
    if monitors.len() > 1 {
        for (row_index, row) in rgba.chunks_exact_mut(w as usize * 4).enumerate() {
            let sy = f64::from(y) + row_index as f64;
            if monitors
                .iter()
                .any(|m| m.min.y <= sy && m.max.y > sy && m.width() == f64::from(w))
            {
                continue;
            }
            for (i, pixel) in row.chunks_exact_mut(4).enumerate() {
                if !monitors
                    .iter()
                    .any(|m| m.contains(Point::new(f64::from(x) + i as f64, sy)))
                {
                    pixel.fill(0)
                }
            }
        }
    }
    Ok(Capture {
        size: [w as u32, h as u32],
        rgba,
        bounds,
        active,
        monitors,
        windows,
    })
}
unsafe fn draw_cursor(dc: HDC, x: i32, y: i32) {
    // SAFETY: GetIconInfo returns owned bitmaps and a borrowed system cursor.
    unsafe {
        let mut c = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        let mut icon = ICONINFO::default();
        if GetCursorInfo(&mut c) != 0
            && c.flags == CURSOR_SHOWING
            && GetIconInfo(c.hCursor, &mut icon) != 0
        {
            DrawIconEx(
                dc,
                c.ptScreenPos.x - x - icon.xHotspot as i32,
                c.ptScreenPos.y - y - icon.yHotspot as i32,
                c.hCursor,
                0,
                0,
                0,
                null_mut(),
                DI_NORMAL,
            );
            if !icon.hbmMask.is_null() {
                DeleteObject(icon.hbmMask);
            }
            if !icon.hbmColor.is_null() {
                DeleteObject(icon.hbmColor);
            }
        }
    }
}
