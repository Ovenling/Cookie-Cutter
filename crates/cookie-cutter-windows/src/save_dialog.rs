//! The owning modal dialog remains above the always-on-top capture window.
use std::path::PathBuf;
use windows_sys::Win32::UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::GetActiveWindow};

pub struct SaveDialog;
impl SaveDialog {
    pub fn new() -> Self {
        Self
    }
    pub fn poll(&mut self) -> Option<Result<Option<PathBuf>, String>> {
        let mut file = vec![0u16; 32768];
        let filter: Vec<_> = "PNG image (*.png)\0*.png\0\0".encode_utf16().collect();
        let ext: Vec<_> = "png\0".encode_utf16().collect();
        // SAFETY: all string buffers stay alive during the synchronous dialog.
        unsafe {
            let mut dialog = OPENFILENAMEW {
                lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
                hwndOwner: GetActiveWindow(),
                lpstrFilter: filter.as_ptr(),
                lpstrFile: file.as_mut_ptr(),
                nMaxFile: file.len() as u32,
                lpstrDefExt: ext.as_ptr(),
                Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_DONTADDTORECENT,
                ..Default::default()
            };
            if GetSaveFileNameW(&mut dialog) == 0 {
                let code = CommDlgExtendedError();
                return Some(if code == 0 {
                    Ok(None)
                } else {
                    Err(format!("Windows file dialog failed ({code})"))
                });
            }
        }
        use std::os::windows::ffi::OsStringExt;
        let len = file.iter().position(|v| *v == 0).unwrap_or(file.len());
        Some(Ok(Some(std::ffi::OsString::from_wide(&file[..len]).into())))
    }
}
