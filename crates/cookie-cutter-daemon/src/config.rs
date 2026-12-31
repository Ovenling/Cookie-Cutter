#[cfg(not(windows))]
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cookie_cutter_core::config::CONFIG_SCHEMA_VERSION;
use cookie_cutter_core::{Config, CoreError};
use thiserror::Error;
use toml::Value;

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// Check whether this session supports application-managed shortcuts.
pub fn global_shortcuts_supported() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(ovenling_hotkeys::supported)
}

/// XDG-aware, strictly validating configuration loader.
#[derive(Debug, Clone)]
pub struct ConfigLoader {
    system_files: Vec<PathBuf>,
    user_files: Vec<PathBuf>,
    global_shortcuts: bool,
}

impl ConfigLoader {
    #[cfg(not(windows))]
    pub fn discover() -> Self {
        let config_dirs = env::var_os("XDG_CONFIG_DIRS")
            .map(|value| env::split_paths(&value).collect::<Vec<_>>())
            .filter(|paths| !paths.is_empty())
            .unwrap_or_else(|| vec![PathBuf::from("/etc/xdg")]);
        let user_root = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        Self::from_roots(config_dirs, user_root).with_global_shortcuts(global_shortcuts_supported())
    }

    /// Builds a loader from XDG roots. `system_roots` are in XDG search order
    /// (highest priority first); they are applied in reverse merge order.
    #[cfg(not(windows))]
    pub fn from_roots(system_roots: Vec<PathBuf>, user_root: Option<PathBuf>) -> Self {
        let system_files = system_roots
            .into_iter()
            .rev()
            .flat_map(|root| config_files(&root))
            .collect();
        let user_files = user_root
            .map(|root| config_files(&root).into_iter().collect())
            .unwrap_or_default();
        Self {
            system_files,
            user_files,
            global_shortcuts: true,
        }
    }

    pub fn from_files(system_files_low_to_high: Vec<PathBuf>, user_file: Option<PathBuf>) -> Self {
        Self {
            system_files: system_files_low_to_high,
            user_files: user_file.into_iter().collect(),
            global_shortcuts: true,
        }
    }

    /// Explicit paths validate offline by default. A runtime without a
    /// hotkey protocol must ignore that table before validating each layer.
    #[must_use]
    pub fn with_global_shortcuts(mut self, enabled: bool) -> Self {
        self.global_shortcuts = enabled;
        self
    }

    /// Loads every present layer, merges it over compiled defaults, and then
    /// validates and canonicalizes the complete configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigLoadError`] for unsafe or unreadable layers, schema and
    /// shape errors, or a semantically invalid merged document.
    pub fn load(&self) -> Result<LoadedConfig, ConfigLoadError> {
        self.load_inner(None)
    }

    /// Validate a proposed replacement layer against the current lower layers,
    /// without retaining keys removed from the old file or writing to disk.
    ///
    /// # Errors
    /// Returns an error if the path is not configured, a layer cannot be read,
    /// or the proposed configuration fails parsing or validation.
    pub fn load_replacing(
        &self,
        path: &Path,
        source: &str,
    ) -> Result<LoadedConfig, ConfigLoadError> {
        if !self
            .system_files
            .iter()
            .chain(&self.user_files)
            .any(|file| file == path)
        {
            return Err(ConfigLoadError::InvalidLayer {
                path: path.to_path_buf(),
                message: "replacement is not a configured layer".into(),
            });
        }
        if source.len() as u64 > MAX_CONFIG_BYTES {
            return Err(ConfigLoadError::TooLarge {
                path: path.to_path_buf(),
                size: source.len() as u64,
            });
        }
        self.load_inner(Some((path, source)))
    }

    fn load_inner(
        &self,
        replacement: Option<(&Path, &str)>,
    ) -> Result<LoadedConfig, ConfigLoadError> {
        let (config, layers) = self.resolve(replacement)?;
        let canonical_toml = config.to_toml().map_err(ConfigLoadError::Core)?;
        Ok(LoadedConfig {
            config,
            canonical_toml,
            layers,
        })
    }

    /// Load validated settings without formatting a second copy for display.
    ///
    /// # Errors
    /// Rejects the same invalid layers and settings as [`Self::load`].
    pub fn load_runtime(&self) -> Result<Config, ConfigLoadError> {
        let (config, _) = self.resolve(None)?;
        config.validate().map_err(ConfigLoadError::Core)?;
        Ok(config)
    }

    fn resolve(
        &self,
        replacement: Option<(&Path, &str)>,
    ) -> Result<(Config, Vec<PathBuf>), ConfigLoadError> {
        // Merge only explicit overrides. Config's serde defaults and the tool
        // profile deserializer supply missing fields after all layers agree.
        let mut merged = Value::Table(toml::Table::new());
        let mut layers = Vec::new();

        for path in self.system_files.iter().chain(&self.user_files) {
            let source = if let Some((_, source)) = replacement.filter(|(file, _)| *file == path) {
                Some(source.to_owned())
            } else {
                read_optional(path)?
            };
            let Some(source) = source else {
                continue;
            };
            let layer = validate_layer(path, &source, self.global_shortcuts)?;
            merge(&mut merged, layer);
            layers.push(path.clone());
        }

        let config = merged
            .try_into::<Config>()
            .map_err(|error| ConfigLoadError::Merged(error.to_string()))?;
        Ok((config, layers))
    }
}

