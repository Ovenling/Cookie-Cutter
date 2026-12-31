//! Validated, sparse settings transactions. Filesystem and IPC work run off the UI thread.
use cookie_cutter_core::{Config, shortcuts::KeyChord};
#[cfg(not(windows))]
use cookie_cutter_daemon::{ConfigLoader, config::global_shortcuts_supported};
#[cfg(not(windows))]
use cookie_cutter_ipc::{
    APP_RUNTIME_DIR, BlockingClient, ConfigReloadParams, Request, RequestBody, ResponseResult,
    RuntimePaths,
};
#[cfg(windows)]
use cookie_cutter_windows::config::{ConfigLoader, global_shortcuts_supported};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
#[cfg(not(windows))]
use std::{os::unix::fs::OpenOptionsExt, time::Duration};
use toml::Value;
use toml_edit::{DocumentMut, Item, Table};

const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Clone)]
pub struct Settings {
    pub values: Value,
    pub defaults: std::sync::Arc<Value>,
    /// None on unsupported desktops. Overrides live in the draft so Restore
    /// can remove them and Undo can distinguish inheritance from an empty list.
    pub inherited_capture: Option<Vec<KeyChord>>,
    pub(super) original: Value,
    path: PathBuf,
    original_file: Option<String>,
    loader: ConfigLoader,
}

pub struct Saved {
    pub settings: Settings,
    pub notice: String,
}

impl Settings {
    #[cfg(test)]
    pub fn test_defaults() -> Self {
        let values = Value::try_from(Config::default()).unwrap();
        Self {
            defaults: std::sync::Arc::new(values.clone()),
            original: values.clone(),
            values,
            inherited_capture: None,
            path: PathBuf::new(),
            original_file: None,
            loader: ConfigLoader::from_files(Vec::new(), None),
        }
    }
    #[cfg(windows)]
    pub fn load() -> Result<Self, String> {
        let path = cookie_cutter_windows::config_path();
        Self::load_from(
            ConfigLoader::from_files(Vec::new(), Some(path.clone())),
            path,
        )
    }

    #[cfg(not(windows))]
    pub fn load() -> Result<Self, String> {
        let root = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
            .ok_or("Cannot locate your settings directory.")?;
        let path = root.join(APP_RUNTIME_DIR).join("config.toml");
        Self::load_from(ConfigLoader::discover(), path)
    }

    fn load_from(loader: ConfigLoader, path: PathBuf) -> Result<Self, String> {
        Self::load_for_session(loader, path, global_shortcuts_supported())
    }

    fn load_for_session(
        loader: ConfigLoader,
        path: PathBuf,
        supported: bool,
    ) -> Result<Self, String> {
        let loader = loader.with_global_shortcuts(supported);
        let loaded = loader.load().map_err(|e| e.to_string())?;
        let mut values = Value::try_from(&loaded.config).map_err(|e| e.to_string())?;
        let original_file = read_file(&path)?;
        let inherited_capture = if supported {
            let mut user: Value = toml::from_str(original_file.as_deref().unwrap_or_default())
                .map_err(|e| e.to_string())?;
            if user
                .get_mut("global_shortcuts")
                .and_then(Value::as_table_mut)
                .and_then(|table| table.remove("capture"))
                .is_some()
            {
                // Simulate just this one removal. Other user overrides can be
                // necessary to make the rest of the merged configuration valid.
                let restored = toml::to_string(&user).map_err(|e| e.to_string())?;
                let inherited = loader
                    .load_replacing(&path, &restored)
                    .map_err(|e| e.to_string())?;
                Some(inherited.config.global_shortcuts.capture)
            } else {
                values["global_shortcuts"]
                    .as_table_mut()
                    .unwrap()
                    .remove("capture");
                Some(loaded.config.global_shortcuts.capture)
            }
        } else {
            None
        };
        let defaults = loader
            .load_replacing(&path, "schema_version = 1\n")
            .map(|l| l.config)
            .unwrap_or_default();
        Ok(Self {
            defaults: std::sync::Arc::new(Value::try_from(defaults).map_err(|e| e.to_string())?),
            original: values.clone(),
            values,
            inherited_capture,
            path,
            original_file,
            loader,
        })
    }

