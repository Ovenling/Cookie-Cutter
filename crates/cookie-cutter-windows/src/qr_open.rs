//! Only open a validated web link on a direct user action.
pub struct OpenLink(String);
impl OpenLink {
    pub fn new(url: String) -> Self {
        Self(url)
    }
    pub fn poll(&mut self) -> Option<Result<bool, String>> {
        let Some(link) = crate::qr::web_link(&self.0) else {
            return Some(Err("Not a web link".into()));
        };
        let uri: Vec<_> = link.encode_utf16().chain([0]).collect();
        // SAFETY: shell takes a NUL-terminated absolute URL and no command arguments.
        let result = unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                windows_sys::core::w!("open"),
                uri.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        } as isize;
        Some(if result > 32 {
            Ok(true)
        } else {
            Err(format!("Windows could not open the link ({result})"))
        })
    }
}
