//! Persistent Space registry (`spaces.json`) and Windows Portable Mode resolution.
//!
//! Stores settings in `%APPDATA%\CoGravity\spaces.json` when installed, or beside
//! `CoGravity.exe` whenever `portable.flag` or an adjacent `spaces.json` is present.
//! In Portable Mode, `resolve_portable_spaces_root` automatically re-anchors `Spaces\`
//! whenever the portable folder is moved, renamed, or copied across drives.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use directories::{BaseDirs, UserDirs};
use serde::{Deserialize, Serialize};

use crate::shortcut::shortcut_file_name;
use crate::theme::resolve_theme;
use crate::CoGravityError;

const PORTABLE_FLAG_FILE: &str = "portable.flag";
const SETTINGS_FILE: &str = "spaces.json";
const HEADLESS_ERROR_FILE: &str = "last-launch-error.txt";

/// Current version of CoGravity's built-in Terms of Use, Fair Use Policy & Legal Disclaimer.
/// Users whose `spaces.json` lacks this version (or holds a lower version) must explicitly
/// review and accept before creating or launching any Antigravity 2.0 Space.
pub const CURRENT_TERMS_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "default_theme_id")]
    pub theme_id: String,
    #[serde(default = "default_true")]
    pub share_skills_and_plugins: bool,
    #[serde(default = "default_true")]
    pub has_desktop_shortcut: bool,
    #[serde(default)]
    pub last_healed_fingerprint: Option<String>,
    #[serde(default)]
    pub created_at_epoch_s: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_spaces_root")]
    pub spaces_root: PathBuf,
    #[serde(default)]
    pub antigravity_exe: Option<PathBuf>,
    #[serde(default = "default_ui_language")]
    pub ui_language: String,
    #[serde(default)]
    pub accepted_terms_version: u32,
    #[serde(default)]
    pub accepted_terms_at_epoch_s: Option<u64>,
    #[serde(default)]
    pub spaces: Vec<SpaceConfig>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            spaces_root: default_spaces_root(),
            antigravity_exe: None,
            ui_language: default_ui_language(),
            accepted_terms_version: 0,
            accepted_terms_at_epoch_s: None,
            spaces: Vec::new(),
        }
    }
}

/// Returns `true` when the user has explicitly accepted the current built-in Terms & Disclaimer.
pub fn has_accepted_current_terms(settings: &AppSettings) -> bool {
    settings.accepted_terms_version >= CURRENT_TERMS_VERSION
}

fn mark_current_terms_accepted(settings: &mut AppSettings) {
    settings.accepted_terms_version = CURRENT_TERMS_VERSION;
    settings.accepted_terms_at_epoch_s = Some(now_epoch_secs());
}

/// Records affirmative acceptance of `CURRENT_TERMS_VERSION` with a Unix timestamp and persists `spaces.json`.
pub fn accept_current_terms(settings: &mut AppSettings) -> Result<PathBuf, CoGravityError> {
    mark_current_terms_accepted(settings);
    save_settings(settings)
}

fn default_ui_language() -> String {
    "en".to_string()
}

/// Normalizes a persisted UI language code to one of CoGravity's canonical locales
/// (`"en"`, `"zh-TW"`, or `"zh-CN"`), defaulting strictly to English (`"en"`).
pub fn normalize_ui_language(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "zh-tw" | "zh-hant" | "zh-hk" | "zh-mo" => "zh-TW",
        "zh-cn" | "zh-hans" | "zh-sg" => "zh-CN",
        _ => "en",
    }
}

fn default_theme_id() -> String {
    "indigo".to_string()
}

fn default_true() -> bool {
    true
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_portable_dir(dir: &Path) -> bool {
    dir.join(PORTABLE_FLAG_FILE).exists() || dir.join(SETTINGS_FILE).exists()
}

pub fn portable_dir() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let dir = exe.parent()?;
    is_portable_dir(dir).then(|| dir.to_path_buf())
}

fn default_spaces_root() -> PathBuf {
    if let Some(dir) = portable_dir() {
        return dir.join("Spaces");
    }
    if let Some(user) = UserDirs::new() {
        return user.home_dir().join(".cogravity").join("spaces");
    }
    if let Ok(profile) = env::var("USERPROFILE") {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join(".cogravity").join("spaces");
        }
    }
    PathBuf::from(r"C:\CoGravitySpaces")
}

