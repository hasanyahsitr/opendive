use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::capture::CaptureFormat;
use crate::coords::MouseSpeed;
use crate::schema::OverlayStyle;

const KEYRING_SERVICE: &str = "io.opendive.desktop.test";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    #[default]
    Gemini,
    OpenAi,
    Anthropic,
    Ollama,
    ChatGpt,
}

impl ProviderKind {
    pub fn key(self) -> &'static str {
        match self {
            ProviderKind::Gemini => "gemini",
            ProviderKind::OpenAi => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Ollama => "ollama",
            ProviderKind::ChatGpt => "chatgpt",
        }
    }

    pub fn keyed() -> [ProviderKind; 4] {
        [
            ProviderKind::Gemini,
            ProviderKind::OpenAi,
            ProviderKind::Anthropic,
            ProviderKind::Ollama,
        ]
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AgentMode {
    #[default]
    Guide,
    Autonomous,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum VoiceEngine {
    #[default]
    Auto,
    WebSpeech,
    Text,
    Whisper,
    Gemini,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModelSpeed {
    Fastest,
    #[default]
    Balanced,
}

pub trait SecretStore: Send + Sync {
    fn get_key(&self, provider: ProviderKind) -> Result<Option<String>, String>;
    fn set_key(&self, provider: ProviderKind, value: &str) -> Result<(), String>;
    fn delete_key(&self, provider: ProviderKind) -> Result<(), String>;
}

/// OS native keychain storage:
/// - Windows: Credential Manager (`windows-native`)
/// - macOS: Keychain (`apple-native`)
/// - Linux: Kernel keyutils (`linux-native`)
pub struct OsKeyringStore;

impl OsKeyringStore {
    fn entry(provider: ProviderKind) -> Result<keyring::Entry, String> {
        keyring::Entry::new(KEYRING_SERVICE, &format!("api_key_{}", provider.key()))
            .map_err(|e| format!("Keychain entry error: {e}"))
    }
}

impl SecretStore for OsKeyringStore {
    fn get_key(&self, provider: ProviderKind) -> Result<Option<String>, String> {
        let entry = Self::entry(provider)?;
        match entry.get_password() {
            Ok(secret) => {
                let trimmed = secret.trim().to_string();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed))
                }
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(format!("Keychain read failed: {err}")),
        }
    }

    fn set_key(&self, provider: ProviderKind, value: &str) -> Result<(), String> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return self.delete_key(provider);
        }
        let entry = Self::entry(provider)?;
        entry
            .set_password(trimmed)
            .map_err(|e| format!("Keychain write failed: {e}"))
    }

    fn delete_key(&self, provider: ProviderKind) -> Result<(), String> {
        let entry = Self::entry(provider)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(format!("Keychain delete failed: {err}")),
        }
    }
}

#[derive(Default)]
pub struct MemorySecretStore {
    inner: std::sync::RwLock<HashMap<String, String>>,
}

impl SecretStore for MemorySecretStore {
    fn get_key(&self, provider: ProviderKind) -> Result<Option<String>, String> {
        Ok(self.inner.read().unwrap().get(provider.key()).cloned())
    }

    fn set_key(&self, provider: ProviderKind, value: &str) -> Result<(), String> {
        let trimmed = value.trim().to_string();
        let mut guard = self.inner.write().unwrap();
        if trimmed.is_empty() {
            guard.remove(provider.key());
        } else {
            guard.insert(provider.key().to_string(), trimmed);
        }
        Ok(())
    }

    fn delete_key(&self, provider: ProviderKind) -> Result<(), String> {
        self.inner.write().unwrap().remove(provider.key());
        Ok(())
    }
}

fn default_true() -> bool {
    true
}

fn default_zero() -> u32 {
    0
}

