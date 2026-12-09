//! Configuration loading.
//!
//! Precedence (lowest to highest):
//! 1. Built-in conservative defaults.
//! 2. A JSON file in the user config directory.
//! 3. Environment variables.
//! 4. Command-line overrides (applied by the caller).
//!
//! API keys are never read from the config file: they come from the
//! environment only and are redacted from `Debug` output and logs.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::permissions::policy::Decision;

/// Default provider name.
pub const DEFAULT_PROVIDER: &str = "openai";
/// Default model for the default provider.
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";
/// Default OpenAI-compatible API endpoint.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// Default time allowed for a single request, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// Default cap on agent loop iterations (enforced from Phase 2 onward).
pub const DEFAULT_MAX_ITERATIONS: u32 = 25;
/// Default context budget, estimated as characters / 4.
pub const DEFAULT_MAX_CONTEXT_TOKENS: usize = 32_000;

/// Environment variable overriding the configured provider.
pub const ENV_PROVIDER: &str = "VOYAGER_PROVIDER";
/// Environment variable overriding the configured model.
pub const ENV_MODEL: &str = "VOYAGER_MODEL";
/// Environment variable overriding the configured base URL.
pub const ENV_BASE_URL: &str = "VOYAGER_BASE_URL";
/// Environment variable overriding the request timeout, in seconds.
pub const ENV_TIMEOUT: &str = "VOYAGER_TIMEOUT";
/// Environment variable overriding the agent iteration limit.
pub const ENV_MAX_ITERATIONS: &str = "VOYAGER_MAX_ITERATIONS";
/// Environment variable overriding the estimated context budget.
pub const ENV_MAX_CONTEXT_TOKENS: &str = "VOYAGER_MAX_CONTEXT_TOKENS";
/// Environment variable enabling automatic approval of `ask` tools.
pub const ENV_AUTO_APPROVE: &str = "VOYAGER_AUTO_APPROVE";
/// Environment variable holding the API key.
pub const ENV_API_KEY: &str = "VOYAGER_API_KEY";
/// Conventional fallback variable for the API key.
pub const ENV_API_KEY_FALLBACK: &str = "OPENAI_API_KEY";
/// Conventional fallback for OpenRouter.
pub const ENV_OPENROUTER_API_KEY: &str = "OPENROUTER_API_KEY";
/// Conventional fallback for Anthropic.
pub const ENV_ANTHROPIC_API_KEY: &str = "ANTHROPIC_API_KEY";