    pub fn changed(&self) -> Vec<Vec<String>> {
        let mut paths = Vec::new();
        differences(&self.original, &self.values, &mut Vec::new(), &mut paths);
        paths
    }

    pub fn dirty(&self) -> bool {
        self.values != self.original
    }

    pub fn validate(&self) -> Result<Config, String> {
        Config::from_toml(&toml::to_string(&self.values).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())
    }

    pub fn save(self) -> Result<Saved, String> {
        self.save_inner(true)
    }

    fn save_inner(self, reload: bool) -> Result<Saved, String> {
        self.validate()?;
        // A stable advisory lock coordinates all settings-window transactions.
        // Do not unlink the lock file: another process may already hold its inode.
        let directory = self.path.parent().ok_or("Invalid settings directory.")?;
        fs::create_dir_all(directory)
            .map_err(|e| format!("Cannot create settings directory: {e}"))?;
        let mut options = private_file();
        #[cfg(windows)]
        options.share_mode(0);
        let lock = options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(".settings.lock"))
            .map_err(|e| format!("Cannot lock settings: {e}"))?;
        #[cfg(windows)]
        let _guard = lock;
        #[cfg(not(windows))]
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
            |_| "Settings are being saved in another window. Try Apply again.".to_owned(),
        )?;
        let latest = read_file(&self.path)?;
        if latest != self.original_file {
            return Err("Settings changed in another program. Use Discard to load the latest values, then make your edits again.".into());
        }
        let mut document = latest
            .as_deref()
            .unwrap_or("schema_version = 1\n")
            .parse::<DocumentMut>()
            .map_err(|e| e.to_string())?;
        let canonical = toml::to_string_pretty(&self.values)
            .map_err(|e| e.to_string())?
            .parse::<DocumentMut>()
            .map_err(|e| e.to_string())?;
        for path in self.changed() {
            if path.first().is_some_and(|p| p != "global_shortcuts")
                && let Some(default) = path
                    .iter()
                    .try_fold(self.defaults.as_ref(), |v, k| v.get(k))
                && path.iter().try_fold(&self.values, |v, k| v.get(k)) == Some(default)
            {
                remove(document.as_item_mut(), &path)?;
                continue;
            }
            let mut source = Some(canonical.as_item());
            for key in &path {
                source = source.and_then(|item| item.get(key));
            }
            if let Some(source) = source {
                put(document.as_item_mut(), &path, source.clone())?;
            } else {
                remove(document.as_item_mut(), &path)?;
            }
        }
        let text = document.to_string();
        if text.len() as u64 > MAX_BYTES {
            return Err("Settings are too large to save.".into());
        }
        // Replacing the user layer also validates removals and inherited values.
        self.loader
            .load_replacing(&self.path, &text)
            .map_err(|e| e.to_string())?;
        atomic_write(&self.path, &text, self.original_file.as_deref())?;
        let notice = if reload {
            reload_notice()
        } else {
            "Saved.".into()
        };
        // Saving succeeded even if live application was unavailable. Keep the
        // saved transaction clean; never claim the daemon accepted a rejected reload.
        let loaded = Self::load_for_session(
            self.loader.clone(),
            self.path.clone(),
            self.inherited_capture.is_some(),
        );
        let settings = match loaded {
            Ok(settings) => settings,
            Err(_) => Self {
                defaults: self.defaults,
                original: self.values.clone(),
                values: self.values,
                inherited_capture: self.inherited_capture,
                path: self.path,
                original_file: Some(text),
                loader: self.loader,
            },
        };
        Ok(Saved { settings, notice })
    }
}

fn differences(
    before: &Value,
    after: &Value,
    path: &mut Vec<String>,
    result: &mut Vec<Vec<String>>,
) {
    if let (Some(before), Some(after)) = (before.as_table(), after.as_table()) {
        for (key, value) in after {
            path.push(key.clone());
            if let Some(old) = before.get(key) {
                differences(old, value, path, result);
            } else {
                result.push(path.clone());
            }
            path.pop();
        }
        for key in before.keys().filter(|key| !after.contains_key(*key)) {
            path.push(key.clone());
            result.push(path.clone());
            path.pop();
        }
    } else if before != after {
        result.push(path.clone());
    }
}