fn default_auto_voice() -> String {
    "auto".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    #[serde(default = "default_zero")]
    pub schema_version: u32,
    pub active_provider: ProviderKind,
    pub models: HashMap<String, String>,
    pub ollama_base_url: String,
    pub openai_base_url: String,
    pub mode: AgentMode,
    pub mouse_speed: MouseSpeed,
    #[serde(default)]
    pub model_speed: ModelSpeed,
    #[serde(default)]
    pub custom_instructions: String,
    pub voice_engine: VoiceEngine,
    pub capture_format: CaptureFormat,
    pub language: String,
    pub overlay_style: OverlayStyle,
    pub max_steps: usize,
    #[serde(default = "default_true")]
    pub confirm_sensitive_actions: bool,
    #[serde(default = "default_true")]
    pub learning_enabled: bool,
    #[serde(default = "default_true")]
    pub voice_reply_enabled: bool,
    #[serde(default = "default_true")]
    pub hands_free_steering: bool,
    #[serde(default = "default_auto_voice")]
    pub tts_voice: String,
    // Legacy plaintext field accepted ONLY for one-time migration into OS keychain, never serialized.
    #[serde(default, skip_serializing, rename = "api_keys")]
    pub legacy_api_keys: HashMap<String, String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        let mut models = HashMap::new();
        models.insert("gemini".to_string(), "gemini-2.5-flash".to_string());
        models.insert("openai".to_string(), "gpt-4.1-mini".to_string());
        models.insert("anthropic".to_string(), "claude-sonnet-4-5".to_string());
        models.insert("ollama".to_string(), "qwen2.5vl:7b".to_string());

        Self {
            schema_version: 2,
            active_provider: ProviderKind::Gemini,
            models,
            ollama_base_url: "http://127.0.0.1:11434/v1".to_string(),
            openai_base_url: "https://api.openai.com/v1".to_string(),
            mode: AgentMode::Guide,
            mouse_speed: MouseSpeed::Normal,
            model_speed: ModelSpeed::Balanced,
            custom_instructions: String::new(),
            voice_engine: VoiceEngine::Auto,
            tts_voice: default_auto_voice(),
            capture_format: CaptureFormat::Jpeg,
            language: "tr".to_string(),
            overlay_style: OverlayStyle::default_dark(),
            max_steps: 25,
            confirm_sensitive_actions: true,
            learning_enabled: true,
            voice_reply_enabled: true,
            hands_free_steering: true,
            legacy_api_keys: HashMap::new(),
        }
    }
}

impl AppSettings {
    pub fn active_model(&self) -> String {
        self.models
            .get(self.active_provider.key())
            .cloned()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| match self.active_provider {
                ProviderKind::Gemini => "gemini-2.5-flash".to_string(),
                ProviderKind::OpenAi => "gpt-4.1-mini".to_string(),
                ProviderKind::Anthropic => "claude-sonnet-4-5".to_string(),
                ProviderKind::Ollama => "qwen2.5vl:7b".to_string(),
                ProviderKind::ChatGpt => "auto".into(),
            })
    }

    pub fn to_public(&self, secrets: &dyn SecretStore) -> PublicSettings {
        let mut configured_providers = HashMap::new();
        let mut masked_keys = HashMap::new();
        for prov in ProviderKind::keyed() {
            match secrets.get_key(prov) {
                Ok(Some(secret)) if !secret.is_empty() => {
                    configured_providers.insert(prov.key().to_string(), true);
                    masked_keys.insert(prov.key().to_string(), mask_secret(&secret));
                }
                _ => {
                    configured_providers.insert(prov.key().to_string(), false);
                }
            }
        }
        PublicSettings {
            active_provider: self.active_provider,
            models: self.models.clone(),
            configured_providers,
            masked_keys,
            ollama_base_url: self.ollama_base_url.clone(),
            openai_base_url: self.openai_base_url.clone(),
            mode: self.mode,
            mouse_speed: self.mouse_speed,
            model_speed: self.model_speed,
            custom_instructions: self.custom_instructions.clone(),
            voice_engine: self.voice_engine,
            capture_format: self.capture_format,
            language: self.language.clone(),
            overlay_style: self.overlay_style.clone(),
            max_steps: self.max_steps,
            confirm_sensitive_actions: self.confirm_sensitive_actions,
            learning_enabled: self.learning_enabled,
            voice_reply_enabled: self.voice_reply_enabled,
            hands_free_steering: self.hands_free_steering,
            tts_voice: self.tts_voice.clone(),
        }
    }

    pub fn to_overlay_public(&self) -> OverlayPublicSettings {
        OverlayPublicSettings {
            mode: self.mode,
            language: self.language.clone(),
            overlay_style: self.overlay_style.clone(),
        }
    }
}

/// Safe settings DTO exposed ONLY to `command-bar` & `settings` — never contains raw API keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublicSettings {
    pub active_provider: ProviderKind,
    pub models: HashMap<String, String>,
    pub configured_providers: HashMap<String, bool>,
    pub masked_keys: HashMap<String, String>,
    pub ollama_base_url: String,
    pub openai_base_url: String,
    pub mode: AgentMode,
    pub mouse_speed: MouseSpeed,
    pub model_speed: ModelSpeed,
    pub custom_instructions: String,
    pub voice_engine: VoiceEngine,
    pub tts_voice: String,
    pub capture_format: CaptureFormat,
    pub language: String,
    pub overlay_style: OverlayStyle,
    pub max_steps: usize,
    pub confirm_sensitive_actions: bool,
    #[serde(default = "default_true")]
    pub learning_enabled: bool,
    pub voice_reply_enabled: bool,
    pub hands_free_steering: bool,
}

