use crate::syntax::{
    config::{Configuration, LanguageConfiguration},
    Loader, LoaderError,
};

/// Language configuration based on built-in languages.toml.
pub fn default_lang_config() -> Configuration {
    helix_loader::config::default_lang_config()
        .try_into()
        .expect("Could not deserialize built-in languages.toml")
}

/// Language configuration loader based on built-in languages.toml.
pub fn default_lang_loader() -> Loader {
    Loader::new(default_lang_config()).expect("Could not compile loader for default config")
}

#[derive(Debug)]
pub enum LanguageLoaderError {
    DeserializeError(toml::de::Error),
    ConfigError(toml::de::Error, String),
    LoaderError(LoaderError),
}

impl std::fmt::Display for LanguageLoaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DeserializeError(err) => write!(f, "Failed to parse language config: {err}"),
            Self::ConfigError(err, context) => {
                write!(f, "Failed to parse language config {context}: {err}")
            }
            Self::LoaderError(err) => write!(f, "Failed to compile language config: {err}"),
        }
    }
}

impl std::error::Error for LanguageLoaderError {}

/// Language configuration based on user configured languages.toml.
pub fn user_lang_config() -> Result<Configuration, toml::de::Error> {
    helix_loader::config::user_lang_config()?.try_into()
}

/// Bump when the shape of [`Configuration`] changes: cached configurations are stored as JSON,
/// so an outdated one is normally rejected by a deserialization error, but a reordered or
/// retyped field could decode into the wrong thing.
const LANG_CONFIG_CACHE_VERSION: u32 = 2;

/// Language configuration loader based on user configured languages.toml.
pub fn user_lang_loader() -> Result<Loader, LanguageLoaderError> {
    let config = load_lang_configuration()?;
    Loader::new(config).map_err(LanguageLoaderError::LoaderError)
}

/// The merged language configuration, from a cache keyed by everything that goes into it.
///
/// Turning `languages.toml` into typed configurations takes about ten milliseconds: parsing the
/// eight-hundred-language default into a TOML tree, merging the user's file into it, and
/// converting the result. The merged tree is cached as JSON and read back instead of being
/// parsed from TOML again; the conversion to typed configurations runs every time, since it is
/// what compiles the injection regexes, expands auto-pairs and parses LSP settings, and several
/// of its fields (a compiled regex, for one) cannot be serialized at all.
fn load_lang_configuration() -> Result<Configuration, LanguageLoaderError> {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    LANG_CONFIG_CACHE_VERSION.hash(&mut hasher);
    helix_loader::config::default_lang_config_bytes().hash(&mut hasher);
    for file in [
        helix_loader::lang_config_file(),
        helix_loader::workspace_lang_config_file(),
    ] {
        std::fs::read(file).ok().hash(&mut hasher);
    }
    let path = helix_loader::cache_dir()
        .join("lang-config")
        .join(format!("{:016x}.json", hasher.finish()));

    if let Ok(bytes) = std::fs::read(&path) {
        if let Ok(value) = serde_json::from_slice::<toml::Value>(&bytes) {
            return configuration_from_value(value);
        }
    }

    let config_val =
        helix_loader::config::user_lang_config().map_err(LanguageLoaderError::DeserializeError)?;
    if let Ok(bytes) = serde_json::to_vec(&config_val) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
            let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
            if std::fs::write(&temporary, bytes).is_ok() {
                let _ = std::fs::rename(temporary, &path);
            }
        }
    }
    configuration_from_value(config_val)
}

/// Converts the merged TOML tree into typed configurations, naming the language at fault if one
/// of them cannot be converted.
fn configuration_from_value(config_val: toml::Value) -> Result<Configuration, LanguageLoaderError> {
    // Deserializing consumes the config: the error path reloads it to say which language is at
    // fault, rather than cloning the whole TOML tree up front on every launch.
    let config = match config_val.try_into() {
        Ok(config) => config,
        Err(e) => {
            let config_val = helix_loader::config::user_lang_config()
                .map_err(LanguageLoaderError::DeserializeError)?;
            if let Some(languages) = config_val.get("language").and_then(|v| v.as_array()) {
                for lang in languages.iter() {
                    let res: Result<LanguageConfiguration, _> = lang.clone().try_into();
                    if let Err(inner_err) = res {
                        let context = match lang.get("name") {
                            Some(name) => format!("for language {}", name),
                            None => "for unknown language".to_owned(),
                        };
                        return Err(LanguageLoaderError::ConfigError(inner_err, context));
                    }
                }
            }
            return Err(LanguageLoaderError::ConfigError(e, String::new()));
        }
    };
    Ok(config)
}