#[cfg(not(windows))]
fn config_files(root: &Path) -> [PathBuf; 2] {
    let directory = root.join(cookie_cutter_ipc::APP_RUNTIME_DIR);
    [
        directory.join("config.nix.toml"),
        directory.join("config.toml"),
    ]
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    pub canonical_toml: String,
    pub layers: Vec<PathBuf>,
}

#[derive(Debug, Error)]
pub enum ConfigLoadError {
    #[error("could not inspect configuration layer {path}: {source}")]
    Metadata { path: PathBuf, source: io::Error },
    #[error("configuration layer {path} is too large ({size} bytes; limit is {MAX_CONFIG_BYTES})")]
    TooLarge { path: PathBuf, size: u64 },
    #[error("could not read configuration layer {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("configuration layer {path} is not valid UTF-8 TOML: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("configuration layer {path} must declare schema_version = {CONFIG_SCHEMA_VERSION}")]
    MissingSchema { path: PathBuf },
    #[error(
        "configuration layer {path} uses schema version {found}; expected {CONFIG_SCHEMA_VERSION}"
    )]
    Schema { path: PathBuf, found: i64 },
    #[error("configuration layer {path} has an invalid schema shape: {message}")]
    InvalidLayer { path: PathBuf, message: String },
    #[error("could not serialize compiled defaults: {0}")]
    SerializeDefaults(String),
    #[error("could not validate merged configuration: {0}")]
    Merged(String),
    #[error(transparent)]
    Core(CoreError),
}

fn read_optional(path: &Path) -> Result<Option<String>, ConfigLoadError> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigLoadError::Metadata {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(ConfigLoadError::TooLarge {
            path: path.to_path_buf(),
            size: metadata.len(),
        });
    }
    fs::read_to_string(path)
        .map(Some)
        .map_err(|source| ConfigLoadError::Read {
            path: path.to_path_buf(),
            source,
        })
}