/// Minimal settings DTO emitted to `overlay` window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OverlayPublicSettings {
    pub mode: AgentMode,
    pub language: String,
    pub overlay_style: OverlayStyle,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PublicSettingsPatch {
    pub active_provider: ProviderKind,
    pub models: HashMap<String, String>,
    pub ollama_base_url: String,
    pub openai_base_url: String,
    pub mode: AgentMode,
    pub mouse_speed: MouseSpeed,
    #[serde(default)]
    pub model_speed: ModelSpeed,
    #[serde(default)]
    pub custom_instructions: String,
    pub voice_engine: VoiceEngine,
    #[serde(default = "default_auto_voice")]
    pub tts_voice: String,
    pub capture_format: CaptureFormat,
    pub language: String,
    pub overlay_style: OverlayStyle,
    pub max_steps: usize,
    #[serde(default = "default_true")]
    pub confirm_sensitive_actions: bool,
    #[serde(default = "default_true")]
    pub learning_enabled: bool,
    #[serde(default = "default_true")]
    pub voice_reply_enabled: bool,
    #[serde(default = "default_true")]
    pub hands_free_steering: bool,
}

impl PublicSettingsPatch {
    pub fn apply_into(self, target: &mut AppSettings) {
        target.schema_version = 2;
        target.active_provider = self.active_provider;
        target.models = self.models;
        target.ollama_base_url = self.ollama_base_url;
        target.openai_base_url = self.openai_base_url;
        target.mode = self.mode;
        target.mouse_speed = self.mouse_speed;
        target.model_speed = self.model_speed;
        target.custom_instructions = self.custom_instructions.trim().chars().take(1500).collect();
        target.voice_engine = self.voice_engine;
        target.capture_format = self.capture_format;
        target.language = self.language;
        target.overlay_style = self.overlay_style;
        target.max_steps = self.max_steps.clamp(1, 50);
        target.learning_enabled = self.learning_enabled;
        target.confirm_sensitive_actions = self.confirm_sensitive_actions;
        target.voice_reply_enabled = self.voice_reply_enabled;
        target.hands_free_steering = self.hands_free_steering;
        let voice = self.tts_voice.trim();
        target.tts_voice = if voice.is_empty() {
            default_auto_voice()
        } else {
            voice.chars().take(64).collect()
        };
    }
}

