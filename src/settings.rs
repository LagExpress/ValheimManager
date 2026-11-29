use std::path::PathBuf;

pub const APP_NAME: &str = "Valheim Manager";
pub const APP_ID: &str = "valheim-manager";
/// Previous application ID. Only used to remove the launcher this application
/// generated before the rename; the old settings folder is never read or deleted.
pub const LEGACY_APP_ID: &str = "valheim-modpack-studio";

/// Directory for `appearance.json`, `modpacks.json`, and `sync.json`.
///
/// This intentionally does not look at the previous `valheim-modpack-studio`
/// folder, which is left in place untouched.
pub fn settings_dir() -> PathBuf {
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_dir_ends_with_the_application_id() {
        assert_eq!(
            settings_dir().file_name().and_then(|name| name.to_str()),
            Some(APP_ID)
        );
    }
}