fn validate_layer(
    path: &Path,
    source: &str,
    global_shortcuts: bool,
) -> Result<Value, ConfigLoadError> {
    let mut value: Value = toml::from_str(source).map_err(|error| ConfigLoadError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    let schema = value
        .as_table()
        .and_then(|table| table.get("schema_version"))
        .and_then(Value::as_integer)
        .ok_or_else(|| ConfigLoadError::MissingSchema {
            path: path.to_path_buf(),
        })?;
    if schema != i64::from(CONFIG_SCHEMA_VERSION) {
        return Err(ConfigLoadError::Schema {
            path: path.to_path_buf(),
            found: schema,
        });
    }

    // Deserialize every layer independently to catch unknown keys, invalid
    // types, and enum spellings before recursive merging could obscure which
    // file introduced them. Do not run semantic validation yet: one layer may
    // intentionally supply one half of a cross-field constraint and a later
    // layer the other half. The fully merged document is validated below.
    if !global_shortcuts && let Some(table) = value.as_table_mut() {
        table.remove("global_shortcuts");
    }
    value
        .clone()
        .try_into::<Config>()
        .map_err(|error| ConfigLoadError::InvalidLayer {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    Ok(value)
}

fn merge(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Table(base), Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(&key) {
                    Some(base_value) => merge(base_value, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn fixture() -> PathBuf {
        let root = env::temp_dir().join(format!("cookie-cutter-config-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn unsupported_sessions_ignore_only_global_shortcuts_in_each_layer() {
        let path = Path::new("config.toml");
        let loader = ConfigLoader::from_files(vec![], Some(path.to_owned()));
        let source = "schema_version=1\n[global_shortcuts]\ncapture=42";
        assert!(loader.load_replacing(path, source).is_err());
        let unsupported = loader.with_global_shortcuts(false);
        let effective = unsupported.load_replacing(path, source).unwrap();
        assert!(effective.config.capture_hotkeys().is_empty());
        assert!(
            unsupported
                .load_replacing(path, "schema_version=1\nunknown=true")
                .is_err()
        );
    }

    #[test]
    fn runtime_settings_match_the_expanded_defaults_and_layered_profiles() {
        let root = fixture();
        let system = root.join("system.toml");
        let user = root.join("user.toml");
        let loader = ConfigLoader::from_files(vec![system.clone()], Some(user.clone()));
        assert_eq!(loader.load_runtime().unwrap(), Config::default());

        let mut expanded = Value::try_from(Config::default()).unwrap();
        for (path, source) in [
            (
                &system,
                "schema_version=1\n[profiles.1.pencil]\nwidth=7\n[capture]\ninclude_cursor=true",
            ),
            (
                &user,
                "schema_version=1\n[profiles.1.pencil]\ncolor='#abcd12'\n[profiles.9.arrow]\nhead_style='circle'\n[notifications.copy]\ntimeout_ms=123",
            ),
        ] {
            fs::write(path, source).unwrap();
            merge(&mut expanded, toml::from_str(source).unwrap());
            let expected = Config::from_toml(&toml::to_string_pretty(&expanded).unwrap()).unwrap();
            assert_eq!(loader.load_runtime().unwrap(), expected);
            assert_eq!(
                loader.load().unwrap().canonical_toml,
                expected.to_toml().unwrap()
            );
        }
        fs::write(&user, "schema_version=1\n[capture]\ndim_amount=2.0").unwrap();
        assert!(loader.load_runtime().is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merges_low_system_high_system_then_user() {
        let root = fixture();
        let low = root.join("low.toml");
        let high = root.join("high.toml");
        let user = root.join("user.toml");
        fs::write(&low, "schema_version = 1\n[capture]\ndim_amount = 0.2\n").unwrap();
        fs::write(
            &high,
            "schema_version = 1\n[capture]\ninclude_cursor = true\n",
        )
        .unwrap();
        fs::write(&user, "schema_version = 1\n[capture]\ndim_amount = 0.6\n").unwrap();

        let loaded = ConfigLoader::from_files(vec![low, high], Some(user))
            .load()
            .unwrap();
        assert!((loaded.config.capture.dim_amount - 0.6).abs() < f64::EPSILON);
        assert!(loaded.config.capture.include_cursor);
        assert_eq!(loaded.layers.len(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn loads_managed_configuration_before_the_writable_overlay() {
        let root = fixture();
        let canonical_dir = root.join(cookie_cutter_ipc::APP_RUNTIME_DIR);
        fs::create_dir_all(&canonical_dir).unwrap();
        fs::write(
            canonical_dir.join("config.nix.toml"),
            "schema_version = 1\n[capture]\ndim_amount = 0.35\ninclude_cursor = true\n",
        )
        .unwrap();
        fs::write(
            canonical_dir.join("config.toml"),
            "schema_version = 1\n[capture]\ndim_amount = 0.65\n",
        )
        .unwrap();

        let loaded = ConfigLoader::from_roots(Vec::new(), Some(root.clone()))
            .load()
            .unwrap();
        assert!((loaded.config.capture.dim_amount - 0.65).abs() < f64::EPSILON);
        assert!(loaded.config.capture.include_cursor);
        assert_eq!(
            loaded.layers,
            vec![
                canonical_dir.join("config.nix.toml"),
                canonical_dir.join("config.toml")
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pantry_writable_overrides_preserve_omitted_managed_values() {
        let root = fixture();
        let directory = root.join(cookie_cutter_ipc::APP_RUNTIME_DIR);
        fs::create_dir(&directory).unwrap();
        fs::write(
            directory.join("config.nix.toml"),
            "schema_version = 1\n[pantry]\nenable = true\nshelf = 'main'\ncommand = '/opt/pantry'",
        )
        .unwrap();
        fs::write(
            directory.join("config.toml"),
            "schema_version = 1\n[pantry]\nenable = false\nshelf = 'work'",
        )
        .unwrap();
        let config = ConfigLoader::from_roots(vec![], Some(root.clone()))
            .load()
            .unwrap()
            .config;
        assert!(!config.pantry.enable);
        assert_eq!(config.pantry.shelf.as_deref(), Some("work"));
        assert_eq!(config.pantry.command, "/opt/pantry");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_reload_does_not_mutate_the_previous_value() {
        let root = fixture();
        let user = root.join("config.toml");
        fs::write(&user, "schema_version = 1\n[capture]\ndim_amount = 0.4\n").unwrap();
        let loader = ConfigLoader::from_files(Vec::new(), Some(user.clone()));
        let active = loader.load().unwrap();

        fs::write(&user, "schema_version = 1\n[capture]\ndim_amunt = 0.9\n").unwrap();
        assert!(loader.load().is_err());
        assert!((active.config.capture.dim_amount - 0.4).abs() < f64::EPSILON);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn every_present_layer_must_declare_the_schema() {
        let root = fixture();
        let user = root.join("config.toml");
        fs::write(&user, "[capture]\ndim_amount = 0.4\n").unwrap();
        let error = ConfigLoader::from_files(Vec::new(), Some(user))
            .load()
            .unwrap_err();
        assert!(matches!(error, ConfigLoadError::MissingSchema { .. }));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rolling_pin_command_is_validated_after_all_layers_merge() {
        let root = fixture();
        let system = root.join("system.toml");
        let user = root.join("user.toml");

        // Validate semantics after the writable user layer overrides the
        // invalid command from the lower-priority system configuration.
        fs::write(
            &system,
            "schema_version = 1\n[rolling_pin]\nenable = false\ncommand = ''\n",
        )
        .unwrap();
        fs::write(
            &user,
            "schema_version = 1\n[rolling_pin]\ncommand = '/opt/my rolling-pin'\n",
        )
        .unwrap();

        let loaded = ConfigLoader::from_files(vec![system], Some(user))
            .load()
            .unwrap();
        assert!(!loaded.config.rolling_pin.enable);
        assert_eq!(loaded.config.rolling_pin.command, "/opt/my rolling-pin");
        fs::remove_dir_all(root).unwrap();
    }
}