pub fn mask_secret(raw: &str) -> String {
    let chars: Vec<char> = raw.trim().chars().collect();
    if chars.len() <= 8 {
        return "••••••••".to_string();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

pub fn load_settings(path: &Path, secrets: &dyn SecretStore) -> AppSettings {
    let mut settings = match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<AppSettings>(&raw).unwrap_or_default(),
        Err(_) => return AppSettings::default(),
    };

    let mut dirty = false;

    if settings.schema_version < 2 {
        settings.schema_version = 2;
        dirty = true;
    }

    if !settings.legacy_api_keys.is_empty() {
        for (name, value) in &settings.legacy_api_keys {
            if value.trim().is_empty() {
                continue;
            }
            let migrated = ProviderKind::keyed()
                .into_iter()
                .find(|p| p.key() == name)
                .is_some_and(|p| match secrets.get_key(p) {
                    Ok(Some(existing)) => existing == value.trim(),
                    Ok(None) => {
                        secrets.set_key(p, value).is_ok()
                            && secrets.get_key(p).ok().flatten().as_deref() == Some(value.trim())
                    }
                    Err(_) => false,
                });
            if !migrated {
                settings.mode = AgentMode::Guide;
                settings.confirm_sensitive_actions = true;
                tracing::error!("Key migration incomplete. Original settings preserved");
                return settings;
            }
        }
        dirty = true;
        settings.legacy_api_keys.clear();
    }

    if dirty {
        let _ = save_settings(path, &settings);
    }

    settings
}

pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<(), String> {
    if !settings.legacy_api_keys.is_empty() {
        return Err("Key migration incomplete. Check OS keyring before saving".into());
    }
    let bytes = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
    write_private(path, &bytes)
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let temp = path.with_extension(format!("{}.tmp", rand::random::<u64>()));
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options
        .create_new(true)
        .write(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let result = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    result.and_then(|_| fs::rename(&temp, path)).map_err(|e| {
        let _ = fs::remove_file(temp);
        e.to_string()
    })
}

pub fn fallback_settings_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata)
            .join("opendive")
            .join("settings.json");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("opendive")
            .join("settings.json");
    }
    PathBuf::from("opendive-settings.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_conflict_keeps_original_file_and_fails_closed() {
        let store = MemorySecretStore::default();
        store.set_key(ProviderKind::Gemini, "current").unwrap();
        let file = std::env::temp_dir().join(format!("od-conflict-{}.json", std::process::id()));
        let raw = r#"{"mode":"autonomous","api_keys":{"gemini":"old"}}"#;
        fs::write(&file, raw).unwrap();
        let s = load_settings(&file, &store);
        assert_eq!(s.mode, AgentMode::Guide);
        assert!(s.confirm_sensitive_actions);
        assert!(save_settings(&file, &s).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), raw);
        fs::remove_file(file).unwrap();
    }
    #[test]
    fn test_public_settings_never_expose_raw_keys() {
        let store = MemorySecretStore::default();
        store
            .set_key(ProviderKind::Gemini, "AIzaSySecretKey99999999")
            .unwrap();
        let settings = AppSettings::default();
        let pub_dto = settings.to_public(&store);

        let serialized = serde_json::to_string(&pub_dto).unwrap();
        assert!(!serialized.contains("AIzaSySecretKey99999999"));
        assert_eq!(pub_dto.configured_providers.get("gemini"), Some(&true));
        assert_eq!(
            pub_dto.masked_keys.get("gemini").map(String::as_str),
            Some("AIza••••9999")
        );
    }

    #[test]
    fn test_legacy_plaintext_key_migration_strips_keys_from_disk() {
        let dir = std::env::temp_dir().join("opendive_test_settings_mig");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("settings.json");
        fs::write(
            &file,
            r#"{"active_provider":"gemini","api_keys":{"gemini":"AIzaLegacySecret1234"}}"#,
        )
        .unwrap();

        let store = MemorySecretStore::default();
        let loaded = load_settings(&file, &store);
        assert!(loaded.legacy_api_keys.is_empty());
        assert_eq!(
            store.get_key(ProviderKind::Gemini).unwrap().as_deref(),
            Some("AIzaLegacySecret1234")
        );

        let on_disk = fs::read_to_string(&file).unwrap();
        assert!(!on_disk.contains("AIzaLegacySecret1234"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_migration_preserves_user_limits_and_mode() {
        let dir = std::env::temp_dir().join("opendive_test_settings_v2_mig");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("settings.json");
        fs::write(
            &file,
            r#"{"mode":"guide","voice_engine":"webspeech","max_steps":20}"#,
        )
        .unwrap();

        let store = MemorySecretStore::default();
        let loaded = load_settings(&file, &store);
        assert_eq!(loaded.schema_version, 2);
        assert_eq!(loaded.mode, AgentMode::Guide);
        assert_eq!(loaded.voice_engine, VoiceEngine::WebSpeech);
        assert_eq!(loaded.max_steps, 20);
        assert!(loaded.hands_free_steering);

        let reloaded = load_settings(&file, &store);
        assert_eq!(reloaded.schema_version, 2);
        assert_eq!(reloaded.mode, AgentMode::Guide);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_model_speed_and_custom_instructions_roundtrip() {
        let store = MemorySecretStore::default();
        let dir = std::env::temp_dir().join("opendive_test_skydive_settings");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("settings.json");
        fs::write(&file, r#"{"active_provider":"gemini"}"#).unwrap();

        let mut loaded = load_settings(&file, &store);
        assert_eq!(loaded.model_speed, ModelSpeed::Balanced);
        assert!(loaded.custom_instructions.is_empty());
        assert_eq!(loaded.tts_voice, "auto");

        let long_instructions = "  ".to_string() + &"a".repeat(1700) + "  ";
        let patch = PublicSettingsPatch {
            active_provider: ProviderKind::Gemini,
            models: loaded.models.clone(),
            ollama_base_url: loaded.ollama_base_url.clone(),
            openai_base_url: loaded.openai_base_url.clone(),
            mode: loaded.mode,
            mouse_speed: MouseSpeed::Fast,
            model_speed: ModelSpeed::Fastest,
            custom_instructions: long_instructions,
            voice_engine: loaded.voice_engine,
            capture_format: loaded.capture_format,
            language: loaded.language.clone(),
            overlay_style: loaded.overlay_style.clone(),
            max_steps: loaded.max_steps,
            confirm_sensitive_actions: loaded.confirm_sensitive_actions,
            learning_enabled: loaded.learning_enabled,
            voice_reply_enabled: loaded.voice_reply_enabled,
            hands_free_steering: loaded.hands_free_steering,
            tts_voice: "  Aoede  ".to_string(),
        };
        patch.apply_into(&mut loaded);
        assert_eq!(loaded.model_speed, ModelSpeed::Fastest);
        assert_eq!(loaded.mouse_speed, MouseSpeed::Fast);
        assert_eq!(loaded.custom_instructions.chars().count(), 1500);
        assert_eq!(loaded.tts_voice, "Aoede");
        let _ = fs::remove_dir_all(&dir);
    }
}
