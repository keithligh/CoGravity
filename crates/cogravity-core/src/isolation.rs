//! Per-Space sandbox provisioning, Windows keyring isolation, and safe deletion.
//!
//! Builds each Space's isolated `user-data\` and `home\` directories, refreshes
//! `-keyring-unavailable` cache markers so Antigravity 2.0's `compositeTokenStorage`
//! never collides in Windows Credential Manager, links optional shared Skills/Plugins
//! via deletion-safe NTFS junctions, seeds sanitized non-identity `config.json` presets,
//! and supports 1-click account reset without touching user projects or chats.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use directories::UserDirs;
use serde_json::{Map, Value};

use crate::account::{
    auth_metadata_dirs, oauth_token_dirs, AUTH_METADATA_FILES, OAUTH_TOKEN_FILES,
};
use crate::config::{validate_space_id, SpaceConfig};
use crate::theme::resolve_theme;
use crate::CoGravityError;

#[derive(Debug, Clone)]
pub struct SpacePaths {
    pub root: PathBuf,
    pub user_data: PathBuf,
    pub home: PathBuf,
}

const STALE_LOCK_FILES: &[&str] = &[
    "SingletonLock",
    "SingletonSocket",
    "SingletonCookie",
    "DevToolsActivePort",
    "lockfile",
];

const EPHEMERAL_CACHE_DIRS: &[&str] = &[
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "Cache",
    "CachedData",
];

const REPAIR_EXTRA_DIRS: &[&str] = &["Crashpad", "logs"];

const KEYRING_BYPASS_MARKERS: &[&str] = &[
    "jetski-standalone-keyring-unavailable",
    "antigravity-keyring-unavailable",
    "jetski-cli-keyring-unavailable",
];

/// Strictly non-identity Antigravity 2.0 `userSettings` keys safe to seed from host `.gemini/config/config.json`.
/// Machine/remote-control/billing keys (`remoteControlEnabled`, `remoteControlHostname`,
/// `globalPermissionGrants`, `useAiCredits`) are intentionally excluded.
const SAFE_USER_SETTINGS_KEYS: &[&str] = &[
    "permissionPreset",
    "autoExecutionPolicy",
    "enableTerminalSandbox",
    "nonWorkspaceFileAccessPolicy",
    "orchestratorModel",
    "orchestratorExecutorModel",
    "permissionGrantsV2Migrated",
    "sandboxEnabledAtV2Migration",
];

/// 2099-01-01T00:00:00Z in Unix epoch seconds so `time.Since(modTime) < 1h` always stays true.
const KEYRING_MARKER_FUTURE_EPOCH_SECS: u64 = 4_070_908_800;

/// Short retry backoff (max 810ms total per locked entry) for Windows kernel handle rundown
/// when an Antigravity child process finishes closing handles immediately prior to deletion.
const TRANSIENT_FS_RETRY_MS: &[u64] = &[40, 100, 220, 450];

#[cfg(windows)]
const WIN_ATTR_READONLY: u32 = 0x0001;
#[cfg(windows)]
const WIN_ATTR_HIDDEN: u32 = 0x0002;
#[cfg(windows)]
const WIN_ATTR_SYSTEM: u32 = 0x0004;
#[cfg(windows)]
const WIN_ATTR_DIRECTORY: u32 = 0x0010;
#[cfg(windows)]
const WIN_ATTR_REPARSE_POINT: u32 = 0x0400;
#[cfg(windows)]
const WIN_ATTR_RESTRICTIVE_MASK: u32 = WIN_ATTR_READONLY | WIN_ATTR_HIDDEN | WIN_ATTR_SYSTEM;

fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (meta.file_attributes() & WIN_ATTR_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn is_transient_fs_err(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32 | 145))
}

#[cfg(windows)]
fn wide_null(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Clears `ReadOnly`, `Hidden`, and `System` attributes on a regular **non-reparse** entry.
/// Never call on a reparse point (`SetFileAttributesW` follows junctions to their targets).
#[cfg(windows)]
fn clear_regular_entry_attrs(path: &Path, is_dir: bool) {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        SetFileAttributesW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    };

    let wide = wide_null(path);
    let target_attr = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    unsafe {
        let _ = SetFileAttributesW(PCWSTR(wide.as_ptr()), target_attr);
    }
}

/// Clears `ReadOnly`, `Hidden`, and `System` attributes on a reparse point **itself** using
/// `FILE_FLAG_OPEN_REPARSE_POINT` so the link target is never opened or mutated.
#[cfg(windows)]
fn clear_reparse_entry_attrs_no_follow(path: &Path, is_dir: bool) {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FileBasicInfo, SetFileInformationByHandle, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_WRITE_ATTRIBUTES, OPEN_EXISTING,
    };

    let wide = wide_null(path);
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    unsafe {
        if let Ok(handle) = CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            share,
            None,
            OPEN_EXISTING,
            flags,
            HANDLE::default(),
        ) {
            let basic = FILE_BASIC_INFO {
                FileAttributes: if is_dir {
                    FILE_ATTRIBUTE_DIRECTORY.0
                } else {
                    FILE_ATTRIBUTE_NORMAL.0
                },
                ..Default::default()
            };
            let _ = SetFileInformationByHandle(
                handle,
                FileBasicInfo,
                (&basic as *const FILE_BASIC_INFO).cast::<c_void>(),
                size_of::<FILE_BASIC_INFO>() as u32,
            );
            let _ = CloseHandle(handle);
        }
    }
}