pub fn app_data_dir() -> Result<PathBuf, CoGravityError> {
    if let Some(dir) = portable_dir() {
        return Ok(dir);
    }
    let dirs = BaseDirs::new().ok_or_else(|| {
        CoGravityError::InvalidSpace("Could not determine Windows AppData directory".to_string())
    })?;
    Ok(dirs.config_dir().join("CoGravity"))
}

pub fn settings_path() -> Result<PathBuf, CoGravityError> {
    Ok(app_data_dir()?.join(SETTINGS_FILE))
}

/// Resolves the effective `spaces_root` when running in portable mode (`portable.flag` or
/// adjacent `spaces.json`). Automatically re-anchors to `<portable_dir>/Spaces` whenever the
/// portable folder is moved or renamed across directories/drives, while preserving an existing
/// manually configured custom directory outside the standard `Spaces` folder name.
pub(crate) fn resolve_portable_spaces_root(
    portable_dir: &Path,
    saved_spaces_root: &Path,
) -> PathBuf {
    let expected = portable_dir.join("Spaces");
    if crate::normalize_path_key(saved_spaces_root) == crate::normalize_path_key(&expected) {
        return expected;
    }
    let is_moved_default_spaces = saved_spaces_root
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("Spaces"));
    if !saved_spaces_root.is_dir() || is_moved_default_spaces {
        return expected;
    }
    saved_spaces_root.to_path_buf()
}

pub fn load_settings() -> Result<AppSettings, CoGravityError> {
    let path = settings_path()?;
    if !path.exists() {
        return Ok(AppSettings::default());
    }
    let raw = fs::read_to_string(&path)?;
    let mut settings: AppSettings = serde_json::from_str(&raw)?;
    settings.ui_language = normalize_ui_language(&settings.ui_language).to_string();
    if let Some(p_dir) = portable_dir() {
        settings.spaces_root = resolve_portable_spaces_root(&p_dir, &settings.spaces_root);
    }
    Ok(settings)
}

pub fn save_settings(settings: &AppSettings) -> Result<PathBuf, CoGravityError> {
    let path = settings_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let serialized = serde_json::to_string_pretty(settings)?;
    crate::atomic_write_str(&path, &serialized)?;
    Ok(path)
}

pub fn record_headless_launch_error(message: &str) {
    if let Ok(dir) = app_data_dir() {
        let _ = crate::atomic_write_str(&dir.join(HEADLESS_ERROR_FILE), message.trim());
    }
}