/// Resolved application settings.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Provider identifier, e.g. `openai`.
    pub provider: String,
    /// Model identifier sent to the provider.
    pub model: String,
    /// Base URL of the provider API (without a trailing slash).
    pub base_url: String,
    /// Per-request timeout, in seconds.
    pub timeout: u64,
    /// Maximum agent loop iterations.
    pub max_iterations: u32,
    /// Estimated context budget, in tokens (characters / 4).
    pub max_context_tokens: usize,
    /// Automatically approve tools whose policy is `ask`. Off by default.
    pub auto_approve: bool,
    /// Per-tool permission overrides (`allow`, `ask` or `deny`).
    #[serde(default)]
    pub permissions: BTreeMap<String, Decision>,
    /// Fallback decision for tools without an explicit entry.
    #[serde(default)]
    pub default_permission: Option<Decision>,
    /// API key, sourced from the environment and never persisted or printed.
    #[serde(skip)]
    pub api_key: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: DEFAULT_PROVIDER.to_string(),
            model: DEFAULT_MODEL.to_string(),
            base_url: DEFAULT_BASE_URL.to_string(),
            timeout: DEFAULT_TIMEOUT_SECS,
            max_iterations: DEFAULT_MAX_ITERATIONS,
            max_context_tokens: DEFAULT_MAX_CONTEXT_TOKENS,
            auto_approve: false,
            permissions: BTreeMap::new(),
            default_permission: None,
            api_key: None,
        }
    }
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("max_iterations", &self.max_iterations)
            .field("max_context_tokens", &self.max_context_tokens)
            .field("auto_approve", &self.auto_approve)
            .field("permissions", &self.permissions)
            .field("default_permission", &self.default_permission)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl Settings {
    /// Load settings from the config file (if present) and the environment.
    ///
    /// A missing config file is not an error; defaults are used instead.
    pub fn load() -> Result<Self> {
        let mut settings = match Self::config_path() {
            Some(path) if path.is_file() => {
                let raw = fs::read_to_string(&path)
                    .with_context(|| format!("failed to read config file {}", path.display()))?;
                Self::from_json_str(&raw)
                    .with_context(|| format!("invalid config file {}", path.display()))?
            }
            _ => Self::default(),
        };
        settings.apply_env(|key| std::env::var(key).ok())?;
        Ok(settings)
    }

    /// Parse settings from JSON, ignoring any `api_key` field.
    pub fn from_json_str(raw: &str) -> Result<Self> {
        let settings: Self = serde_json::from_str(raw)?;
        Ok(settings)
    }

    /// Apply environment overrides using `get` as the variable lookup.
    ///
    /// Empty values are ignored. Malformed numeric values are reported rather
    /// than silently falling back to defaults.
    pub fn apply_env<F>(&mut self, get: F) -> Result<()>
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(value) = non_empty(get(ENV_PROVIDER)) {
            self.provider = value;
        }
        if let Some(value) = non_empty(get(ENV_MODEL)) {
            self.model = value;
        }
        if let Some(value) = non_empty(get(ENV_BASE_URL)) {
            self.base_url = value;
        }
        if let Some(value) = non_empty(get(ENV_TIMEOUT)) {
            self.timeout = value.parse().with_context(|| {
                format!("{ENV_TIMEOUT} must be a whole number of seconds, got {value:?}")
            })?;
        }
        if let Some(value) = non_empty(get(ENV_MAX_ITERATIONS)) {
            self.max_iterations = value.parse().with_context(|| {
                format!("{ENV_MAX_ITERATIONS} must be a whole number, got {value:?}")
            })?;
        }
        if let Some(value) = non_empty(get(ENV_MAX_CONTEXT_TOKENS)) {
            self.max_context_tokens = value.parse().with_context(|| {
                format!("{ENV_MAX_CONTEXT_TOKENS} must be a whole number, got {value:?}")
            })?;
        }
        if let Some(value) = non_empty(get(ENV_AUTO_APPROVE)) {
            self.auto_approve = parse_bool(&value).with_context(|| {
                format!("{ENV_AUTO_APPROVE} must be true or false, got {value:?}")
            })?;
        }
        if let Some(key) = non_empty(get(ENV_API_KEY)).or_else(|| {
            let fallback = match self.provider.as_str() {
                "openrouter" => ENV_OPENROUTER_API_KEY,
                "anthropic" => ENV_ANTHROPIC_API_KEY,
                _ => ENV_API_KEY_FALLBACK,
            };
            non_empty(get(fallback))
        }) {
            self.api_key = Some(key);
        }
        Ok(())
    }

    /// Apply command-line overrides for provider and model.
    pub fn apply_overrides(&mut self, provider: Option<&str>, model: Option<&str>) {
        if let Some(provider) = provider.filter(|value| !value.is_empty()) {
            self.provider = provider.to_string();
        }
        if let Some(model) = model.filter(|value| !value.is_empty()) {
            self.model = model.to_string();
        }
    }

    /// Per-request timeout as a [`Duration`].
    pub fn timeout_duration(&self) -> Duration {
        Duration::from_secs(self.timeout)
    }

    /// Path of the user config file.
    ///
    /// Uses `%APPDATA%\voyager\config.json` on Windows, otherwise
    /// `$XDG_CONFIG_HOME/voyager/config.json` (falling back to
    /// `~/.config/voyager/config.json`).
    pub fn config_path() -> Option<PathBuf> {
        let dir = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            Some(PathBuf::from(xdg))
        } else {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
        };
        dir.map(|dir| dir.join("voyager").join("config.json"))
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