/// Removes an NTFS junction or symlink reparse point without ever traversing or mutating its target.
/// Uses `RemoveDirectoryW` (`fs::remove_dir`) which requests `DELETE` rather than `FILE_LIST_DIRECTORY`
/// (`ReadData`), bypassing Windows Shell `Everyone: Deny ReadData` ACLs (e.g. `INetCache\Content.IE5`).
#[cfg(windows)]
fn remove_reparse_point_no_follow(path: &Path, attrs: u32) -> Result<(), CoGravityError> {
    let is_dir_reparse = (attrs & WIN_ATTR_DIRECTORY) != 0;
    if is_dir_reparse {
        // Best-effort mount-point tag strip; ignored if `Everyone: Deny ReadData` blocks it.
        let _ = junction::delete(path);
        if matches!(fs::symlink_metadata(path), Err(err) if err.kind() == ErrorKind::NotFound) {
            return Ok(());
        }
    }

    let mut attempt = 0usize;
    loop {
        let res = if is_dir_reparse {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        };
        match res {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) if is_transient_fs_err(&err) && attempt < TRANSIENT_FS_RETRY_MS.len() => {
                if err.kind() == ErrorKind::PermissionDenied {
                    clear_reparse_entry_attrs_no_follow(path, is_dir_reparse);
                }
                thread::sleep(Duration::from_millis(TRANSIENT_FS_RETRY_MS[attempt]));
                attempt += 1;
            }
            Err(err) => return Err(CoGravityError::Io(err)),
        }
    }
}

/// Recursively deletes a sandbox directory tree on Windows without ever traversing any reparse point
/// (NTFS junctions or symlinks), clearing `ReadOnly`/`Hidden`/`System` attributes on regular entries
/// (`Start Menu`, `desktop.ini`, Git packfiles) and retrying transiently on Windows handle rundown.
fn remove_tree_no_follow(path: &Path) -> Result<(), CoGravityError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(CoGravityError::Io(err)),
    };

    if is_reparse_point(&meta) {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            return remove_reparse_point_no_follow(path, meta.file_attributes());
        }
        #[cfg(not(windows))]
        {
            return match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
                Err(_) => match fs::remove_dir(path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(CoGravityError::Io(e)),
                },
            };
        }
    }

    if meta.is_dir() {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if (meta.file_attributes() & WIN_ATTR_RESTRICTIVE_MASK) != 0 {
                clear_regular_entry_attrs(path, true);
            }
        }

        let mut read_attempt = 0usize;
        let entries: Vec<PathBuf> = loop {
            match fs::read_dir(path) {
                Ok(rd) => {
                    let mut paths = Vec::new();
                    for entry in rd {
                        paths.push(entry?.path());
                    }
                    break paths;
                }
                Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
                Err(err)
                    if is_transient_fs_err(&err)
                        && read_attempt < TRANSIENT_FS_RETRY_MS.len() =>
                {
                    #[cfg(windows)]
                    clear_regular_entry_attrs(path, true);
                    thread::sleep(Duration::from_millis(TRANSIENT_FS_RETRY_MS[read_attempt]));
                    read_attempt += 1;
                }
                Err(err) => return Err(CoGravityError::Io(err)),
            }
        };

        for child in entries {
            remove_tree_no_follow(&child)?;
        }

        let mut rm_attempt = 0usize;
        loop {
            match fs::remove_dir(path) {
                Ok(()) => return Ok(()),
                Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
                Err(err)
                    if is_transient_fs_err(&err) && rm_attempt < TRANSIENT_FS_RETRY_MS.len() =>
                {
                    #[cfg(windows)]
                    clear_regular_entry_attrs(path, true);
                    thread::sleep(Duration::from_millis(TRANSIENT_FS_RETRY_MS[rm_attempt]));
                    rm_attempt += 1;
                }
                Err(err) => return Err(CoGravityError::Io(err)),
            }
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & WIN_ATTR_RESTRICTIVE_MASK) != 0 {
            clear_regular_entry_attrs(path, false);
        }
    }

    let mut rm_attempt = 0usize;
    loop {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) if is_transient_fs_err(&err) && rm_attempt < TRANSIENT_FS_RETRY_MS.len() => {
                #[cfg(windows)]
                clear_regular_entry_attrs(path, false);
                thread::sleep(Duration::from_millis(TRANSIENT_FS_RETRY_MS[rm_attempt]));
                rm_attempt += 1;
            }
            Err(err) => return Err(CoGravityError::Io(err)),
        }
    }
}

pub fn space_paths(spaces_root: &Path, space_id: &str) -> SpacePaths {
    let root = spaces_root.join(space_id);
    SpacePaths {
        user_data: root.join("user-data"),
        home: root.join("home"),
        root,
    }
}

#[cfg(windows)]
fn ensure_junction(link: &Path, target: &Path) -> Result<(), CoGravityError> {
    if !target.is_dir() {
        return Ok(());
    }
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)?;
    }

    if fs::symlink_metadata(link).is_ok() {
        if junction::exists(link).unwrap_or(false) {
            let resolved_target = target.canonicalize().unwrap_or_else(|_| target.to_path_buf());
            let same_target = junction::get_target(link).ok().is_some_and(|current| {
                crate::normalize_path_key(&current) == crate::normalize_path_key(&resolved_target)
                    || crate::normalize_path_key(&current) == crate::normalize_path_key(target)
            });
            if same_target && link.exists() {
                return Ok(());
            }
            remove_junction_only(link)?;
        } else {
            // Preserve regular user folders without overwriting them.
            return Ok(());
        }
    }

    if crate::normalize_path_key(target) == crate::normalize_path_key(link) {
        return Ok(());
    }

    junction::create(target, link).map_err(|e| {
        CoGravityError::Io(std::io::Error::other(format!(
            "Failed to link folder {} -> {}: {e}",
            link.display(),
            target.display()
        )))
    })?;
    Ok(())
}

#[cfg(not(windows))]
fn ensure_junction(_link: &Path, _target: &Path) -> Result<(), CoGravityError> {
    Ok(())
}