fn remove(target: &mut Item, path: &[String]) -> Result<(), String> {
    let Some((key, rest)) = path.split_first() else {
        return Err("Invalid setting path.".into());
    };
    let table = target
        .as_table_like_mut()
        .ok_or("Invalid settings table.")?;
    if rest.is_empty() {
        table.remove(key);
    } else if let Some(child) = table.get_mut(key) {
        remove(child, rest)?;
    }
    Ok(())
}

fn put(target: &mut Item, path: &[String], value: Item) -> Result<(), String> {
    let Some((key, rest)) = path.split_first() else {
        return Err("Invalid setting path.".into());
    };
    let inline = target.as_inline_table().is_some();
    let table = target
        .as_table_like_mut()
        .ok_or("Invalid settings table.")?;
    if rest.is_empty() {
        // Preserve the user's comment and surrounding whitespace on edited values.
        let mut value = value;
        if let (Some(old), Some(new)) = (
            table.get(key).and_then(Item::as_value),
            value.as_value_mut(),
        ) {
            *new.decor_mut() = old.decor().clone();
        }
        table.insert(key, value);
    } else {
        if !table.contains_key(key) {
            let child = if inline {
                Item::Value(toml_edit::Value::InlineTable(toml_edit::InlineTable::new()))
            } else {
                let mut table_value = Table::new();
                table_value.set_implicit(true);
                Item::Table(table_value)
            };
            table.insert(key, child);
        }
        put(
            table.get_mut(key).ok_or("Missing settings table.")?,
            rest,
            value,
        )?;
    }
    Ok(())
}

fn read_file(path: &Path) -> Result<Option<String>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read settings: {e}")),
    };
    if file.metadata().map_err(|e| e.to_string())?.len() > MAX_BYTES {
        return Err("Settings file is too large.".into());
    }
    let mut text = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_BYTES {
        return Err("Settings file is too large.".into());
    }
    Ok(Some(text))
}

fn private_file() -> OpenOptions {
    #[cfg(windows)]
    {
        OpenOptions::new()
    }
    #[cfg(not(windows))]
    {
        let mut options = OpenOptions::new();
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        options
    }
}

fn atomic_write(path: &Path, text: &str, expected: Option<&str>) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("The settings file is a link and cannot be replaced. Choose a writable settings file first.".into());
    }
    if let Ok(metadata) = fs::metadata(path) {
        if metadata.permissions().readonly() {
            return Err("The settings file is read-only. Your edits have not been saved.".into());
        }
        // Opening without truncate checks the actual user's write permissions.
        private_file()
            .write(true)
            .open(path)
            .map_err(|e| format!("The settings file cannot be written: {e}"))?;
    }
    let directory = path.parent().ok_or("Invalid settings directory.")?;
    fs::create_dir_all(directory).map_err(|e| format!("Cannot create settings directory: {e}"))?;
    let temp = directory.join(format!(".settings-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = private_file()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| format!("Cannot save settings: {e}"))?;
        file.write_all(text.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        drop(file);
        if read_file(path)?.as_deref() != expected {
            return Err("Settings changed while saving. Discard and try again.".into());
        }
        fs::rename(&temp, path).map_err(|e| format!("Cannot replace settings: {e}"))?;
        #[cfg(not(windows))]
        fs::File::open(directory)
            .and_then(|d| d.sync_all())
            .map_err(|e| format!("Settings saved, but durability could not be confirmed: {e}"))?;
        Ok(())
    })();
    if temp.exists() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(windows)]
fn reload_notice() -> String {
    use crate::control::{Request, Response, request};
    match request(Request::Reload, &[]) {
        Ok(Response::Reloaded) => "Settings applied.".into(),
        Ok(Response::Stopped) => "Saved. Changes will be used when Cookie Cutter starts.".into(),
        Ok(Response::Failed(message)) => {
            format!("Saved, but Cookie Cutter could not apply the changes: {message}")
        }
        Err(error) => format!("Saved, but Cookie Cutter could not apply the changes: {error}"),
        Ok(_) => "Saved. Cookie Cutter did not confirm the reload.".into(),
    }
}