fn parse_bool(value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => anyhow::bail!("unrecognised boolean {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    fn no_env() -> impl Fn(&str) -> Option<String> {
        |_| None
    }

    #[test]
    fn defaults_are_conservative() {
        let settings = Settings::default();
        assert_eq!(settings.provider, "openai");
        assert_eq!(settings.model, DEFAULT_MODEL);
        assert_eq!(settings.base_url, "https://api.openai.com/v1");
        assert_eq!(settings.timeout, 120);
        assert_eq!(settings.max_iterations, 25);
        assert_eq!(settings.max_context_tokens, DEFAULT_MAX_CONTEXT_TOKENS);
        assert!(!settings.auto_approve);
        assert!(settings.permissions.is_empty());
        assert!(settings.default_permission.is_none());
        assert!(settings.api_key.is_none());
    }

    #[test]
    fn partial_json_keeps_defaults() {
        let settings =
            Settings::from_json_str(r#"{"model": "local-model"}"#).expect("valid config");
        assert_eq!(settings.model, "local-model");
        assert_eq!(settings.provider, DEFAULT_PROVIDER);
        assert_eq!(settings.max_iterations, DEFAULT_MAX_ITERATIONS);
    }

    #[test]
    fn json_cannot_store_api_key() {
        let settings =
            Settings::from_json_str(r#"{"api_key": "sk-should-not-load"}"#).expect("valid config");
        assert!(settings.api_key.is_none());
    }

    #[test]
    fn rejects_invalid_json() {
        assert!(Settings::from_json_str("{ not json").is_err());
    }

    #[test]
    fn env_overrides_file_values() {
        let mut settings = Settings::from_json_str(
            r#"{"provider":"openai","model":"from-file","timeout":30,"max_iterations":5}"#,
        )
        .expect("valid config");

        settings
            .apply_env(env(&[
                (ENV_MODEL, "from-env"),
                (ENV_TIMEOUT, "90"),
                (ENV_MAX_ITERATIONS, "7"),
            ]))
            .expect("env applies");

        assert_eq!(settings.model, "from-env");
        assert_eq!(settings.provider, "openai");
        assert_eq!(settings.timeout, 90);
        assert_eq!(settings.max_iterations, 7);
    }

    #[test]
    fn empty_env_values_are_ignored() {
        let mut settings = Settings::default();
        settings
            .apply_env(env(&[(ENV_MODEL, "   "), (ENV_TIMEOUT, "")]))
            .expect("env applies");
        assert_eq!(settings.model, DEFAULT_MODEL);
        assert_eq!(settings.timeout, DEFAULT_TIMEOUT_SECS);
    }

    #[test]
    fn invalid_numeric_env_is_an_error() {
        let mut settings = Settings::default();
        assert!(settings.apply_env(env(&[(ENV_TIMEOUT, "soon")])).is_err());

        let mut settings = Settings::default();
        assert!(
            settings
                .apply_env(env(&[(ENV_MAX_ITERATIONS, "-1")]))
                .is_err()
        );

        let mut settings = Settings::default();
        assert!(
            settings
                .apply_env(env(&[(ENV_MAX_CONTEXT_TOKENS, "lots")]))
                .is_err()
        );
    }

    #[test]
    fn max_context_tokens_come_from_json_and_environment() {
        let settings =
            Settings::from_json_str(r#"{"max_context_tokens": 4096}"#).expect("valid config");
        assert_eq!(settings.max_context_tokens, 4096);

        let mut settings = Settings::default();
        settings
            .apply_env(env(&[(ENV_MAX_CONTEXT_TOKENS, "8192")]))
            .expect("env applies");
        assert_eq!(settings.max_context_tokens, 8192);
    }

    #[test]
    fn api_key_comes_from_environment() {
        let mut settings = Settings::default();
        settings
            .apply_env(env(&[(ENV_API_KEY, "sk-primary")]))
            .expect("env applies");
        assert_eq!(settings.api_key.as_deref(), Some("sk-primary"));

        let mut settings = Settings::default();
        settings
            .apply_env(env(&[(ENV_API_KEY_FALLBACK, "sk-fallback")]))
            .expect("env applies");
        assert_eq!(settings.api_key.as_deref(), Some("sk-fallback"));

        let mut settings = Settings::default();
        settings
            .apply_env(env(&[
                (ENV_API_KEY, "sk-primary"),
                (ENV_API_KEY_FALLBACK, "sk-fallback"),
            ]))
            .expect("env applies");
        assert_eq!(settings.api_key.as_deref(), Some("sk-primary"));
    }

    #[test]
    fn provider_specific_api_key_fallbacks_apply() {
        let mut settings = Settings::default();
        settings
            .apply_env(env(&[
                (ENV_PROVIDER, "openrouter"),
                (ENV_OPENROUTER_API_KEY, "sk-or"),
            ]))
            .expect("env applies");
        assert_eq!(settings.api_key.as_deref(), Some("sk-or"));

        let mut settings = Settings::default();
        settings
            .apply_env(env(&[
                (ENV_PROVIDER, "anthropic"),
                (ENV_ANTHROPIC_API_KEY, "sk-ant"),
            ]))
            .expect("env applies");
        assert_eq!(settings.api_key.as_deref(), Some("sk-ant"));
    }

    #[test]
    fn auto_approve_from_json_and_environment() {
        let settings = Settings::from_json_str(r#"{"auto_approve": true}"#).expect("valid config");
        assert!(settings.auto_approve);

        let mut settings = Settings::default();
        settings
            .apply_env(env(&[(ENV_AUTO_APPROVE, "yes")]))
            .expect("env applies");
        assert!(settings.auto_approve);

        let mut settings = Settings::default();
        assert!(
            settings
                .apply_env(env(&[(ENV_AUTO_APPROVE, "maybe")]))
                .is_err()
        );
    }

    #[test]
    fn permission_overrides_parse_from_json() {
        let settings = Settings::from_json_str(
            r#"{
                "permissions": { "run_command": "deny", "write_file": "allow" },
                "default_permission": "ask"
            }"#,
        )
        .expect("valid config");

        assert_eq!(
            settings.permissions.get("run_command"),
            Some(&Decision::Deny)
        );
        assert_eq!(
            settings.permissions.get("write_file"),
            Some(&Decision::Allow)
        );
        assert_eq!(settings.default_permission, Some(Decision::Ask));
    }

    #[test]
    fn invalid_permission_decision_is_rejected() {
        assert!(Settings::from_json_str(r#"{"permissions":{"run_command":"sometimes"}}"#).is_err());
    }

    #[test]
    fn no_env_leaves_settings_untouched() {
        let mut settings = Settings::default();
        settings.apply_env(no_env()).expect("env applies");
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn cli_overrides_win() {
        let mut settings = Settings::default();
        settings.apply_env(env(&[(ENV_MODEL, "from-env")])).unwrap();
        settings.apply_overrides(Some("openrouter"), Some("cli-model"));
        assert_eq!(settings.provider, "openrouter");
        assert_eq!(settings.model, "cli-model");

        settings.apply_overrides(None, Some(""));
        assert_eq!(settings.model, "cli-model");
    }

    #[test]
    fn debug_redacts_api_key() {
        let settings = Settings {
            api_key: Some("sk-super-secret".to_string()),
            ..Settings::default()
        };
        let rendered = format!("{settings:?}");
        assert!(!rendered.contains("sk-super-secret"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn timeout_is_exposed_as_duration() {
        let settings = Settings {
            timeout: 5,
            ..Settings::default()
        };
        assert_eq!(settings.timeout_duration(), Duration::from_secs(5));
    }
}