/// Safely removes ONLY a directory reparse point (NTFS junction or symlink) without ever
/// deleting files in its target.
#[cfg(windows)]
fn remove_junction_only(link: &Path) -> Result<(), CoGravityError> {
    use std::os::windows::fs::MetadataExt;
    let Ok(meta) = fs::symlink_metadata(link) else {
        return Ok(());
    };
    if is_reparse_point(&meta) {
        remove_reparse_point_no_follow(link, meta.file_attributes())?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn remove_junction_only(_link: &Path) -> Result<(), CoGravityError> {
    Ok(())
}

fn ensure_user_known_folders(home_dir: &Path) -> Result<(), CoGravityError> {
    fs::create_dir_all(home_dir)?;

    let user_dirs = UserDirs::new();
    let folders: [(&str, Option<PathBuf>); 3] = [
        (
            "Desktop",
            user_dirs
                .as_ref()
                .and_then(|u| u.desktop_dir().map(Path::to_path_buf)),
        ),
        (
            "Documents",
            user_dirs
                .as_ref()
                .and_then(|u| u.document_dir().map(Path::to_path_buf)),
        ),
        (
            "Downloads",
            user_dirs
                .as_ref()
                .and_then(|u| u.download_dir().map(Path::to_path_buf)),
        ),
    ];

    for (name, real_target) in folders {
        let link = home_dir.join(name);
        if let Some(target) = real_target {
            if target.is_dir() {
                ensure_junction(&link, &target)?;
                continue;
            }
        }
        if fs::symlink_metadata(&link).is_err() {
            fs::create_dir_all(&link)?;
        }
    }

    Ok(())
}

/// Writes and timestamp-refreshes Antigravity 2.0's `compositeTokenStorage` keyring-bypass markers
/// inside `<space>/home/.gemini/cache` and `<space>/home/.gemini/antigravity/cache` so Windows
/// Credential Manager (`gemini:antigravity`) never leaks the primary account into parallel Spaces.
fn ensure_keyring_bypass_markers(home_dir: &Path) -> Result<(), CoGravityError> {
    let cache_dirs = [
        home_dir.join(".gemini").join("cache"),
        home_dir.join(".gemini").join("antigravity").join("cache"),
    ];
    let future_mtime = UNIX_EPOCH + Duration::from_secs(KEYRING_MARKER_FUTURE_EPOCH_SECS);

    for cache_dir in cache_dirs {
        fs::create_dir_all(&cache_dir)?;
        for marker in KEYRING_BYPASS_MARKERS {
            let marker_path = cache_dir.join(marker);
            let mut file = fs::File::create(&marker_path)?;
            file.write_all(b"2099-01-01T00:00:00Z\n")?;
            let _ = file.set_modified(future_mtime);
        }
    }
    Ok(())
}

fn managed_skill_relative_paths() -> [PathBuf; 6] {
    [
        PathBuf::from(".gemini").join("config").join("plugins"),
        PathBuf::from(".gemini").join("config").join("sidecars"),
        PathBuf::from(".gemini").join("config").join("node_modules"),
        PathBuf::from(".gemini").join("antigravity").join("skills"),
        PathBuf::from(".gemini").join("skills"),
        PathBuf::from(".agents").join("skills"),
    ]
}

fn build_sanitized_gemini_config(host_map: &Map<String, Value>) -> Map<String, Value> {
    let mut sanitized = Map::new();

    if let Some(Value::Object(plugins)) = host_map.get("plugins") {
        sanitized.insert("plugins".to_string(), Value::Object(plugins.clone()));
    }
    if let Some(Value::Object(sidecars)) = host_map.get("sidecars") {
        sanitized.insert("sidecars".to_string(), Value::Object(sidecars.clone()));
    }
    if let Some(Value::Object(settings)) = host_map.get("userSettings") {
        let mut safe_settings = Map::new();
        for &key in SAFE_USER_SETTINGS_KEYS {
            if let Some(val) = settings.get(key) {
                safe_settings.insert(key.to_string(), val.clone());
            }
        }
        if !safe_settings.is_empty() {
            sanitized.insert("userSettings".to_string(), Value::Object(safe_settings));
        }
    }

    sanitized
}

/// Seeds a sanitized `.gemini/config/config.json` on first Space setup (preserving plugins,
/// sidecars, and safe non-identity permission/model presets while stripping remote-control and
/// billing keys) and merges newly added host plugins/sidecars on subsequent launches without
/// clobbering Space-local preferences.
fn reconcile_sanitized_gemini_config(src_cfg: &Path, dst_cfg: &Path) -> Result<(), CoGravityError> {
    let Ok(raw_host) = fs::read_to_string(src_cfg) else {
        return Ok(());
    };
    let Ok(Value::Object(host_map)) = serde_json::from_str::<Value>(&raw_host) else {
        return Ok(());
    };

    let sanitized = build_sanitized_gemini_config(&host_map);
    if sanitized.is_empty() {
        return Ok(());
    }

    if let Some(parent) = dst_cfg.parent() {
        fs::create_dir_all(parent)?;
    }

    if !dst_cfg.exists() {
        let serialized = serde_json::to_string_pretty(&Value::Object(sanitized))?;
        crate::atomic_write_str(dst_cfg, &serialized)?;
        return Ok(());
    }

    let Ok(raw_dst) = fs::read_to_string(dst_cfg) else {
        return Ok(());
    };
    let Ok(Value::Object(mut dst_map)) = serde_json::from_str::<Value>(&raw_dst) else {
        return Ok(());
    };

    let mut changed = false;
    for section in ["plugins", "sidecars"] {
        if let Some(Value::Object(src_entries)) = sanitized.get(section) {
            let dst_entry = dst_map
                .entry(section.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(dst_entries) = dst_entry {
                for (k, v) in src_entries {
                    if !dst_entries.contains_key(k) {
                        dst_entries.insert(k.clone(), v.clone());
                        changed = true;
                    }
                }
            }
        }
    }

    if changed {
        let serialized = serde_json::to_string_pretty(&Value::Object(dst_map))?;
        crate::atomic_write_str(dst_cfg, &serialized)?;
    }
    Ok(())
}

/// Links or unlinks strictly non-credential host skills, plugins, sidecars, and sanitized presets
/// so Vibe Coders keep their Antigravity 2.0 tools across accounts without leaking Google sessions.
fn reconcile_shared_skills(home_dir: &Path, enabled: bool) -> Result<(), CoGravityError> {
    let gemini_dir = home_dir.join(".gemini");
    fs::create_dir_all(&gemini_dir)?;

    let real_home = UserDirs::new().map(|u| u.home_dir().to_path_buf());
    for rel in managed_skill_relative_paths() {
        let link = home_dir.join(&rel);
        if enabled {
            if let Some(target) = real_home.as_ref().map(|h| h.join(&rel)) {
                if target.is_dir() {
                    ensure_junction(&link, &target)?;
                }
            }
        } else {
            remove_junction_only(&link)?;
        }
    }

    if enabled {
        if let Some(real_h) = real_home {
            let src_gemini_md = real_h.join(".gemini").join("GEMINI.md");
            let dst_gemini_md = gemini_dir.join("GEMINI.md");
            if src_gemini_md.is_file() && !dst_gemini_md.exists() {
                let _ = fs::copy(&src_gemini_md, &dst_gemini_md);
            }

            let src_cfg = real_h.join(".gemini").join("config").join("config.json");
            let dst_cfg = gemini_dir.join("config").join("config.json");
            reconcile_sanitized_gemini_config(&src_cfg, &dst_cfg)?;
        }
    }

    Ok(())
}

/// Merges Antigravity 2.0 `app_storage.json` string-typed settings while preserving all user data:
/// - `autoCheckForUpdates`: `"false"` (prevents colliding background updater restarts)
/// - `hubSurfaceBackgroundColor`: dark surface tint matching the Space's theme preset
/// - `runInBackground`: `"false"` on initial creation so closing a Space window cleanly quits its LS
fn configure_app_storage(user_data: &Path, hub_surface_color: &str) -> Result<(), CoGravityError> {
    fs::create_dir_all(user_data)?;
    let path = user_data.join("app_storage.json");

    let mut map = if let Ok(raw) = fs::read_to_string(&path) {
        match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(obj)) => obj,
            _ => Map::new(),
        }
    } else {
        Map::new()
    };

    map.insert(
        "autoCheckForUpdates".to_string(),
        Value::String("false".to_string()),
    );
    map.insert(
        "hubSurfaceBackgroundColor".to_string(),
        Value::String(hub_surface_color.to_string()),
    );
    map.entry("runInBackground".to_string())
        .or_insert_with(|| Value::String("false".to_string()));

    let serialized = serde_json::to_string_pretty(&Value::Object(map))?;
    crate::atomic_write_str(&path, &serialized)?;
    Ok(())
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if fs::symlink_metadata(&p).is_ok_and(|m| is_reparse_point(&m)) {
            continue;
        }
        if p.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn clean_stale_locks(user_data: &Path) {
    for lock_name in STALE_LOCK_FILES {
        let target = user_data.join(lock_name);
        let _ = remove_file_if_present(&target);
    }
}

fn purge_cache_dirs(user_data: &Path, names: &[&str]) -> u64 {
    let mut freed = 0u64;
    for name in names {
        let dir = user_data.join(name);
        if dir.is_dir() {
            freed = freed.saturating_add(dir_size_bytes(&dir));
            let _ = remove_tree_no_follow(&dir);
        }
    }
    freed
}

/// Prepares a Space sandbox before launching Antigravity 2.0 and performs silent auto-healing
/// if the Space is not running. Returns `(SpacePaths, fingerprint_changed)`.
pub fn prepare_space_for_launch(
    spaces_root: &Path,
    space: &SpaceConfig,
    current_fingerprint: Option<&str>,
    is_currently_running: bool,
) -> Result<(SpacePaths, bool), CoGravityError> {
    validate_space_id(&space.id)?;
    let paths = space_paths(spaces_root, &space.id);
    fs::create_dir_all(&paths.user_data)?;
    fs::create_dir_all(&paths.home)?;

    ensure_user_known_folders(&paths.home)?;
    ensure_keyring_bypass_markers(&paths.home)?;
    reconcile_shared_skills(&paths.home, space.share_skills_and_plugins)?;

    let theme = resolve_theme(&space.theme_id);
    configure_app_storage(&paths.user_data, &theme.hub_surface_color)?;

    let mut fingerprint_updated = false;
    if !is_currently_running {
        clean_stale_locks(&paths.user_data);
        if let Some(fp) = current_fingerprint {
            if space.last_healed_fingerprint.as_deref() != Some(fp) {
                let _ = purge_cache_dirs(&paths.user_data, EPHEMERAL_CACHE_DIRS);
                fingerprint_updated = true;
            }
        }
    }

    Ok((paths, fingerprint_updated))
}

/// Immediately reconciles shared-skill NTFS junctions (and sanitized `config.json` when
/// `enabled == true`) for an existing stopped Space so toggling **Share my installed skills,
/// plugins & presets** in **Edit Space** takes effect on disk right away without waiting for
/// the next launch. No-ops cleanly if the Space's `home` directory has not been created yet.
pub fn sync_stopped_space_shared_skills(
    spaces_root: &Path,
    space_id: &str,
    enabled: bool,
) -> Result<(), CoGravityError> {
    validate_space_id(space_id)?;
    let paths = space_paths(spaces_root, space_id);
    if !paths.home.is_dir() {
        return Ok(());
    }
    reconcile_shared_skills(&paths.home, enabled)
}

/// Manually heals stale crash locks and clears ephemeral GPU/V8 caches of a stopped Space
/// without touching Google sign-in sessions, projects, or conversations.
pub fn repair_stopped_space(spaces_root: &Path, space_id: &str) -> Result<u64, CoGravityError> {
    validate_space_id(space_id)?;
    let paths = space_paths(spaces_root, space_id);
    if !paths.user_data.is_dir() {
        return Ok(0);
    }
    clean_stale_locks(&paths.user_data);
    let mut freed = purge_cache_dirs(&paths.user_data, EPHEMERAL_CACHE_DIRS);
    freed = freed.saturating_add(purge_cache_dirs(&paths.user_data, REPAIR_EXTRA_DIRS));
    Ok(freed)
}

/// Removes a single file (or reparse point without following its target), stripping restrictive
/// Windows attributes on regular files and retrying transiently during Chromium SQLite/handle rundown.
fn remove_file_if_present(path: &Path) -> Result<(), CoGravityError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(CoGravityError::Io(err)),
    };

    if is_reparse_point(&meta) {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            return remove_reparse_point_no_follow(path, meta.file_attributes());
        }
        #[cfg(not(windows))]
        {
            return match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
                Err(err) => Err(CoGravityError::Io(err)),
            };
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & WIN_ATTR_RESTRICTIVE_MASK) != 0 {
            clear_regular_entry_attrs(path, false);
        }
    }

    let mut attempt = 0usize;
    loop {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) if is_transient_fs_err(&err) && attempt < TRANSIENT_FS_RETRY_MS.len() => {
                #[cfg(windows)]
                clear_regular_entry_attrs(path, false);
                thread::sleep(Duration::from_millis(TRANSIENT_FS_RETRY_MS[attempt]));
                attempt += 1;
            }
            Err(err) => return Err(CoGravityError::Io(err)),
        }
    }
}

