//! Quick save and Save As both stage in the destination directory, flush,
//! then rename without replacing an existing file.
use super::Export;
use cookie_cutter_core::config::SaveConfig;
use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::{
    Win32::{
        Foundation::SYSTEMTIME,
        Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW},
        System::{Com::CoTaskMemFree, SystemInformation::GetSystemTime},
        UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures,
            KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
        },
    },
    core::GUID,
};

fn folder(id: &GUID) -> Result<PathBuf, String> {
    let mut address = ptr::null_mut();
    // SAFETY: the known-folder API allocates a nul-terminated string. Copy it
    // before releasing it, including when the known folder is redirected.
    unsafe {
        let hr = SHGetKnownFolderPath(
            id,
            KF_FLAG_DONT_VERIFY as u32,
            ptr::null_mut(),
            &mut address,
        );
        let result = if hr < 0 || address.is_null() {
            Err(format!(
                "Windows could not resolve the save folder ({hr:#x})."
            ))
        } else {
            let name = windows::core::PWSTR(address);
            Ok(PathBuf::from(OsString::from_wide(name.as_wide())))
        };
        CoTaskMemFree(address.cast());
        result
    }
}

fn valid_component(s: &str) -> bool {
    !s.is_empty()
        && !s.ends_with([' ', '.'])
        && !s.contains(['/', '\\', '<', '>', ':', '"', '|', '?', '*'])
        && !s.chars().any(char::is_control)
        && !reserved_device(s)
}

fn reserved_device(s: &str) -> bool {
    let base = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        base.as_str(),
        "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
    ) || base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn quick_path(config: &SaveConfig) -> Result<PathBuf, String> {
    let (key, suffix) = config
        .directory
        .split_once(':')
        .ok_or("Invalid save folder.")?;
    let id = match key {
        "xdg-pictures" => FOLDERID_Pictures,
        "xdg-documents" => FOLDERID_Documents,
        "xdg-download" => FOLDERID_Downloads,
        "xdg-desktop" => FOLDERID_Desktop,
        _ => return Err("Unknown save folder.".into()),
    };
    let mut date = SYSTEMTIME::default();
    // SAFETY: GetSystemTime initializes the complete UTC SYSTEMTIME value.
    unsafe { GetSystemTime(&mut date) };
    expand(config, folder(&id)?, suffix, date)
}

fn expand(
    config: &SaveConfig,
    mut root: PathBuf,
    suffix: &str,
    utc: SYSTEMTIME,
) -> Result<PathBuf, String> {
    let year = format!("{:04}", utc.wYear);
    let month = format!("{:02}", utc.wMonth);
    let day = format!("{:02}", utc.wDay);
    let suffix = suffix
        .replace("{year}", &year)
        .replace("{month}", &month)
        .replace("{day}", &day);
    for part in suffix.split('/') {
        if !valid_component(part) {
            return Err("The save folder contains an invalid Windows path component.".into());
        }
        root.push(part);
    }
    let date = format!("{year}-{month}-{day}");
    let time = format!("{:02}-{:02}-{:02}", utc.wHour, utc.wMinute, utc.wSecond);
    let name = config
        .filename
        .replace("{date}", &date)
        .replace("{time}", &time);
    if !valid_component(&name) {
        return Err("The screenshot template gives an invalid Windows file name.".into());
    }
    Ok(root.join(name))
}

struct Staged(PathBuf);

impl Staged {
    fn write(directory: &Path, bytes: &[u8]) -> io::Result<Self> {
        let name = directory.join(format!(".cookie-cutter-{}.partial", uuid::Uuid::new_v4()));
        let mut file = fs::File::create_new(&name)?;
        let guard = Self(name);
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(guard)
    }