pub fn take_headless_launch_error() -> Option<String> {
    let path = app_data_dir().ok()?.join(HEADLESS_ERROR_FILE);
    let text = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    let trimmed = text.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub fn validate_space_id(id: &str) -> Result<(), CoGravityError> {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 {
        return Err(CoGravityError::InvalidSpace(format!(
            "Space ID '{id}' must be between 1 and 48 characters"
        )));
    }
    let first = bytes[0];
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(CoGravityError::InvalidSpace(format!(
            "Space ID '{id}' must start with a lowercase letter or digit"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(CoGravityError::InvalidSpace(format!(
            "Space ID '{id}' contains unsupported characters"
        )));
    }
    Ok(())
}

/// Converts any human-friendly display name (including spaces or Unicode) into a clean,
/// unique ASCII filesystem-safe Space ID (`[a-z0-9][a-z0-9_-]{0,47}`).
pub fn generate_unique_space_id(display_name: &str, existing: &[SpaceConfig]) -> String {
    let mut base = String::new();
    let mut last_dash = false;
    for ch in display_name.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            base.push(lower);
            last_dash = false;
        } else if !base.is_empty() && !last_dash {
            base.push('-');
            last_dash = true;
        }
    }
    while base.ends_with('-') {
        base.pop();
    }
    if base.is_empty() {
        base = "space".to_string();
    }
    if base.len() > 40 {
        base.truncate(40);
        while base.ends_with('-') {
            base.pop();
        }
    }
    if base.is_empty() {
        base = "space".to_string();
    }

    let is_taken = |candidate: &str| existing.iter().any(|s| s.id == candidate);
    if !is_taken(&base) {
        return base;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{base}-{n}");
        if !is_taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

pub fn create_space(
    settings: &mut AppSettings,
    name: String,
    theme_id: String,
    share_skills_and_plugins: bool,
    has_desktop_shortcut: bool,
) -> Result<SpaceConfig, CoGravityError> {
    let trimmed_name = name.trim().to_string();
    if trimmed_name.is_empty() {
        return Err(CoGravityError::InvalidSpace(
            "Give your Space a name (for example, 'Account 2' or 'Mobile App').".to_string(),
        ));
    }
    let target_shortcut = shortcut_file_name(&trimmed_name);
    if settings.spaces.iter().any(|s| {
        s.name.eq_ignore_ascii_case(&trimmed_name)
            || shortcut_file_name(&s.name).eq_ignore_ascii_case(&target_shortcut)
    }) {
        return Err(CoGravityError::InvalidSpace(format!(
            "A Space with that name (or shortcut '{target_shortcut}') already exists."
        )));
    }

    let id = generate_unique_space_id(&trimmed_name, &settings.spaces);
    validate_space_id(&id)?;

    let resolved_theme = resolve_theme(&theme_id);
    let space = SpaceConfig {
        id,
        name: trimmed_name,
        theme_id: resolved_theme.id,
        share_skills_and_plugins,
        has_desktop_shortcut,
        last_healed_fingerprint: None,
        created_at_epoch_s: now_epoch_secs(),
    };

    settings.spaces.push(space.clone());
    save_settings(settings)?;
    Ok(space)
}

pub fn update_space(
    settings: &mut AppSettings,
    id: &str,
    new_name: String,
    theme_id: String,
    share_skills_and_plugins: bool,
    has_desktop_shortcut: bool,
) -> Result<(String, SpaceConfig), CoGravityError> {
    let trimmed_name = new_name.trim().to_string();
    if trimmed_name.is_empty() {
        return Err(CoGravityError::InvalidSpace(
            "Space name cannot be empty.".to_string(),
        ));
    }
    let target_shortcut = shortcut_file_name(&trimmed_name);
    if settings.spaces.iter().any(|s| {
        s.id != id
            && (s.name.eq_ignore_ascii_case(&trimmed_name)
                || shortcut_file_name(&s.name).eq_ignore_ascii_case(&target_shortcut))
    }) {
        return Err(CoGravityError::InvalidSpace(format!(
            "Another Space already uses that name or shortcut '{target_shortcut}'."
        )));
    }

    let resolved_theme = resolve_theme(&theme_id);
    let space = settings
        .spaces
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or_else(|| CoGravityError::InvalidSpace(format!("Space '{id}' was not found.")))?;

    let previous_name = space.name.clone();
    space.name = trimmed_name;
    space.theme_id = resolved_theme.id;
    space.share_skills_and_plugins = share_skills_and_plugins;
    space.has_desktop_shortcut = has_desktop_shortcut;
    let updated = space.clone();

    save_settings(settings)?;
    Ok((previous_name, updated))
}

pub fn remove_space(settings: &mut AppSettings, id: &str) -> Result<SpaceConfig, CoGravityError> {
    let idx = settings
        .spaces
        .iter()
        .position(|s| s.id == id)
        .ok_or_else(|| CoGravityError::InvalidSpace(format!("Space '{id}' was not found.")))?;
    let removed = settings.spaces.remove(idx);
    save_settings(settings)?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_clean_unique_space_ids_from_vibe_names() {
        let mut existing = Vec::new();
        let id1 = generate_unique_space_id("Account 2 — Mobile App", &existing);
        assert_eq!(id1, "account-2-mobile-app");
        assert!(validate_space_id(&id1).is_ok());

        existing.push(SpaceConfig {
            id: id1,
            name: "Account 2 — Mobile App".to_string(),
            theme_id: "indigo".to_string(),
            share_skills_and_plugins: true,
            has_desktop_shortcut: true,
            last_healed_fingerprint: None,
            created_at_epoch_s: 0,
        });

        let id2 = generate_unique_space_id("Account 2 — Mobile App", &existing);
        assert_eq!(id2, "account-2-mobile-app-2");

        let unicode_only = generate_unique_space_id("🚀✨", &existing);
        assert_eq!(unicode_only, "space");
        assert!(validate_space_id(&unicode_only).is_ok());
    }

    #[test]
    fn portable_spaces_root_relocates_when_portable_folder_moves() {
        let base = std::env::temp_dir().join(format!("cogravity_port_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let moved_portable = base.join("D_Tools").join("CoGravity-Portable");
        let custom_existing = base.join("CustomExternalRoot");
        fs::create_dir_all(&moved_portable).expect("create moved portable dir");
        fs::create_dir_all(&custom_existing).expect("create custom root");

        // Moved portable folder whose saved spaces_root pointed at the old location's `Spaces`:
        let stale_old = base.join("Downloads").join("CoGravity-Portable").join("Spaces");
        assert_eq!(
            resolve_portable_spaces_root(&moved_portable, &stale_old),
            moved_portable.join("Spaces")
        );

        // Even if the old `Spaces` directory still exists on disk, a moved portable folder uses its own `Spaces`:
        fs::create_dir_all(&stale_old).expect("create old Spaces dir");
        assert_eq!(
            resolve_portable_spaces_root(&moved_portable, &stale_old),
            moved_portable.join("Spaces")
        );

        // Existing explicitly custom non-`Spaces` folder is respected:
        assert_eq!(
            resolve_portable_spaces_root(&moved_portable, &custom_existing),
            custom_existing
        );

        // A stray regular file at a custom path is NOT treated as a valid spaces root:
        let stray_file = base.join("NotADir.txt");
        fs::write(&stray_file, "file").expect("create stray file");
        assert_eq!(
            resolve_portable_spaces_root(&moved_portable, &stray_file),
            moved_portable.join("Spaces")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn ui_language_defaults_to_english_and_normalizes_variants() {
        let legacy: AppSettings = serde_json::from_str(r#"{"spaces":[]}"#).expect("legacy json");
        assert_eq!(legacy.ui_language, "en");
        assert_eq!(AppSettings::default().ui_language, "en");

        assert_eq!(normalize_ui_language(""), "en");
        assert_eq!(normalize_ui_language("en"), "en");
        assert_eq!(normalize_ui_language("fr-FR"), "en");
        assert_eq!(normalize_ui_language("zh-TW"), "zh-TW");
        assert_eq!(normalize_ui_language("zh_hant"), "zh-TW");
        assert_eq!(normalize_ui_language("zh-hk"), "zh-TW");
        assert_eq!(normalize_ui_language("zh-CN"), "zh-CN");
        assert_eq!(normalize_ui_language("zh_hans"), "zh-CN");
        assert_eq!(normalize_ui_language("zh-sg"), "zh-CN");
    }

    #[test]
    fn terms_acceptance_defaults_unaccepted_for_legacy_and_roundtrips() {
        let legacy: AppSettings = serde_json::from_str(r#"{"spaces":[]}"#).expect("legacy json");
        assert_eq!(legacy.accepted_terms_version, 0);
        assert_eq!(legacy.accepted_terms_at_epoch_s, None);
        assert!(!has_accepted_current_terms(&legacy));
        assert!(!has_accepted_current_terms(&AppSettings::default()));

        let mut accepted = legacy;
        mark_current_terms_accepted(&mut accepted);
        assert_eq!(accepted.accepted_terms_version, CURRENT_TERMS_VERSION);
        assert!(accepted.accepted_terms_at_epoch_s.is_some_and(|ts| ts > 0));
        assert!(has_accepted_current_terms(&accepted));

        let serialized = serde_json::to_string(&accepted).expect("serialize settings");
        assert!(serialized.contains("\"acceptedTermsVersion\":1"));
        let decoded: AppSettings = serde_json::from_str(&serialized).expect("deserialize settings");
        assert_eq!(decoded.accepted_terms_version, CURRENT_TERMS_VERSION);
        assert_eq!(decoded.accepted_terms_at_epoch_s, accepted.accepted_terms_at_epoch_s);
        assert!(has_accepted_current_terms(&decoded));
    }
}