/// Signs out only a stopped Space's saved Google OAuth session & Electron login cookies
/// so the user can sign into a different Google account without losing conversations,
/// settings, theme tint, or Desktop/Start Menu shortcuts.
pub fn reset_space_account(spaces_root: &Path, space_id: &str) -> Result<(), CoGravityError> {
    validate_space_id(space_id)?;
    let paths = space_paths(spaces_root, space_id);

    let gemini_dir = paths.home.join(".gemini");
    for dir in oauth_token_dirs(&gemini_dir) {
        for name in OAUTH_TOKEN_FILES {
            remove_file_if_present(&dir.join(name))?;
        }
    }
    for dir in auth_metadata_dirs(&gemini_dir) {
        for name in AUTH_METADATA_FILES {
            remove_file_if_present(&dir.join(name))?;
        }
    }

    let app_storage_path = paths.user_data.join("app_storage.json");
    if let Ok(raw) = fs::read_to_string(&app_storage_path) {
        if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(&raw) {
            let removed_user = map.remove("agy.onboarding.lastLoginUsername").is_some();
            let removed_tos = map.remove("agy.onboarding.lastLoginIsGcpTos").is_some();
            if removed_user || removed_tos {
                let serialized = serde_json::to_string_pretty(&Value::Object(map))?;
                crate::atomic_write_str(&app_storage_path, &serialized)?;
            }
        }
    }

    let primary_cookies = [
        paths.user_data.join("Network").join("Cookies"),
        paths.user_data.join("Cookies"),
    ];
    for cookie in primary_cookies {
        remove_file_if_present(&cookie)?;
    }

    let cookie_journals = [
        paths.user_data.join("Network").join("Cookies-journal"),
        paths.user_data.join("Cookies-journal"),
    ];
    for journal in cookie_journals {
        let _ = remove_file_if_present(&journal);
    }

    Ok(())
}

