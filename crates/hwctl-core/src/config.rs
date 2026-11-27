//! User alias and default configuration stored in `~/.hwctl/config.toml`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::envelope::{HwError, HwResult};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Optional default CLI preferences persisted in `~/.hwctl/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DefaultSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baud: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json: Option<bool>,
}

/// Top-level `hwctl` configuration persisted as TOML.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct HwConfig {
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub defaults: DefaultSettings,
}

/// Resolve the default configuration path (`$HWCTL_CONFIG` or `~/.hwctl/config.toml`).
pub fn default_config_path() -> HwResult<PathBuf> {
    if let Ok(explicit) = std::env::var("HWCTL_CONFIG") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }

    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            HwError::io("could not determine home directory (USERPROFILE / HOME not set)")
        })?;

    Ok(home.join(".hwctl").join("config.toml"))
}

impl HwConfig {
    /// Load configuration from a specific path. Returns `HwConfig::default()` if
    /// the file does not exist yet.
    pub fn load_from(path: &Path) -> HwResult<Self> {
        match fs::read_to_string(path) {
            Ok(content) => toml::from_str(&content).map_err(|e| {
                HwError::invalid_input_with_hint(
                    format!("failed to parse config '{}': {e}", path.display()),
                    "Fix the TOML syntax in ~/.hwctl/config.toml.",
                )
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(HwError::from(err)),
        }
    }

    /// Atomically save configuration to a specific path, creating parent directories.
    pub fn save_to(&self, path: &Path) -> HwResult<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let serialized = toml::to_string_pretty(self).map_err(|e| {
            HwError::invalid_input(format!("failed to serialize config to TOML: {e}"))
        })?;

        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".hwctl-config-{}-{seq}.tmp", std::process::id());
        let tmp_path = parent.join(tmp_name);

        fs::write(&tmp_path, serialized)?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(HwError::from(err));
        }

        Ok(())
    }

    /// Load from the default configuration path.
    pub fn load_default() -> HwResult<Self> {
        let path = default_config_path()?;
        Self::load_from(&path)
    }

    /// Save to the default configuration path.
    pub fn save_default(&self) -> HwResult<()> {
        let path = default_config_path()?;
        self.save_to(&path)
    }

    /// Insert or update a device alias.
    pub fn set_alias(&mut self, name: &str, target: &str) -> HwResult<()> {
        let name = name.trim();
        let target = target.trim();

        validate_alias_name(name)?;
        if target.is_empty() {
            return Err(HwError::invalid_input("alias target cannot be empty"));
        }

        self.aliases.insert(name.to_string(), target.to_string());
        Ok(())
    }

    /// Remove an alias by name. Returns `true` if the alias existed.
    pub fn remove_alias(&mut self, name: &str) -> bool {
        self.aliases.remove(name.trim()).is_some()
    }

    /// Look up an alias target by exact name.
    pub fn get_alias(&self, name: &str) -> Option<&str> {
        self.aliases.get(name.trim()).map(String::as_str)
    }
}

fn validate_alias_name(name: &str) -> HwResult<()> {
    if name.is_empty() {
        return Err(HwError::invalid_input("alias name cannot be empty"));
    }
    if name.contains(':') || name.chars().any(char::is_whitespace) {
        return Err(HwError::invalid_input_with_hint(
            format!("invalid alias name '{name}'"),
            "Alias names may contain letters, digits, '-', '_', and '.' (no ':' or spaces).",
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(HwError::invalid_input_with_hint(
            format!("invalid alias name '{name}'"),
            "Alias names may only use ASCII letters, digits, '-', '_', and '.'.",
        ));
    }
    Ok(())
}