    fn publish(mut self, stem: &str, suffix: &str, next: &mut usize) -> io::Result<()> {
        fn wide(path: &Path) -> Vec<u16> {
            path.as_os_str().encode_wide().chain([0]).collect()
        }
        let source = wide(&self.0);
        for _ in 0..10_000 {
            let index = *next;
            *next += 1;
            let name = if index == 1 {
                format!("{stem}.{suffix}")
            } else {
                format!("{stem}-{index}.{suffix}")
            };
            let destination = wide(&self.0.with_file_name(name));
            // SAFETY: both paths are absolute, live and nul-terminated. Omitting
            // MOVEFILE_REPLACE_EXISTING prevents racing writers from clobbering
            // another capture or the source of an imported image.
            if unsafe {
                MoveFileExW(
                    source.as_ptr(),
                    destination.as_ptr(),
                    MOVEFILE_WRITE_THROUGH,
                )
            } != 0
            {
                self.0.clear();
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Too many screenshots with this name.",
        ))
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

pub(super) fn publish(
    config: &SaveConfig,
    path: Option<PathBuf>,
    exports: &[Export],
) -> Result<(), String> {
    let create = path.is_none() && config.create_directory;
    let target = match path {
        Some(path) => path,
        None => quick_path(config)?,
    };
    let Some((stem, suffix)) = target
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|s| valid_component(s).then_some(s)?.rsplit_once('.'))
    else {
        return Err("Choose a valid Windows PNG file name.".into());
    };
    if !target.is_absolute() || stem.is_empty() || !suffix.eq_ignore_ascii_case("png") {
        return Err("Choose an absolute PNG path.".into());
    }
    let directory = target.parent().ok_or("A destination folder is required.")?;
    if create {
        fs::create_dir_all(directory)
            .map_err(|e| format!("Could not create the screenshot folder: {e}"))?;
    }
    let directory = directory
        .canonicalize()
        .map_err(|e| format!("Cannot access the screenshot folder: {e}"))?;
    let pending = exports
        .iter()
        .map(|e| Staged::write(&directory, &e.png))
        .collect::<io::Result<Vec<_>>>()
        .map_err(|e| format!("Could not write the screenshot: {e}"))?;
    let mut next = 1;
    for (index, staged) in pending.into_iter().enumerate() {
        staged.publish(stem, suffix, &mut next).map_err(|e| {
            format!(
                "Saved {index} of {} images. Could not save the next image: {e}",
                exports.len()
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_templates_reject_windows_traversal_and_device_names() {
        let now = SYSTEMTIME {
            wYear: 2026,
            wMonth: 8,
            wDay: 1,
            wHour: 9,
            wMinute: 16,
            wSecond: 42,
            ..SYSTEMTIME::default()
        };
        let config = SaveConfig::default();
        let root = PathBuf::from(r"C:\Path");
        assert_eq!(
            expand(&config, root.clone(), "Shots/{year}/{month}/{day}", now).unwrap(),
            root.join("Shots/2026/08/01/Screenshot_2026-08-01_09-16-42.png")
        );
        for invalid in [
            "../Test", ".. /Test", "C:temp", "COM3", "Nul.png", "abc:xyz", "a//b",
        ] {
            assert!(expand(&config, root.clone(), invalid, now).is_err());
        }
    }

    #[test]
    fn batch_save_preserves_existing_bytes_and_discards_unpublished_files() {
        let directory = std::env::temp_dir().join(format!("cc-save-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let target = directory.join("source.PNG");
        fs::write(&target, b"original").unwrap();
        let exports = [1u8, 2].map(|n| Export {
            png: vec![n],
            left: 0.,
            top: 0.,
        });
        publish(&SaveConfig::default(), Some(target.clone()), &exports).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(fs::read(directory.join("source-2.PNG")).unwrap(), [1]);
        assert_eq!(fs::read(directory.join("source-3.PNG")).unwrap(), [2]);
        drop(Staged::write(&directory, b"not published").unwrap());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 3);
        fs::remove_dir_all(directory).unwrap();
    }
}