/// Safely deletes a Space's isolated sandbox directory, explicitly unlinking every managed NTFS
/// junction FIRST so host Desktop, Documents, Downloads, and skills/plugins are never touched.
pub fn remove_space_sandbox(spaces_root: &Path, space_id: &str) -> Result<(), CoGravityError> {
    validate_space_id(space_id)?;
    let paths = space_paths(spaces_root, space_id);
    if !paths.root.exists() {
        return Ok(());
    }

    let mut managed_junctions = vec![
        paths.home.join("Desktop"),
        paths.home.join("Documents"),
        paths.home.join("Downloads"),
    ];
    for rel in managed_skill_relative_paths() {
        managed_junctions.push(paths.home.join(rel));
    }
    for link in managed_junctions {
        remove_junction_only(&link)?;
    }

    remove_tree_no_follow(&paths.root)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_app_storage_writes_keyring_markers_and_heals_caches() {
        let base = std::env::temp_dir().join(format!("cogravity_iso_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        let space = SpaceConfig {
            id: "account-2".to_string(),
            name: "Account 2".to_string(),
            theme_id: "emerald".to_string(),
            share_skills_and_plugins: false,
            has_desktop_shortcut: false,
            last_healed_fingerprint: Some("old-fp".to_string()),
            created_at_epoch_s: 0,
        };

        let paths = space_paths(&base, &space.id);
        fs::create_dir_all(paths.user_data.join("GPUCache")).expect("create GPUCache");
        fs::write(
            paths.user_data.join("GPUCache").join("shader.bin"),
            vec![7u8; 1024],
        )
        .expect("write shader cache");
        fs::write(paths.user_data.join("SingletonLock"), "stale").expect("write stale lock");
        fs::write(
            paths.user_data.join("app_storage.json"),
            r#"{"agy.onboarding.lastLoginUsername":"alice@example.com"}"#,
        )
        .expect("write existing app_storage");

        let (_, updated) =
            prepare_space_for_launch(&base, &space, Some("new-fp"), false).expect("prepare");
        assert!(updated);
        assert!(!paths.user_data.join("SingletonLock").exists());
        assert!(!paths.user_data.join("GPUCache").exists());

        // Verify keyring-unavailable markers written in both cache locations.
        for marker in KEYRING_BYPASS_MARKERS {
            assert!(paths.home.join(".gemini").join("cache").join(marker).is_file());
            assert!(paths
                .home
                .join(".gemini")
                .join("antigravity")
                .join("cache")
                .join(marker)
                .is_file());
        }

        let raw = fs::read_to_string(paths.user_data.join("app_storage.json"))
            .expect("read app_storage");
        let parsed: Value = serde_json::from_str(&raw).expect("parse app_storage");
        assert_eq!(
            parsed["agy.onboarding.lastLoginUsername"],
            Value::String("alice@example.com".to_string())
        );
        assert_eq!(
            parsed["autoCheckForUpdates"],
            Value::String("false".to_string())
        );
        assert_eq!(
            parsed["runInBackground"],
            Value::String("false".to_string())
        );
        assert_eq!(
            parsed["hubSurfaceBackgroundColor"],
            Value::String("#071410".to_string())
        );

        // Verify existing user override `runInBackground: "true"` is preserved.
        fs::write(
            paths.user_data.join("app_storage.json"),
            r#"{"runInBackground":"true","agy.onboarding.lastLoginUsername":"alice@example.com"}"#,
        )
        .expect("override runInBackground");
        configure_app_storage(&paths.user_data, "#071410").expect("re-merge app_storage");
        let parsed2: Value = serde_json::from_str(
            &fs::read_to_string(paths.user_data.join("app_storage.json")).expect("read"),
        )
        .expect("parse");
        assert_eq!(parsed2["runInBackground"], Value::String("true".to_string()));

        remove_space_sandbox(&base, &space.id).expect("remove sandbox cleanly");
        assert!(!paths.root.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn seeds_sanitized_gemini_config_stripping_remote_and_billing_keys() {
        let base = std::env::temp_dir().join(format!("cogravity_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("create temp base");

        let src = base.join("host_config.json");
        let dst = base.join("space_config.json");
        fs::write(
            &src,
            r#"{
                "plugins": { "demo-plugin": { "enabled": true } },
                "sidecars": { "viewer": { "enabled": true } },
                "userSettings": {
                    "permissionPreset": "Turbo",
                    "enableTerminalSandbox": false,
                    "orchestratorModel": "gemini-3",
                    "remoteControlEnabled": true,
                    "remoteControlHostname": "demo-workstation",
                    "useAiCredits": true,
                    "globalPermissionGrants": { "secret": true }
                },
                "internalAuth": "never-copy"
            }"#,
        )
        .expect("write host config");

        reconcile_sanitized_gemini_config(&src, &dst).expect("seed sanitized config");
        let seeded: Value =
            serde_json::from_str(&fs::read_to_string(&dst).expect("read dst")).expect("parse dst");
        assert_eq!(seeded["plugins"]["demo-plugin"]["enabled"], Value::Bool(true));
        assert_eq!(seeded["sidecars"]["viewer"]["enabled"], Value::Bool(true));
        assert_eq!(
            seeded["userSettings"]["permissionPreset"],
            Value::String("Turbo".to_string())
        );
        assert_eq!(
            seeded["userSettings"]["enableTerminalSandbox"],
            Value::Bool(false)
        );
        assert!(seeded["userSettings"].get("remoteControlEnabled").is_none());
        assert!(seeded["userSettings"].get("remoteControlHostname").is_none());
        assert!(seeded["userSettings"].get("useAiCredits").is_none());
        assert!(seeded["userSettings"].get("globalPermissionGrants").is_none());
        assert!(seeded.get("internalAuth").is_none());

        // Confirm subsequent merge adds new plugins without clobbering Space-local userSettings.
        fs::write(
            &dst,
            r#"{
                "plugins": { "demo-plugin": { "enabled": false } },
                "userSettings": { "permissionPreset": "Default" }
            }"#,
        )
        .expect("customize space config");
        fs::write(
            &src,
            r#"{
                "plugins": { "demo-plugin": { "enabled": true }, "firebase": { "enabled": true } },
                "userSettings": { "permissionPreset": "Turbo" }
            }"#,
        )
        .expect("update host config");
        reconcile_sanitized_gemini_config(&src, &dst).expect("merge new plugins");
        let merged: Value = serde_json::from_str(&fs::read_to_string(&dst).expect("read merged"))
            .expect("parse merged");
        assert_eq!(merged["plugins"]["demo-plugin"]["enabled"], Value::Bool(false));
        assert_eq!(merged["plugins"]["firebase"]["enabled"], Value::Bool(true));
        assert_eq!(
            merged["userSettings"]["permissionPreset"],
            Value::String("Default".to_string())
        );
        let leftover_tmps: Vec<_> = fs::read_dir(&base)
            .expect("read_dir base")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmps.is_empty(), "atomic config write must leave zero .tmp files");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn reset_space_account_clears_auth_without_touching_theme_or_conversations() {
        let base = std::env::temp_dir().join(format!("cogravity_reset_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        let paths = space_paths(&base, "acct-2");
        let gemini = paths.home.join(".gemini");
        let ag_dir = gemini.join("antigravity");
        let cache_dir = gemini.join("cache");
        let convos = ag_dir.join("conversations");
        let network = paths.user_data.join("Network");
        fs::create_dir_all(&convos).expect("create convos");
        fs::create_dir_all(&cache_dir).expect("create cache");
        fs::create_dir_all(&network).expect("create network");

        fs::write(
            gemini.join("jetski-standalone-oauth-token"),
            r#"{"id_token_email":"a@b.com"}"#,
        )
        .expect("write root token");
        fs::write(
            ag_dir.join("antigravity-oauth-token"),
            r#"{"id_token_email":"a@b.com"}"#,
        )
        .expect("write antigravity token");
        fs::write(
            cache_dir.join("jetski-cli-oauth-token"),
            r#"{"id_token_email":"a@b.com"}"#,
        )
        .expect("write cache token");
        fs::write(gemini.join("google_accounts.json"), r#"{"active":"a@b.com"}"#)
            .expect("write accounts");
        fs::write(convos.join("chat-1.pb"), b"keep-me").expect("write convo");
        let cookies_path = network.join("Cookies");
        fs::write(&cookies_path, b"cookie-jar").expect("write cookies");
        let mut perms = fs::metadata(&cookies_path)
            .expect("cookies metadata")
            .permissions();
        perms.set_readonly(true);
        fs::set_permissions(&cookies_path, perms).expect("mark cookies readonly");
        fs::write(
            paths.user_data.join("app_storage.json"),
            r##"{"agy.onboarding.lastLoginUsername":"a@b.com","agy.onboarding.lastLoginIsGcpTos":"true","hubSurfaceBackgroundColor":"#0b0d1a"}"##,
        )
        .expect("write app_storage");

        reset_space_account(&base, "acct-2").expect("reset account");

        assert!(!gemini.join("jetski-standalone-oauth-token").exists());
        assert!(!ag_dir.join("antigravity-oauth-token").exists());
        assert!(!cache_dir.join("jetski-cli-oauth-token").exists());
        assert!(!gemini.join("google_accounts.json").exists());
        assert!(!network.join("Cookies").exists());
        assert!(convos.join("chat-1.pb").is_file());

        let parsed: Value = serde_json::from_str(
            &fs::read_to_string(paths.user_data.join("app_storage.json")).expect("read"),
        )
        .expect("parse");
        assert!(parsed.get("agy.onboarding.lastLoginUsername").is_none());
        assert!(parsed.get("agy.onboarding.lastLoginIsGcpTos").is_none());
        assert_eq!(
            parsed["hubSurfaceBackgroundColor"],
            Value::String("#0b0d1a".to_string())
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn remove_space_sandbox_preserves_files_behind_managed_junctions() {
        let base = std::env::temp_dir().join(format!("cogravity_junc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let spaces_root = base.join("spaces");
        let host_plugins = base.join("host-plugins");
        let host_sidecars = base.join("host-sidecars");
        let host_ag_skills = base.join("host-ag-skills");
        fs::create_dir_all(&host_plugins).expect("create host plugins target");
        fs::create_dir_all(&host_sidecars).expect("create host sidecars target");
        fs::create_dir_all(&host_ag_skills).expect("create host ag skills target");

        let s_plugins = host_plugins.join("plugin-sentinel.txt");
        let s_sidecars = host_sidecars.join("sidecar-sentinel.txt");
        let s_skills = host_ag_skills.join("skill-sentinel.txt");
        fs::write(&s_plugins, "keep-plugins").expect("write plugin sentinel");
        fs::write(&s_sidecars, "keep-sidecars").expect("write sidecar sentinel");
        fs::write(&s_skills, "keep-skills").expect("write skill sentinel");

        let paths = space_paths(&spaces_root, "acct-junc");
        fs::create_dir_all(&paths.user_data).expect("create user-data");
        fs::create_dir_all(&paths.home).expect("create home");

        ensure_junction(
            &paths.home.join(".gemini").join("config").join("plugins"),
            &host_plugins,
        )
        .expect("link plugins");
        ensure_junction(
            &paths.home.join(".gemini").join("config").join("sidecars"),
            &host_sidecars,
        )
        .expect("link sidecars");
        ensure_junction(
            &paths.home.join(".gemini").join("antigravity").join("skills"),
            &host_ag_skills,
        )
        .expect("link ag skills");

        remove_space_sandbox(&spaces_root, "acct-junc").expect("delete sandbox safely");
        assert!(!paths.root.exists());
        assert_eq!(fs::read_to_string(&s_plugins).expect("read"), "keep-plugins");
        assert_eq!(fs::read_to_string(&s_sidecars).expect("read"), "keep-sidecars");
        assert_eq!(fs::read_to_string(&s_skills).expect("read"), "keep-skills");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rejects_path_traversal_space_ids_in_sandbox_operations() {
        let base = std::env::temp_dir().join(format!("cogravity_trav_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let spaces_root = base.join("spaces");
        let outside = base.join("outside");
        fs::create_dir_all(&spaces_root).expect("create spaces root");
        fs::create_dir_all(&outside).expect("create outside dir");
        let sentinel = outside.join("keep.txt");
        fs::write(&sentinel, "do-not-touch").expect("write outside sentinel");

        for bad_id in ["../outside", r"..\outside", "", "bad/id"] {
            let bad_space = SpaceConfig {
                id: bad_id.to_string(),
                name: "Bad".to_string(),
                theme_id: "emerald".to_string(),
                share_skills_and_plugins: false,
                has_desktop_shortcut: false,
                last_healed_fingerprint: None,
                created_at_epoch_s: 0,
            };
            assert!(
                matches!(
                    prepare_space_for_launch(&spaces_root, &bad_space, None, false),
                    Err(CoGravityError::InvalidSpace(_))
                ),
                "prepare_space_for_launch must reject '{bad_id}'"
            );
            assert!(
                matches!(
                    repair_stopped_space(&spaces_root, bad_id),
                    Err(CoGravityError::InvalidSpace(_))
                ),
                "repair_stopped_space must reject '{bad_id}'"
            );
            assert!(
                matches!(
                    reset_space_account(&spaces_root, bad_id),
                    Err(CoGravityError::InvalidSpace(_))
                ),
                "reset_space_account must reject '{bad_id}'"
            );
            assert!(
                matches!(
                    remove_space_sandbox(&spaces_root, bad_id),
                    Err(CoGravityError::InvalidSpace(_))
                ),
                "remove_space_sandbox must reject '{bad_id}'"
            );
        }

        assert_eq!(
            fs::read_to_string(&sentinel).expect("outside sentinel must survive"),
            "do-not-touch"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn remove_space_sandbox_deletes_deny_readdata_junctions_and_readonly_system_dirs() {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_SYSTEM,
        };

        let base = std::env::temp_dir().join(format!("cogravity_ie5_{}", std::process::id()));
        let _ = remove_tree_no_follow(&base);
        let spaces_root = base.join("spaces");
        let host_keep = base.join("host-keep");
        fs::create_dir_all(&host_keep).expect("create host keep dir");
        let host_sentinel = host_keep.join("sentinel.txt");
        fs::write(&host_sentinel, "never-delete-host").expect("write host sentinel");

        let paths = space_paths(&spaces_root, "demo-space-repro");
        let ie_target = paths
            .home
            .join("AppData")
            .join("Local")
            .join("Microsoft")
            .join("Windows")
            .join("INetCache")
            .join("IE");
        let content_ie5 = paths
            .home
            .join("AppData")
            .join("Local")
            .join("Microsoft")
            .join("Windows")
            .join("INetCache")
            .join("Content.IE5");
        let start_menu_programs = paths
            .home
            .join("AppData")
            .join("Roaming")
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");

        fs::create_dir_all(&paths.user_data).expect("create user-data");
        fs::create_dir_all(&ie_target).expect("create IE cache target");
        fs::create_dir_all(&start_menu_programs).expect("create Start Menu Programs");
        fs::write(ie_target.join("entry.dat"), b"cache").expect("write IE cache file");
        let desktop_ini = start_menu_programs.join("desktop.ini");
        let readonly_file = start_menu_programs.join("locked.txt");
        fs::write(&desktop_ini, "[.ShellClassInfo]\r\n").expect("write desktop.ini");
        fs::write(&readonly_file, "readonly").expect("write readonly file");

        // Wire a managed junction to external host files that must survive deletion.
        ensure_junction(&paths.home.join("Desktop"), &host_keep).expect("link Desktop");

        // Reproduce Windows WinINet Content.IE5 junction + Hidden|System + Everyone Deny ReadData ACL.
        ensure_junction(&content_ie5, &ie_target).expect("create Content.IE5 junction");
        let icacls_output = crate::hidden_command("icacls")
            .arg(&content_ie5)
            .args(["/deny", "*S-1-1-0:(RD)", "/L"])
            .output()
            .expect("run icacls deny ReadData");
        assert!(
            icacls_output.status.success(),
            "icacls must apply Deny ReadData ACL"
        );
        assert!(
            fs::read_dir(&content_ie5).is_err(),
            "Content.IE5 Deny ReadData ACL must block directory enumeration prior to deletion"
        );

        // Reproduce Windows Start Menu ReadOnly directories and Hidden|System/ReadOnly files.
        let start_menu_dir = start_menu_programs.parent().expect("Start Menu parent");
        unsafe {
            let _ = SetFileAttributesW(
                PCWSTR(wide_null(start_menu_dir).as_ptr()),
                FILE_ATTRIBUTE_READONLY,
            );
            let _ = SetFileAttributesW(
                PCWSTR(wide_null(&start_menu_programs).as_ptr()),
                FILE_ATTRIBUTE_READONLY,
            );
            let _ = SetFileAttributesW(
                PCWSTR(wide_null(&desktop_ini).as_ptr()),
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
            );
            let _ = SetFileAttributesW(
                PCWSTR(wide_null(&readonly_file).as_ptr()),
                FILE_ATTRIBUTE_READONLY,
            );
        }

        // Apply Hidden|System to Content.IE5 reparse point itself via non-following handle.
        {
            use std::ffi::c_void;
            use std::mem::size_of;
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            use windows::Win32::Storage::FileSystem::{
                CreateFileW, FileBasicInfo, SetFileInformationByHandle, FILE_ATTRIBUTE_DIRECTORY,
                FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
                FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
                OPEN_EXISTING,
            };
            unsafe {
                if let Ok(handle) = CreateFileW(
                    PCWSTR(wide_null(&content_ie5).as_ptr()),
                    FILE_WRITE_ATTRIBUTES.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    HANDLE::default(),
                ) {
                    let basic = FILE_BASIC_INFO {
                        FileAttributes: (FILE_ATTRIBUTE_DIRECTORY
                            | FILE_ATTRIBUTE_HIDDEN
                            | FILE_ATTRIBUTE_SYSTEM)
                            .0,
                        ..Default::default()
                    };
                    let _ = SetFileInformationByHandle(
                        handle,
                        FileBasicInfo,
                        (&basic as *const FILE_BASIC_INFO).cast::<c_void>(),
                        size_of::<FILE_BASIC_INFO>() as u32,
                    );
                    let _ = CloseHandle(handle);
                }
            }
        }

        remove_space_sandbox(&spaces_root, "demo-space-repro")
            .expect("remove_space_sandbox must remove Content.IE5 Deny-ReadData & ReadOnly Start Menu");
        assert!(!paths.root.exists(), "sandbox root must be deleted");
        assert_eq!(
            fs::read_to_string(&host_sentinel).expect("host sentinel must survive"),
            "never-delete-host"
        );

        let _ = remove_tree_no_follow(&base);
    }

    #[cfg(windows)]
    #[test]
    fn sync_stopped_space_shared_skills_unlinks_junctions_immediately_and_ignores_uninitialized_home() {
        let base = std::env::temp_dir().join(format!(
            "cogravity_sync_skills_{}",
            std::process::id()
        ));
        let _ = remove_tree_no_follow(&base);
        let spaces_root = base.join("spaces");
        let host_skills = base.join("host_skills");
        fs::create_dir_all(&host_skills).expect("create host skills target");
        let host_sentinel = host_skills.join("keep.txt");
        fs::write(&host_sentinel, "host-skill-intact").expect("write host sentinel");

        // 1. Uninitialized Space (`home/` does not exist yet): must succeed without creating dirs.
        let uninit_paths = space_paths(&spaces_root, "uninit-space");
        sync_stopped_space_shared_skills(&spaces_root, "uninit-space", false)
            .expect("uninitialized space sync must no-op");
        assert!(
            !uninit_paths.home.exists(),
            "sync must not prematurely create Space home directory"
        );

        // 2. Existing Space with a managed `.gemini/skills` junction: toggling `false` unlinks it
        // immediately while keeping host target files intact.
        let paths = space_paths(&spaces_root, "stopped-space");
        let link = paths.home.join(".gemini").join("skills");
        fs::create_dir_all(link.parent().expect(".gemini parent")).expect("create .gemini");
        ensure_junction(&link, &host_skills).expect("create .gemini/skills junction");
        assert!(
            fs::symlink_metadata(&link).is_ok(),
            "junction must exist before toggling off"
        );

        sync_stopped_space_shared_skills(&spaces_root, "stopped-space", false)
            .expect("sync off must unlink managed junctions");
        assert!(
            fs::symlink_metadata(&link).is_err(),
            "managed .gemini/skills junction must be removed immediately"
        );
        assert_eq!(
            fs::read_to_string(&host_sentinel).expect("host skill sentinel must survive"),
            "host-skill-intact"
        );

        let _ = remove_tree_no_follow(&base);
    }
}