#[cfg(not(windows))]
fn reload_notice() -> String {
    let Ok(paths) = RuntimePaths::discover() else {
        return "Saved. Changes will be used when Cookie Cutter starts.".into();
    };
    if !paths.control_socket().exists() {
        return "Saved. Changes will be used when Cookie Cutter starts.".into();
    }
    let result = (|| {
        let mut client = BlockingClient::connect_runtime(&paths, Duration::from_secs(6))
            .map_err(|e| e.to_string())?;
        let response = client
            .request(&Request::new(RequestBody::ConfigReload(
                ConfigReloadParams {},
            )))
            .map_err(|e| e.to_string())?;
        if let Some(error) = response.error {
            return Err(error.message);
        }
        match response.result {
            Some(ResponseResult::ConfigReload(result)) if result.reloaded => Ok(()),
            _ => Err("Unexpected reload response.".into()),
        }
    })();
    match result {
        Ok(()) => "Settings applied.".into(),
        Err(error) => format!("Saved, but Cookie Cutter could not apply the changes: {error}"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    struct Fixture {
        root: PathBuf,
        base: PathBuf,
        user: PathBuf,
    }
    impl Fixture {
        fn new(base: &str, user: Option<&str>) -> Self {
            let root = std::env::temp_dir().join(format!(
                "cookie-cutter-settings-test-{}",
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            let base_path = root.join("config.nix.toml");
            fs::write(&base_path, base).unwrap();
            let user_path = root.join("config.toml");
            if let Some(text) = user {
                fs::write(&user_path, text).unwrap();
            }
            Self {
                root,
                base: base_path,
                user: user_path,
            }
        }
        fn load(&self) -> Settings {
            Settings::load_from(
                ConfigLoader::from_files(vec![self.base.clone()], Some(self.user.clone())),
                self.user.clone(),
            )
            .unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    #[test]
    fn resetting_a_field_removes_its_override_and_tracks_managed_defaults() {
        let f = Fixture::new(
            "schema_version=1\n[capture]\ninclude_cursor=true\n",
            Some("schema_version=1\n[capture]\ninclude_cursor=false\n"),
        );
        let mut settings = f.load();
        settings.values["capture"]["include_cursor"] =
            settings.defaults["capture"]["include_cursor"].clone();
        settings.save_inner(false).unwrap();
        assert!(
            !fs::read_to_string(&f.user)
                .unwrap()
                .contains("include_cursor")
        );
        fs::write(
            &f.base,
            "schema_version=1\n[capture]\ninclude_cursor=false\n",
        )
        .unwrap();
        assert_eq!(
            f.load().values["capture"]["include_cursor"],
            Value::Boolean(false)
        );
    }
    #[test]
    fn unrelated_saves_preserve_even_unsupported_capture_bindings() {
        let raw = "[global_shortcuts]\ncapture = ['not a real key'] # keep this\n";
        let f = Fixture::new(
            "schema_version=1\n",
            Some(&format!("schema_version=1\n{raw}")),
        );
        let loader = ConfigLoader::from_files(vec![f.base.clone()], Some(f.user.clone()));
        let mut settings = Settings::load_for_session(loader, f.user.clone(), false).unwrap();
        assert!(settings.inherited_capture.is_none());
        settings.values["capture"]["include_cursor"] = Value::Boolean(true);
        settings.save_inner(false).unwrap();
        assert!(fs::read_to_string(f.user.clone()).unwrap().contains(raw));
    }

    #[test]
    fn clearing_then_restoring_a_capture_shortcut_removes_only_the_user_override() {
        let f = Fixture::new(
            "schema_version=1\n[global_shortcuts]\ncapture=['PrintScreen']\n",
            None,
        );
        let loader = ConfigLoader::from_files(vec![f.base.clone()], Some(f.user.clone()));
        let mut settings =
            Settings::load_for_session(loader.clone(), f.user.clone(), true).unwrap();
        let original = settings.values.clone();
        assert!(original["global_shortcuts"].get("capture").is_none());
        let mut history = super::super::history::History::default();
        settings.values["global_shortcuts"]
            .as_table_mut()
            .unwrap()
            .insert("capture".into(), Value::Array(vec![]));
        history.record(original, &settings.values, None, 0.);
        let mut saved = settings.save_inner(false).unwrap().settings;
        assert_eq!(
            saved.inherited_capture.as_ref().unwrap()[0].to_string(),
            "PrintScreen"
        );
        assert!(
            loader
                .load()
                .unwrap()
                .config
                .global_shortcuts
                .capture
                .is_empty()
        );
        history.undo(&mut saved.values);
        assert!(saved.values["global_shortcuts"].get("capture").is_none());
        saved.save_inner(false).unwrap();
        assert_eq!(
            loader.load().unwrap().config.global_shortcuts.capture[0].to_string(),
            "PrintScreen"
        );
    }

    #[test]
    fn redo_after_apply_keeps_removed_pantry_shelf_inherited() {
        for edit_command in [false, true] {
            let f = Fixture::new(
                "schema_version=1\n[pantry]\nshelf='managed shelf'\n",
                Some("schema_version=1\n[pantry]\nshelf='work shelf'\n"),
            );
            let mut settings = f.load();
            let before = settings.values.clone();
            settings.values["pantry"]
                .as_table_mut()
                .unwrap()
                .remove("shelf");
            let mut history = super::super::history::History::default();
            history.record(before, &settings.values, None, 0.);
            settings = settings.save_inner(false).unwrap().settings;
            assert_eq!(
                settings.values["pantry"]["shelf"].as_str(),
                Some("managed shelf")
            );

            if edit_command {
                let before = settings.values.clone();
                settings.values["pantry"]["command"] = Value::String("custom-pantry".into());
                history.record(before, &settings.values, None, 1.);
                settings = settings.save_inner(false).unwrap().settings;
                history.undo(&mut settings.values);
                settings = settings.save_inner(false).unwrap().settings;
                assert_eq!(
                    settings.values["pantry"]["command"].as_str(),
                    Some("pantry")
                );
            }
            history.undo(&mut settings.values);
            settings = settings.save_inner(false).unwrap().settings;
            assert_eq!(
                settings.values["pantry"]["shelf"].as_str(),
                Some("work shelf")
            );
            history.redo(&mut settings.values);
            if edit_command {
                history.redo(&mut settings.values);
                assert_eq!(
                    settings.values["pantry"]["command"].as_str(),
                    Some("custom-pantry")
                );
            }
            settings.save_inner(false).unwrap();

            let saved: Value = toml::from_str(&fs::read_to_string(&f.user).unwrap()).unwrap();
            assert!(saved["pantry"].get("shelf").is_none());
            fs::write(
                &f.base,
                "schema_version=1\n[pantry]\nshelf='new managed shelf'\n",
            )
            .unwrap();
            assert_eq!(
                f.load().values["pantry"]["shelf"].as_str(),
                Some("new managed shelf")
            );
        }
    }

    #[test]
    fn undo_after_apply_detects_and_saves_removed_shortcut_overrides() {
        let f = Fixture::new(
            "schema_version=1\n",
            Some("schema_version=1\n# retain my note\n"),
        );
        let mut settings = f.load();
        let before = settings.values.clone();
        settings.values["editor"]
            .as_table_mut()
            .unwrap()
            .insert("shortcuts".into(), toml::from_str("pencil=[]").unwrap());
        let mut history = super::super::history::History::default();
        history.record(before.clone(), &settings.values, None, 0.);
        settings = settings.save_inner(false).unwrap().settings;
        assert!(!settings.dirty());

        history.undo(&mut settings.values);
        assert_eq!(settings.values, before);
        assert!(settings.dirty());
        assert_eq!(
            settings.changed(),
            vec![vec![
                "editor".to_owned(),
                "shortcuts".into(),
                "pencil".into()
            ]]
        );
        settings = settings.save_inner(false).unwrap().settings;
        assert!(!settings.dirty());
        assert_eq!(f.load().values, before);
        assert!(
            fs::read_to_string(&f.user)
                .unwrap()
                .contains("retain my note")
        );

        history.redo(&mut settings.values);
        assert!(settings.dirty());
        settings.save_inner(false).unwrap();
        assert!(
            f.load()
                .validate()
                .unwrap()
                .editor
                .shortcuts
                .effective(cookie_cutter_core::shortcuts::ShortcutAction::Pencil)
                .is_empty()
        );
    }

    #[test]
    fn removed_overrides_are_validated_against_fresh_lower_layers() {
        let f = Fixture::new(
            "schema_version=1\n[editor.shortcuts]\npencil=['F12']\n",
            Some("schema_version=1\neditor={shortcuts={brush=['F11']}} # retained\n"),
        );
        let mut settings = f.load();
        settings.values["editor"]["shortcuts"]
            .as_table_mut()
            .unwrap()
            .remove("brush");
        // The old user layer now conflicts, but removing it produces a valid file.
        fs::write(
            &f.base,
            "schema_version=1\n[editor.shortcuts]\npencil=['F11']\n",
        )
        .unwrap();
        settings.save_inner(false).unwrap();
        let config = f.load().validate().unwrap();
        use cookie_cutter_core::shortcuts::ShortcutAction;
        assert_eq!(
            config.editor.shortcuts.effective(ShortcutAction::Pencil)[0].to_string(),
            "F11"
        );
        assert_eq!(
            config.editor.shortcuts.effective(ShortcutAction::Brush)[0].to_string(),
            "B"
        );
        assert!(fs::read_to_string(&f.user).unwrap().contains("# retained"));
    }

    #[test]
    fn shortcut_unbinding_and_reset_override_nix_without_copying_unedited_actions() {
        let base = "schema_version=1\n[editor.shortcuts]\npencil=['F12']\nbrush=['F11']\n";
        let f = Fixture::new(base, None);
        let mut settings = f.load();
        settings.values["editor"]["shortcuts"]["pencil"] = Value::Array(vec![]);
        settings.save_inner(false).unwrap();
        let saved: Value = toml::from_str(&fs::read_to_string(&f.user).unwrap()).unwrap();
        assert_eq!(saved["editor"]["shortcuts"].as_table().unwrap().len(), 1);
        assert_eq!(saved["editor"]["shortcuts"]["pencil"], Value::Array(vec![]));
        let mut settings = f.load();
        settings.values["editor"]["shortcuts"]["pencil"] =
            Value::Array(vec![Value::String("P".into())]);
        settings.save_inner(false).unwrap();
        let loaded = f.load().validate().unwrap();
        use cookie_cutter_core::shortcuts::ShortcutAction;
        assert_eq!(
            loaded.editor.shortcuts.effective(ShortcutAction::Pencil)[0].to_string(),
            "P"
        );
        assert_eq!(
            loaded.editor.shortcuts.effective(ShortcutAction::Brush)[0].to_string(),
            "F11"
        );
        assert_eq!(fs::read_to_string(&f.base).unwrap(), base);
    }
    #[test]
    fn saves_only_changed_values_over_nix_and_preserves_comments_and_optionals() {
        let base =
            "schema_version=1\n[tools.text]\nfont_size=24.0\n[tools.arrow]\ncolor='#ff0000'\n";
        let user =
            "schema_version=1\n# keep this note\n[capture]\ninclude_cursor=true # keep cursor\n";
        let f = Fixture::new(base, Some(user));
        let mut s = f.load();
        s.values["tools"]["text"]["font_size"] = Value::Float(32.);
        s.save_inner(false).unwrap();
        let text = fs::read_to_string(&f.user).unwrap();
        assert!(text.contains("keep this note"));
        assert!(text.contains("keep cursor"));
        let v: Value = toml::from_str(&text).unwrap();
        assert_eq!(v["tools"]["text"]["font_size"].as_float(), Some(32.));
        assert!(v.get("profiles").is_none());
        assert!(v["tools"].get("arrow").is_none());
        assert!(v.get("save").is_none());
        assert_eq!(fs::read_to_string(&f.base).unwrap(), base);
        assert_eq!(
            f.load().values["tools"]["text"]["font_size"].as_float(),
            Some(32.)
        );
    }
    #[test]
    fn inline_tables_are_preserved_and_can_receive_nested_edits() {
        let f = Fixture::new(
            "schema_version=1\n",
            Some("schema_version=1\ntools={text={font_size=20.0}} # retained\n"),
        );
        let mut s = f.load();
        s.values["tools"]["text"]["font_size"] = Value::Float(30.);
        s.save_inner(false).unwrap();
        let text = fs::read_to_string(&f.user).unwrap();
        assert!(text.contains("# retained"));
        assert_eq!(
            f.load().values["tools"]["text"]["font_size"].as_float(),
            Some(30.)
        );
    }
    #[test]
    fn concurrent_edit_is_rejected_without_losing_external_changes() {
        let f = Fixture::new("schema_version=1\n", None);
        let mut s = f.load();
        s.values["capture"]["include_cursor"] = Value::Boolean(true);
        let external = "schema_version=1\n[save]\nfilename='External.png'\n";
        fs::write(&f.user, external).unwrap();
        assert!(
            s.save_inner(false)
                .err()
                .unwrap()
                .contains("another program")
        );
        assert_eq!(fs::read_to_string(&f.user).unwrap(), external);
    }
    #[test]
    fn two_windows_cannot_silently_overwrite_each_other() {
        let f = Fixture::new("schema_version=1\n", None);
        let mut one = f.load();
        let mut two = f.load();
        one.values["capture"]["include_cursor"] = Value::Boolean(true);
        two.values["capture"]["dim_amount"] = Value::Float(0.2);
        one.save_inner(false).unwrap();
        assert!(two.save_inner(false).is_err());
        assert_eq!(
            f.load().values["capture"]["include_cursor"].as_bool(),
            Some(true)
        );
    }
    #[cfg(unix)]
    #[test]
    fn read_only_file_is_not_replaced() {
        let text = "schema_version=1\n";
        let f = Fixture::new(text, Some(text));
        fs::set_permissions(&f.user, fs::Permissions::from_mode(0o444)).unwrap();
        let mut s = f.load();
        s.values["capture"]["include_cursor"] = Value::Boolean(true);
        assert!(s.save_inner(false).err().unwrap().contains("read-only"));
        assert_eq!(fs::read_to_string(&f.user).unwrap(), text);
    }
    #[cfg(unix)]
    #[test]
    fn symlinked_settings_are_not_replaced() {
        let f = Fixture::new("schema_version=1\n", None);
        std::os::unix::fs::symlink(&f.base, &f.user).unwrap();
        let mut s = f.load();
        s.values["capture"]["include_cursor"] = Value::Boolean(true);
        assert!(s.save_inner(false).is_err());
        assert!(
            fs::symlink_metadata(&f.user)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
    #[test]
    fn invalid_rolling_pin_executable_does_not_write() {
        let f = Fixture::new("schema_version=1\n", None);
        let mut s = f.load();
        s.values["rolling_pin"]["command"] = Value::String("   ".into());
        assert!(s.save_inner(false).is_err());
        assert!(!f.user.exists());
    }
    #[test]
    fn numbered_profiles_remain_independent_and_save_sparsely() {
        let f = Fixture::new("schema_version=1\n", None);
        let mut s = f.load();
        let before = s.values["profiles"]["2"].clone();
        s.values["profiles"]["1"]["brush"]["size"] = Value::Float(42.);
        s.save_inner(false).unwrap();
        let saved = f.load();
        assert_eq!(saved.values["profiles"]["2"], before);
        assert_eq!(
            saved.values["profiles"]["1"]["brush"]["size"].as_float(),
            Some(42.)
        );
        let v: Value = toml::from_str(&fs::read_to_string(&f.user).unwrap()).unwrap();
        assert_eq!(v["profiles"].as_table().unwrap().len(), 1);
    }
}
