use std::str::from_utf8;

/// Default built-in languages.toml.
pub fn default_lang_config() -> toml::Value {
    toml::from_str(from_utf8(default_lang_config_bytes()).unwrap())
        .expect("Could not parse built-in languages.toml to valid toml")
}

/// Default built-in languages.toml, as shipped.
pub fn default_lang_config_bytes() -> &'static [u8] {
    include_bytes!("../../languages.toml")
}

/// User configured languages.toml file, merged with the default config.
pub fn user_lang_config() -> Result<toml::Value, toml::de::Error> {
    let config = [
        crate::lang_config_file(),
        crate::workspace_lang_config_file(),
    ]
    .iter()
    .filter_map(|file| {
        std::fs::read_to_string(file)
            .map(|config| toml::from_str(&config))
            .ok()
    })
    .collect::<Result<Vec<_>, _>>()?
    .into_iter()
    .fold(default_lang_config(), |a, b| {
        crate::merge_toml_values(a, b, 3)
    });

    Ok(config)
}
