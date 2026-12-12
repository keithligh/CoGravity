//! Per-Space sandbox provisioning, Windows keyring isolation, and safe deletion.
//!
//! Builds each Space's isolated `user-data\` and `home\` directories, refreshes
//! `-keyring-unavailable` cache markers so Antigravity 2.0's `compositeTokenStorage`
//! never collides in Windows Credential Manager, links optional shared Skills/Plugins
//! via deletion-safe NTFS junctions, seeds sanitized non-identity `config.json` presets,
//! and supports 1-click account reset without touching user projects or chats.

use std::collections::BTreeSet;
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

/// Strictly non-credential Marketplace provenance keys safe to pool and backfill across shared Spaces.
/// Per-Space `mcp` (`PluginMcpUserConfig.variables`) and local `enabled` overrides are excluded here.
const SAFE_PROVENANCE_KEYS: &[&str] = &[
    "installedFrom",
    "installProvenance",
    "installDir",
    "bundle",
    "disabledForReview",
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

fn managed_skill_relative_paths() -> [PathBuf; 7] {
    [
        PathBuf::from(".gemini").join("config").join("plugins"),
        PathBuf::from(".gemini").join("config").join("skills"),
        PathBuf::from(".gemini").join("config").join("sidecars"),
        PathBuf::from(".gemini").join("config").join("node_modules"),
        PathBuf::from(".gemini").join("antigravity").join("skills"),
        PathBuf::from(".gemini").join("skills"),
        PathBuf::from(".agents").join("skills"),
    ]
}

fn read_json_object(path: &Path) -> Option<Map<String, Value>> {
    let raw = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(&raw).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Parses an RFC3339 UTC timestamp into `(whole_seconds_prefix, nanoseconds)` so fractional
/// timestamps such as `...32.315Z` sort strictly newer than `...32Z`.
fn parse_rfc3339_sort_key(ts: &str) -> (String, u32) {
    let core = ts.trim().trim_end_matches(['Z', 'z']);
    let Some((whole, frac_raw)) = core.split_once('.') else {
        return (core.to_string(), 0);
    };
    let mut nanos = 0u32;
    let mut digits = 0u32;
    for b in frac_raw.bytes() {
        if !b.is_ascii_digit() {
            break;
        }
        if digits < 9 {
            nanos = nanos * 10 + u32::from(b - b'0');
            digits += 1;
        }
    }
    while digits < 9 {
        nanos *= 10;
        digits += 1;
    }
    (whole.to_string(), nanos)
}

fn read_plugin_manifest_version(plugins_dir: &Path, dir_name: &str) -> Option<String> {
    let manifest = read_json_object(&plugins_dir.join(dir_name).join("plugin.json"))?;
    manifest
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn entry_has_installed_from(entry: &Value) -> bool {
    entry
        .as_object()
        .and_then(|obj| obj.get("installedFrom"))
        .is_some_and(Value::is_object)
}

fn is_single_path_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
}

fn entry_dir_name<'a>(key: &'a str, entry: Option<&'a Value>) -> Option<&'a str> {
    if let Some(raw_dir) = entry
        .and_then(Value::as_object)
        .and_then(|obj| obj.get("installDir"))
        .filter(|v| !v.is_null())
    {
        return raw_dir
            .as_str()
            .map(str::trim)
            .filter(|d| is_single_path_segment(d));
    }
    is_single_path_segment(key).then_some(key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskEntryState {
    PresentDir,
    ConfirmedAbsent,
    Unreadable,
}

fn inspect_shared_entry(root: &Path, dir_name: &str) -> DiskEntryState {
    match fs::metadata(root.join(dir_name)) {
        Ok(meta) if meta.is_dir() => DiskEntryState::PresentDir,
        Ok(_) => DiskEntryState::ConfirmedAbsent,
        Err(err) if err.kind() == ErrorKind::NotFound => DiskEntryState::ConfirmedAbsent,
        Err(_) => DiskEntryState::Unreadable,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SectionSyncMode<'a> {
    /// Space folder is a verified junction to the existing host shared directory.
    SharedDir(&'a Path),
    /// Space folder is a managed junction pointing to the host shared path, whose target dir was removed.
    SharedTargetMissing,
    /// Space folder is a verified junction to the host shared path, whose target metadata is temporarily unreadable.
    SharedTargetUnreadable,
    /// Space keeps its own local regular folder (not linked to host): skip Marketplace receipt pooling/pruning.
    LocalUnshared,
    /// Pure JSON mode (unit tests without an on-disk directory): pool receipts without disk pruning.
    #[cfg(test)]
    Unchecked,
}

impl SectionSyncMode<'_> {
    fn reads_siblings(self) -> bool {
        match self {
            Self::SharedDir(_) => true,
            #[cfg(test)]
            Self::Unchecked => true,
            Self::SharedTargetMissing
            | Self::SharedTargetUnreadable
            | Self::LocalUnshared => false,
        }
    }
}

fn candidate_disk_state<'a>(
    mode: SectionSyncMode<'_>,
    key: &'a str,
    entry: Option<&'a Value>,
) -> (DiskEntryState, Option<&'a str>) {
    let resolved_dir = entry_dir_name(key, entry);
    let state = match mode {
        SectionSyncMode::SharedDir(root) => match resolved_dir {
            Some(dir_name) => inspect_shared_entry(root, dir_name),
            None => DiskEntryState::Unreadable,
        },
        SectionSyncMode::SharedTargetMissing => DiskEntryState::ConfirmedAbsent,
        #[cfg(test)]
        SectionSyncMode::Unchecked => DiskEntryState::PresentDir,
        SectionSyncMode::LocalUnshared | SectionSyncMode::SharedTargetUnreadable => {
            unreachable!()
        }
    };
    (state, resolved_dir)
}

fn provenance_rank(
    obj: &Map<String, Value>,
    manifest_version: Option<&str>,
    source_rank: u8,
) -> (bool, (String, u32), u8) {
    let version_matches_disk = manifest_version.is_some_and(|disk_ver| {
        obj.get("installedFrom")
            .and_then(Value::as_object)
            .and_then(|ifrom| ifrom.get("version"))
            .and_then(Value::as_str)
            .map(str::trim)
            == Some(disk_ver)
    });
    let installed_at = obj
        .get("installProvenance")
        .and_then(Value::as_object)
        .and_then(|prov| prov.get("installedAt"))
        .and_then(Value::as_str)
        .map_or_else(|| (String::new(), 0), parse_rfc3339_sort_key);
    (version_matches_disk, installed_at, source_rank)
}

fn extract_safe_provenance(obj: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for &key in SAFE_PROVENANCE_KEYS {
        if let Some(val) = obj.get(key) {
            out.insert(key.to_string(), val.clone());
        }
    }
    out
}

fn build_safe_user_settings(host_map: &Map<String, Value>) -> Option<Map<String, Value>> {
    let Value::Object(settings) = host_map.get("userSettings")? else {
        return None;
    };
    let mut safe_settings = Map::new();
    for &key in SAFE_USER_SETTINGS_KEYS {
        if let Some(val) = settings.get(key) {
            safe_settings.insert(key.to_string(), val.clone());
        }
    }
    (!safe_settings.is_empty()).then_some(safe_settings)
}

fn section_object<'a>(map: &'a Map<String, Value>, section: &str) -> Option<&'a Map<String, Value>> {
    map.get(section).and_then(Value::as_object)
}

/// Reconciles either `"plugins"` or `"skills"` inside a Space's `config.json`:
/// - Pools `installedFrom` and `installProvenance` across Primary and sibling shared Spaces.
/// - Replaces the allowlisted provenance fields as a unit on existing Space entries while preserving
///   per-Space `enabled` toggles and `mcp` variables (and stripping donor `mcp` variables).
/// - Drops orphaned Marketplace entries (`installedFrom` present) only on confirmed disk absence
///   (preserving entries on unreadable metadata, built-in non-`installedFrom` toggles such as `swarm`,
///   and local non-junction Space folders).
fn reconcile_provenance_section(
    section: &str,
    primary_map: &Map<String, Value>,
    sibling_maps: &[Map<String, Value>],
    mode: SectionSyncMode<'_>,
    dst_map: &mut Map<String, Value>,
) -> bool {
    if matches!(mode, SectionSyncMode::SharedTargetUnreadable) {
        return false;
    }

    let mut all_keys = BTreeSet::new();
    if let Some(p_entries) = section_object(primary_map, section) {
        all_keys.extend(p_entries.keys().cloned());
    }
    if !matches!(mode, SectionSyncMode::LocalUnshared) {
        for sib in sibling_maps {
            if let Some(s_entries) = section_object(sib, section) {
                all_keys.extend(s_entries.keys().cloned());
            }
        }
    }
    if let Some(d_entries) = section_object(dst_map, section) {
        all_keys.extend(d_entries.keys().cloned());
    }
    if all_keys.is_empty() {
        return false;
    }

    let section_existed = dst_map.get(section).is_some_and(Value::is_object);
    let mut dst_entries = dst_map
        .get(section)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut changed = false;

    for key in all_keys {
        let primary_val = section_object(primary_map, section).and_then(|m| m.get(&key));

        if matches!(mode, SectionSyncMode::LocalUnshared) {
            if section == "plugins" && !dst_entries.contains_key(&key) {
                if let Some(p_val) = primary_val {
                    if !entry_has_installed_from(p_val) {
                        if let Some(p_obj) = p_val.as_object() {
                            let mut seeded = extract_safe_provenance(p_obj);
                            if let Some(Value::Bool(enabled)) = p_obj.get("enabled") {
                                seeded.insert("enabled".to_string(), Value::Bool(*enabled));
                            }
                            if !seeded.is_empty() {
                                dst_entries.insert(key, Value::Object(seeded));
                                changed = true;
                            }
                        }
                    }
                }
            }
            continue;
        }

        let mut best_rank: Option<(bool, (String, u32), u8)> = None;
        let mut best_prov: Option<Map<String, Value>> = None;
        let mut any_marketplace_unreadable = false;

        let mut consider = |candidate: Option<&Value>, source_rank: u8| {
            let Some(val) = candidate else {
                return;
            };
            if !entry_has_installed_from(val) {
                return;
            }
            let (disk_state, resolved_dir) = candidate_disk_state(mode, &key, Some(val));
            match disk_state {
                DiskEntryState::PresentDir => {}
                DiskEntryState::Unreadable => {
                    any_marketplace_unreadable = true;
                    return;
                }
                DiskEntryState::ConfirmedAbsent => return,
            }
            let manifest_version = if section == "plugins" {
                match (mode, resolved_dir) {
                    (SectionSyncMode::SharedDir(root), Some(dir_name)) => {
                        read_plugin_manifest_version(root, dir_name)
                    }
                    _ => None,
                }
            } else {
                None
            };
            if let Some(obj) = val.as_object() {
                let rank = provenance_rank(obj, manifest_version.as_deref(), source_rank);
                if best_rank.as_ref().is_none_or(|curr| rank > *curr) {
                    best_rank = Some(rank);
                    best_prov = Some(extract_safe_provenance(obj));
                }
            }
        };

        consider(primary_val, 2);
        for sib in sibling_maps {
            consider(section_object(sib, section).and_then(|m| m.get(&key)), 1);
        }
        consider(dst_entries.get(&key), 0);

        if let Some(win) = best_prov {
            if let Some(Value::Object(dst_obj)) = dst_entries.get_mut(&key) {
                for &pkey in SAFE_PROVENANCE_KEYS {
                    match win.get(pkey) {
                        Some(pval) => {
                            if dst_obj.get(pkey) != Some(pval) {
                                dst_obj.insert(pkey.to_string(), pval.clone());
                                changed = true;
                            }
                        }
                        None => {
                            if dst_obj.remove(pkey).is_some() {
                                changed = true;
                            }
                        }
                    }
                }
            } else {
                let mut new_obj = Map::new();
                if section == "plugins" {
                    if let Some(Value::Bool(enabled)) =
                        primary_val.and_then(Value::as_object).and_then(|o| o.get("enabled"))
                    {
                        new_obj.insert("enabled".to_string(), Value::Bool(*enabled));
                    }
                }
                for (k, v) in win {
                    new_obj.insert(k, v);
                }
                dst_entries.insert(key, Value::Object(new_obj));
                changed = true;
            }
        } else if any_marketplace_unreadable {
            continue;
        } else if let Some(existing) = dst_entries.get(&key) {
            if entry_has_installed_from(existing) {
                dst_entries.remove(&key);
                changed = true;
            }
        } else if let Some(p_val) = primary_val {
            if entry_has_installed_from(p_val) {
                continue;
            }
            let Some(p_obj) = p_val.as_object() else {
                continue;
            };
            let (p_disk_state, _) = candidate_disk_state(mode, &key, Some(p_val));
            if p_disk_state == DiskEntryState::Unreadable {
                continue;
            }
            let mut seeded = extract_safe_provenance(p_obj);
            if section == "plugins" {
                if let Some(Value::Bool(enabled)) = p_obj.get("enabled") {
                    seeded.insert("enabled".to_string(), Value::Bool(*enabled));
                }
            }
            if p_disk_state == DiskEntryState::PresentDir
                || (section == "plugins" && !seeded.is_empty())
            {
                dst_entries.insert(key, Value::Object(seeded));
                changed = true;
            }
        }
    }

    if changed && (!dst_entries.is_empty() || section_existed) {
        dst_map.insert(section.to_string(), Value::Object(dst_entries));
    }
    changed
}

/// Seeds a sanitized `.gemini/config/config.json` on first Space setup (preserving safe
/// non-identity permission/model presets while stripping remote-control, billing, and per-Space
/// `mcp` variables), pools Marketplace `installedFrom` provenance across Primary and sibling
/// shared Spaces, backfills or upgrades existing Space entries as a unit without clobbering
/// Space-local `enabled` toggles, and cleans up uninstalled Marketplace receipts absent from disk.
fn reconcile_sanitized_gemini_config_with_sources(
    primary_cfg: &Path,
    sibling_plugin_cfgs: &[PathBuf],
    sibling_skill_cfgs: &[PathBuf],
    plugins_mode: SectionSyncMode<'_>,
    skills_mode: SectionSyncMode<'_>,
    dst_cfg: &Path,
) -> Result<(), CoGravityError> {
    let primary_map = read_json_object(primary_cfg).unwrap_or_default();
    let sibling_plugin_maps: Vec<Map<String, Value>> = if plugins_mode.reads_siblings() {
        sibling_plugin_cfgs
            .iter()
            .filter_map(|p| read_json_object(p))
            .collect()
    } else {
        Vec::new()
    };
    let sibling_skill_maps: Vec<Map<String, Value>> = if skills_mode.reads_siblings() {
        sibling_skill_cfgs
            .iter()
            .filter_map(|p| read_json_object(p))
            .collect()
    } else {
        Vec::new()
    };

    let dst_existed = dst_cfg.exists();
    let mut dst_map = if dst_existed {
        let Some(parsed) = read_json_object(dst_cfg) else {
            return Ok(());
        };
        parsed
    } else {
        Map::new()
    };

    if !dst_existed
        && primary_map.is_empty()
        && sibling_plugin_maps.is_empty()
        && sibling_skill_maps.is_empty()
    {
        return Ok(());
    }

    let mut changed = false;

    if !dst_existed {
        if let Some(safe_settings) = build_safe_user_settings(&primary_map) {
            dst_map.insert("userSettings".to_string(), Value::Object(safe_settings));
            changed = true;
        }
    }

    if let Some(src_sidecars) = section_object(&primary_map, "sidecars") {
        let mut sidecars_changed = false;
        let mut dst_sidecars = dst_map
            .get("sidecars")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (k, v) in src_sidecars {
            if !dst_sidecars.contains_key(k) {
                dst_sidecars.insert(k.clone(), v.clone());
                sidecars_changed = true;
            }
        }
        if sidecars_changed {
            dst_map.insert("sidecars".to_string(), Value::Object(dst_sidecars));
            changed = true;
        }
    }

    if reconcile_provenance_section(
        "plugins",
        &primary_map,
        &sibling_plugin_maps,
        plugins_mode,
        &mut dst_map,
    ) {
        changed = true;
    }

    if reconcile_provenance_section(
        "skills",
        &primary_map,
        &sibling_skill_maps,
        skills_mode,
        &mut dst_map,
    ) {
        changed = true;
    }

    if (!dst_existed && !dst_map.is_empty()) || (dst_existed && changed) {
        if let Some(parent) = dst_cfg.parent() {
            fs::create_dir_all(parent)?;
        }
        let serialized = serde_json::to_string_pretty(&Value::Object(dst_map))?;
        crate::atomic_write_str(dst_cfg, &serialized)?;
    }

    Ok(())
}

#[cfg(test)]
fn reconcile_sanitized_gemini_config(src_cfg: &Path, dst_cfg: &Path) -> Result<(), CoGravityError> {
    reconcile_sanitized_gemini_config_with_sources(
        src_cfg,
        &[],
        &[],
        SectionSyncMode::Unchecked,
        SectionSyncMode::Unchecked,
        dst_cfg,
    )
}

#[cfg(windows)]
fn junction_points_to(link: &Path, expected_target: &Path) -> bool {
    if !junction::exists(link).unwrap_or(false) {
        return false;
    }
    let Ok(current) = junction::get_target(link) else {
        return false;
    };
    let current_key = crate::normalize_path_key(&current);
    if current_key == crate::normalize_path_key(expected_target) {
        return true;
    }
    expected_target
        .canonicalize()
        .ok()
        .is_some_and(|resolved| current_key == crate::normalize_path_key(&resolved))
}

#[cfg(not(windows))]
fn junction_points_to(link: &Path, expected_target: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(link) else {
        return false;
    };
    if !is_reparse_point(&meta) {
        return false;
    }
    fs::read_link(link).ok().is_some_and(|current| {
        crate::normalize_path_key(&current) == crate::normalize_path_key(expected_target)
    })
}

fn classify_junction_target_metadata<'a>(
    host_target: &'a Path,
    meta_result: std::io::Result<fs::Metadata>,
) -> SectionSyncMode<'a> {
    match meta_result {
        Ok(meta) if meta.is_dir() => SectionSyncMode::SharedDir(host_target),
        Ok(_) => SectionSyncMode::SharedTargetMissing,
        Err(err) if err.kind() == ErrorKind::NotFound => SectionSyncMode::SharedTargetMissing,
        Err(_) => SectionSyncMode::SharedTargetUnreadable,
    }
}

fn resolve_section_sync_mode<'a>(link: &Path, host_target: &'a Path) -> SectionSyncMode<'a> {
    if junction_points_to(link, host_target) {
        classify_junction_target_metadata(host_target, fs::metadata(host_target))
    } else if fs::symlink_metadata(link).is_ok() {
        SectionSyncMode::LocalUnshared
    } else {
        match fs::metadata(host_target) {
            Err(err) if err.kind() == ErrorKind::NotFound => SectionSyncMode::SharedTargetMissing,
            _ => SectionSyncMode::LocalUnshared,
        }
    }
}

fn collect_sibling_shared_configs(
    spaces_root: &Path,
    current_space_id: &str,
    rel_folder: &Path,
    expected_target: &Path,
) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(spaces_root) else {
        return Vec::new();
    };
    let mut cfgs = Vec::new();
    for entry in entries.flatten() {
        let sib_name = entry.file_name();
        let sib_str = sib_name.to_string_lossy();
        let is_self = if cfg!(windows) {
            sib_str.eq_ignore_ascii_case(current_space_id)
        } else {
            sib_str == current_space_id
        };
        if is_self {
            continue;
        }
        let sib_home = entry.path().join("home");
        let sib_link = sib_home.join(rel_folder);
        let sib_cfg = sib_home.join(".gemini").join("config").join("config.json");
        if junction_points_to(&sib_link, expected_target) && sib_cfg.is_file() {
            cfgs.push(sib_cfg);
        }
    }
    cfgs.sort();
    cfgs
}

/// Links or unlinks strictly non-credential host skills, plugins, sidecars, and sanitized presets
/// so Vibe Coders keep their Antigravity 2.0 tools across accounts without leaking Google sessions.
fn reconcile_shared_skills(
    spaces_root: &Path,
    space_id: &str,
    home_dir: &Path,
    enabled: bool,
) -> Result<(), CoGravityError> {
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

            let plugins_rel = PathBuf::from(".gemini").join("config").join("plugins");
            let skills_rel = PathBuf::from(".gemini").join("config").join("skills");
            let real_plugins_dir = real_h.join(&plugins_rel);
            let real_skills_dir = real_h.join(&skills_rel);
            let space_plugins_link = home_dir.join(&plugins_rel);
            let space_skills_link = home_dir.join(&skills_rel);

            let plugins_mode = resolve_section_sync_mode(&space_plugins_link, &real_plugins_dir);
            let skills_mode = resolve_section_sync_mode(&space_skills_link, &real_skills_dir);

            let sibling_plugin_cfgs = match plugins_mode {
                SectionSyncMode::SharedDir(target) => {
                    collect_sibling_shared_configs(spaces_root, space_id, &plugins_rel, target)
                }
                _ => Vec::new(),
            };
            let sibling_skill_cfgs = match skills_mode {
                SectionSyncMode::SharedDir(target) => {
                    collect_sibling_shared_configs(spaces_root, space_id, &skills_rel, target)
                }
                _ => Vec::new(),
            };

            let src_cfg = real_h.join(".gemini").join("config").join("config.json");
            let dst_cfg = gemini_dir.join("config").join("config.json");
            reconcile_sanitized_gemini_config_with_sources(
                &src_cfg,
                &sibling_plugin_cfgs,
                &sibling_skill_cfgs,
                plugins_mode,
                skills_mode,
                &dst_cfg,
            )?;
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
    if !is_currently_running {
        reconcile_shared_skills(
            spaces_root,
            &space.id,
            &paths.home,
            space.share_skills_and_plugins,
        )?;
    }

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
    reconcile_shared_skills(spaces_root, space_id, &paths.home, enabled)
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
        let host_cfg_skills = base.join("host-cfg-skills");
        let host_sidecars = base.join("host-sidecars");
        let host_ag_skills = base.join("host-ag-skills");
        fs::create_dir_all(&host_plugins).expect("create host plugins target");
        fs::create_dir_all(&host_cfg_skills).expect("create host cfg skills target");
        fs::create_dir_all(&host_sidecars).expect("create host sidecars target");
        fs::create_dir_all(&host_ag_skills).expect("create host ag skills target");

        let s_plugins = host_plugins.join("plugin-sentinel.txt");
        let s_cfg_skills = host_cfg_skills.join("cfg-skill-sentinel.txt");
        let s_sidecars = host_sidecars.join("sidecar-sentinel.txt");
        let s_skills = host_ag_skills.join("skill-sentinel.txt");
        fs::write(&s_plugins, "keep-plugins").expect("write plugin sentinel");
        fs::write(&s_cfg_skills, "keep-cfg-skills").expect("write cfg skill sentinel");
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
            &paths.home.join(".gemini").join("config").join("skills"),
            &host_cfg_skills,
        )
        .expect("link cfg skills");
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
        assert_eq!(
            fs::read_to_string(&s_cfg_skills).expect("read"),
            "keep-cfg-skills"
        );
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

    #[test]
    fn backfills_and_upgrades_installed_from_while_preserving_space_toggles_and_mcp_isolation() {
        let base = std::env::temp_dir().join(format!("cogravity_prov_bf_{}", std::process::id()));
        let _ = remove_tree_no_follow(&base);
        let plugins_dir = base.join("shared_plugins");
        fs::create_dir_all(plugins_dir.join("firecrawl")).expect("create firecrawl dir");
        fs::write(
            plugins_dir.join("firecrawl").join("plugin.json"),
            r#"{"name":"firecrawl","version":"1.8.0"}"#,
        )
        .expect("write v1.8.0 manifest");

        let primary_cfg = base.join("primary_config.json");
        let dst_cfg = base.join("space_config.json");
        fs::write(
            &primary_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "enabled": true,
                        "installProvenance": { "installedAt": "2026-12-11T20:37:32.315063800Z" },
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/firecrawl",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.8.0"
                        },
                        "mcp": { "variables": { "PRIMARY_ONLY_SECRET": "do-not-leak" } }
                    }
                }
            }"#,
        )
        .expect("write primary cfg");
        fs::write(
            &dst_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "enabled": false,
                        "mcp": { "variables": { "SPACE_LOCAL_VAR": "keep-me" } }
                    }
                }
            }"#,
        )
        .expect("write space cfg without installedFrom");

        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[],
            &[],
            SectionSyncMode::SharedDir(&plugins_dir),
            SectionSyncMode::LocalUnshared,
            &dst_cfg,
        )
        .expect("backfill installedFrom");

        let after_bf: Value =
            serde_json::from_str(&fs::read_to_string(&dst_cfg).expect("read dst")).expect("parse");
        let fc = &after_bf["plugins"]["firecrawl"];
        assert_eq!(fc["enabled"], Value::Bool(false));
        assert_eq!(
            fc["installedFrom"]["id"],
            Value::String("antigravity-plugins-partners/plugin/firecrawl".to_string())
        );
        assert_eq!(fc["installedFrom"]["version"], Value::String("1.8.0".to_string()));
        assert_eq!(
            fc["mcp"]["variables"]["SPACE_LOCAL_VAR"],
            Value::String("keep-me".to_string())
        );
        assert!(fc["mcp"]["variables"].get("PRIMARY_ONLY_SECRET").is_none());

        // Upgrade plugin on disk and in Primary to 1.9.0 with NO installProvenance;
        // Space must upgrade version AND drop the stale v1.8.0 installProvenance as a unit
        // while keeping enabled=false and SPACE_LOCAL_VAR intact.
        fs::write(
            plugins_dir.join("firecrawl").join("plugin.json"),
            r#"{"name":"firecrawl","version":"1.9.0"}"#,
        )
        .expect("write v1.9.0 manifest");
        fs::write(
            &primary_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "enabled": true,
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/firecrawl",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.9.0"
                        }
                    }
                }
            }"#,
        )
        .expect("write upgraded primary cfg without installProvenance");

        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[],
            &[],
            SectionSyncMode::SharedDir(&plugins_dir),
            SectionSyncMode::LocalUnshared,
            &dst_cfg,
        )
        .expect("upgrade installedFrom version");

        let after_up: Value =
            serde_json::from_str(&fs::read_to_string(&dst_cfg).expect("read upgraded"))
                .expect("parse");
        assert_eq!(after_up["plugins"]["firecrawl"]["enabled"], Value::Bool(false));
        assert_eq!(
            after_up["plugins"]["firecrawl"]["installedFrom"]["version"],
            Value::String("1.9.0".to_string())
        );
        assert!(
            after_up["plugins"]["firecrawl"].get("installProvenance").is_none(),
            "stale v1.8.0 installProvenance must be dropped when winning v1.9.0 receipt omits it"
        );
        assert_eq!(
            after_up["plugins"]["firecrawl"]["mcp"]["variables"]["SPACE_LOCAL_VAR"],
            Value::String("keep-me".to_string())
        );

        let _ = remove_tree_no_follow(&base);
    }

    #[test]
    fn pools_sibling_space_provenance_and_keeps_primary_read_only() {
        let base = std::env::temp_dir().join(format!("cogravity_prov_sib_{}", std::process::id()));
        let _ = remove_tree_no_follow(&base);
        let plugins_dir = base.join("shared_plugins");
        fs::create_dir_all(plugins_dir.join("firecrawl")).expect("create firecrawl dir");
        fs::write(
            plugins_dir.join("firecrawl").join("plugin.json"),
            r#"{"name":"firecrawl","version":"1.8.0"}"#,
        )
        .expect("write manifest");

        let primary_cfg = base.join("primary_config.json");
        let primary_original = r#"{"plugins":{},"userSettings":{"permissionPreset":"Turbo"}}"#;
        fs::write(&primary_cfg, primary_original).expect("write primary cfg");

        let space_a_cfg = base.join("space_a_config.json");
        fs::write(
            &space_a_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "enabled": false,
                        "installProvenance": { "installedAt": "2026-12-11T20:37:32.315063800Z" },
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/firecrawl",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.8.0"
                        },
                        "mcp": { "variables": { "SIB_SECRET": "never-copy" } }
                    }
                }
            }"#,
        )
        .expect("write space-a cfg");

        let space_b_cfg = base.join("space_b_config.json");
        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            std::slice::from_ref(&space_a_cfg),
            &[],
            SectionSyncMode::SharedDir(&plugins_dir),
            SectionSyncMode::LocalUnshared,
            &space_b_cfg,
        )
        .expect("seed space-b with sibling provenance");

        let parsed_b: Value =
            serde_json::from_str(&fs::read_to_string(&space_b_cfg).expect("read space-b"))
                .expect("parse");
        let fc_b = &parsed_b["plugins"]["firecrawl"];
        assert_eq!(
            fc_b["installedFrom"]["id"],
            Value::String("antigravity-plugins-partners/plugin/firecrawl".to_string())
        );
        // Sibling disablement and MCP variables must never leak into space-b.
        assert!(fc_b.get("enabled").is_none());
        assert!(fc_b.get("mcp").is_none());

        // Reconciling space-a against Primary (which lacks firecrawl) must retain space-a's valid receipt
        // because plugins/firecrawl still exists on disk.
        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[space_b_cfg],
            &[],
            SectionSyncMode::SharedDir(&plugins_dir),
            SectionSyncMode::LocalUnshared,
            &space_a_cfg,
        )
        .expect("reconcile space-a");
        let parsed_a: Value =
            serde_json::from_str(&fs::read_to_string(&space_a_cfg).expect("read space-a"))
                .expect("parse");
        assert_eq!(
            parsed_a["plugins"]["firecrawl"]["installedFrom"]["version"],
            Value::String("1.8.0".to_string())
        );
        assert_eq!(
            fs::read_to_string(&primary_cfg).expect("read primary"),
            primary_original,
            "Primary config.json must stay strictly read-only"
        );

        let _ = remove_tree_no_follow(&base);
    }

    #[test]
    fn prunes_uninstalled_marketplace_receipts_while_preserving_builtin_plugin_toggles() {
        let base = std::env::temp_dir().join(format!("cogravity_prov_prune_{}", std::process::id()));
        let _ = remove_tree_no_follow(&base);
        let plugins_dir = base.join("shared_plugins");
        fs::create_dir_all(&plugins_dir).expect("create empty shared plugins dir");

        let primary_cfg = base.join("primary_config.json");
        fs::write(
            &primary_cfg,
            r#"{
                "plugins": {
                    "stale-marketplace": {
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/stale",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.0.0"
                        }
                    },
                    "swarm": { "enabled": false }
                }
            }"#,
        )
        .expect("write primary cfg");

        let dst_cfg = base.join("space_config.json");
        fs::write(
            &dst_cfg,
            r#"{
                "plugins": {
                    "removed-plugin": {
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/removed",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.0.0"
                        }
                    },
                    "swarm": { "enabled": true }
                }
            }"#,
        )
        .expect("write space cfg");

        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[],
            &[],
            SectionSyncMode::SharedDir(&plugins_dir),
            SectionSyncMode::LocalUnshared,
            &dst_cfg,
        )
        .expect("prune uninstalled marketplace entries");

        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&dst_cfg).expect("read dst")).expect("parse");
        let plugins = parsed["plugins"].as_object().expect("plugins object");
        assert!(!plugins.contains_key("removed-plugin"));
        assert!(!plugins.contains_key("stale-marketplace"));
        assert_eq!(plugins["swarm"]["enabled"], Value::Bool(true));

        // Confirmed missing shared root (e.g., host plugins dir deleted leaving dangling junction)
        // must also prune Marketplace receipts while retaining built-in non-installedFrom toggles.
        fs::write(
            &dst_cfg,
            r#"{
                "plugins": {
                    "dangling-plugin": {
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/dangling",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.0.0"
                        }
                    },
                    "swarm": { "enabled": true }
                }
            }"#,
        )
        .expect("write dangling space cfg");
        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[],
            &[],
            SectionSyncMode::SharedTargetMissing,
            SectionSyncMode::SharedTargetMissing,
            &dst_cfg,
        )
        .expect("prune under confirmed missing shared target");
        let parsed_missing: Value =
            serde_json::from_str(&fs::read_to_string(&dst_cfg).expect("read dst")).expect("parse");
        let plugins_missing = parsed_missing["plugins"].as_object().expect("plugins");
        assert!(!plugins_missing.contains_key("dangling-plugin"));
        assert_eq!(plugins_missing["swarm"]["enabled"], Value::Bool(true));

        let _ = remove_tree_no_follow(&base);
    }

    #[test]
    fn skips_marketplace_receipts_for_local_unshared_plugins_while_seeding_builtin_toggles() {
        let base = std::env::temp_dir().join(format!("cogravity_prov_local_{}", std::process::id()));
        let _ = remove_tree_no_follow(&base);
        fs::create_dir_all(&base).expect("create temp base");

        let primary_cfg = base.join("primary_config.json");
        fs::write(
            &primary_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/firecrawl",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.9.0"
                        }
                    },
                    "swarm": { "enabled": false }
                }
            }"#,
        )
        .expect("write primary cfg");

        let dst_cfg = base.join("local_space_config.json");
        fs::write(
            &dst_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/firecrawl",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.8.0"
                        }
                    }
                }
            }"#,
        )
        .expect("write local space cfg");

        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[],
            &[],
            SectionSyncMode::LocalUnshared,
            SectionSyncMode::LocalUnshared,
            &dst_cfg,
        )
        .expect("reconcile local unshared space");

        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&dst_cfg).expect("read dst")).expect("parse");
        let plugins = parsed["plugins"].as_object().expect("plugins");
        assert_eq!(
            plugins["firecrawl"]["installedFrom"]["version"],
            Value::String("1.8.0".to_string()),
            "Local unshared plugin directory must keep its own v1.8.0 receipt"
        );
        assert_eq!(
            plugins["swarm"]["enabled"],
            Value::Bool(false),
            "Built-in non-installedFrom toggle should still seed when missing"
        );

        let _ = remove_tree_no_follow(&base);
    }

    #[test]
    fn sorts_rfc3339_fractional_nanoseconds_and_reconciles_skills_provenance() {
        assert!(
            parse_rfc3339_sort_key("2026-12-11T20:37:32.315063800Z")
                > parse_rfc3339_sort_key("2026-12-11T20:37:32Z")
        );
        assert!(
            parse_rfc3339_sort_key("2026-12-11T20:37:32.5Z")
                > parse_rfc3339_sort_key("2026-12-11T20:37:32.315Z")
        );

        let base =
            std::env::temp_dir().join(format!("cogravity_prov_skills_{}", std::process::id()));
        let _ = remove_tree_no_follow(&base);
        let skills_dir = base.join("shared_skills");
        fs::create_dir_all(skills_dir.join("web-perf")).expect("create web-perf skill dir");

        let primary_cfg = base.join("primary_config.json");
        fs::write(
            &primary_cfg,
            r#"{
                "skills": {
                    "web-perf": {
                        "installProvenance": { "installedAt": "2026-12-11T20:37:32Z" },
                        "installedFrom": {
                            "id": "antigravity-plugins-official/skill/web-perf",
                            "marketplace": "antigravity-plugins-official",
                            "version": "1.0.0"
                        }
                    }
                }
            }"#,
        )
        .expect("write primary cfg");

        let sib_cfg = base.join("sib_config.json");
        fs::write(
            &sib_cfg,
            r#"{
                "skills": {
                    "web-perf": {
                        "installProvenance": { "installedAt": "2026-12-11T20:37:32.315063800Z" },
                        "installedFrom": {
                            "id": "antigravity-plugins-official/skill/web-perf",
                            "marketplace": "antigravity-plugins-official",
                            "version": "1.1.0"
                        }
                    }
                }
            }"#,
        )
        .expect("write sibling cfg with newer fractional timestamp");

        let dst_cfg = base.join("space_config.json");
        fs::write(
            &dst_cfg,
            r#"{
                "skills": {
                    "uninstalled-skill": {
                        "installedFrom": {
                            "id": "antigravity-plugins-official/skill/old",
                            "marketplace": "antigravity-plugins-official",
                            "version": "0.1.0"
                        }
                    },
                    "antigravity-plugins-official/skill/web-perf": {
                        "installDir": "web-perf",
                        "installedFrom": {
                            "id": "antigravity-plugins-official/skill/web-perf",
                            "marketplace": "antigravity-plugins-official",
                            "version": "1.1.0"
                        }
                    }
                }
            }"#,
        )
        .expect("write dst cfg");

        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[],
            &[sib_cfg],
            SectionSyncMode::LocalUnshared,
            SectionSyncMode::SharedDir(&skills_dir),
            &dst_cfg,
        )
        .expect("reconcile skills provenance");

        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&dst_cfg).expect("read dst")).expect("parse");
        let skills = parsed["skills"].as_object().expect("skills object");
        assert!(!skills.contains_key("uninstalled-skill"));
        assert!(
            skills.contains_key("antigravity-plugins-official/skill/web-perf"),
            "qualified skill key with valid installDir on disk must be preserved"
        );
        assert_eq!(
            skills["web-perf"]["installedFrom"]["version"],
            Value::String("1.1.0".to_string())
        );

        let _ = remove_tree_no_follow(&base);
    }

    #[cfg(windows)]
    #[test]
    fn sibling_donor_filter_requires_matching_junction_target() {
        let base =
            std::env::temp_dir().join(format!("cogravity_sib_target_{}", std::process::id()));
        let _ = remove_tree_no_follow(&base);
        let spaces_root = base.join("spaces");
        let host_plugins = base.join("host_plugins");
        let other_plugins = base.join("other_plugins");
        fs::create_dir_all(&host_plugins).expect("create host plugins");
        fs::create_dir_all(&other_plugins).expect("create other plugins");

        let plugins_rel = PathBuf::from(".gemini").join("config").join("plugins");

        // sib-same points to host_plugins
        let same_home = space_paths(&spaces_root, "sib-same").home;
        ensure_junction(&same_home.join(&plugins_rel), &host_plugins).expect("link same");
        let same_cfg = same_home.join(".gemini").join("config").join("config.json");
        fs::create_dir_all(same_cfg.parent().expect("parent")).expect("mkdir same cfg");
        fs::write(&same_cfg, r#"{"plugins":{}}"#).expect("write same cfg");

        // sib-other points to other_plugins (must be excluded)
        let other_home = space_paths(&spaces_root, "sib-other").home;
        ensure_junction(&other_home.join(&plugins_rel), &other_plugins).expect("link other");
        let other_cfg = other_home.join(".gemini").join("config").join("config.json");
        fs::create_dir_all(other_cfg.parent().expect("parent")).expect("mkdir other cfg");
        fs::write(&other_cfg, r#"{"plugins":{}}"#).expect("write other cfg");

        let donors =
            collect_sibling_shared_configs(&spaces_root, "current-space", &plugins_rel, &host_plugins);
        assert_eq!(donors, vec![same_cfg]);

        let _ = remove_tree_no_follow(&base);
    }

    #[test]
    fn transitions_install_dir_across_upgrade_without_losing_space_toggles_or_mcp() {
        let base =
            std::env::temp_dir().join(format!("cogravity_prov_idir_{}", std::process::id()));
        let _ = remove_tree_no_follow(&base);
        let plugins_dir = base.join("shared_plugins");
        let skills_dir = base.join("shared_skills");
        fs::create_dir_all(plugins_dir.join("new-firecrawl")).expect("create new-firecrawl");
        fs::write(
            plugins_dir.join("new-firecrawl").join("plugin.json"),
            r#"{"name":"firecrawl","version":"2.0.0"}"#,
        )
        .expect("write v2.0.0 manifest");
        fs::create_dir_all(skills_dir.join("new-skill-dir")).expect("create new-skill-dir");

        let primary_cfg = base.join("primary_config.json");
        fs::write(
            &primary_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "enabled": true,
                        "installDir": "new-firecrawl",
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/firecrawl",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "2.0.0"
                        },
                        "mcp": { "variables": { "PRIMARY_SECRET": "strip" } }
                    }
                },
                "skills": {
                    "custom-skill": {
                        "installDir": "new-skill-dir",
                        "installProvenance": { "installedAt": "2026-12-11T10:00:00Z" },
                        "installedFrom": {
                            "id": "antigravity-plugins-official/skill/custom",
                            "marketplace": "antigravity-plugins-official",
                            "version": "2.0.0"
                        }
                    }
                }
            }"#,
        )
        .expect("write primary cfg");

        let dst_cfg = base.join("space_config.json");
        fs::write(
            &dst_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "enabled": false,
                        "installDir": "old-firecrawl",
                        "installProvenance": { "installedAt": "2026-12-12T23:59:59.999999999Z" },
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/firecrawl",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.0.0"
                        },
                        "mcp": { "variables": { "SPACE_TOKEN": "preserve-me" } }
                    }
                },
                "skills": {
                    "custom-skill": {
                        "installDir": "old-skill-dir",
                        "installProvenance": { "installedAt": "2026-12-12T23:59:59.999999999Z" },
                        "installedFrom": {
                            "id": "antigravity-plugins-official/skill/custom",
                            "marketplace": "antigravity-plugins-official",
                            "version": "1.0.0"
                        }
                    }
                }
            }"#,
        )
        .expect("write dst cfg with stale old installDir");

        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[],
            &[],
            SectionSyncMode::SharedDir(&plugins_dir),
            SectionSyncMode::SharedDir(&skills_dir),
            &dst_cfg,
        )
        .expect("reconcile installDir transition");

        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&dst_cfg).expect("read dst")).expect("parse");
        let fc = &parsed["plugins"]["firecrawl"];
        assert_eq!(fc["installDir"], Value::String("new-firecrawl".to_string()));
        assert_eq!(
            fc["installedFrom"]["version"],
            Value::String("2.0.0".to_string())
        );
        assert!(
            fc.get("installProvenance").is_none(),
            "stale installProvenance must be dropped on unit provenance update"
        );
        assert_eq!(fc["enabled"], Value::Bool(false));
        assert_eq!(
            fc["mcp"]["variables"]["SPACE_TOKEN"],
            Value::String("preserve-me".to_string())
        );
        assert!(fc["mcp"]["variables"].get("PRIMARY_SECRET").is_none());

        let sk = &parsed["skills"]["custom-skill"];
        assert_eq!(sk["installDir"], Value::String("new-skill-dir".to_string()));
        assert_eq!(
            sk["installedFrom"]["version"],
            Value::String("2.0.0".to_string())
        );

        let _ = remove_tree_no_follow(&base);
    }

    #[test]
    fn preserves_space_provenance_when_shared_target_is_unreadable() {
        let dummy_target = Path::new("host-shared-plugins");
        assert_eq!(
            classify_junction_target_metadata(
                dummy_target,
                Err(std::io::Error::new(ErrorKind::PermissionDenied, "denied")),
            ),
            SectionSyncMode::SharedTargetUnreadable
        );
        assert_eq!(
            classify_junction_target_metadata(
                dummy_target,
                Err(std::io::Error::new(ErrorKind::NotFound, "missing")),
            ),
            SectionSyncMode::SharedTargetMissing
        );

        let base = std::env::temp_dir().join(format!(
            "cogravity_prov_unreadable_{}",
            std::process::id()
        ));
        let _ = remove_tree_no_follow(&base);
        fs::create_dir_all(&base).expect("create temp base");

        let primary_cfg = base.join("primary_config.json");
        fs::write(
            &primary_cfg,
            r#"{
                "plugins": {
                    "firecrawl": {
                        "enabled": true,
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/firecrawl",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "2.0.0"
                        }
                    },
                    "extra-plugin": {
                        "installedFrom": {
                            "id": "antigravity-plugins-partners/plugin/extra",
                            "marketplace": "antigravity-plugins-partners",
                            "version": "1.0.0"
                        }
                    },
                    "swarm": { "enabled": false }
                }
            }"#,
        )
        .expect("write primary cfg");

        let dst_cfg = base.join("space_config.json");
        let original_dst = r#"{
  "plugins": {
    "firecrawl": {
      "enabled": false,
      "installedFrom": {
        "id": "antigravity-plugins-partners/plugin/firecrawl",
        "marketplace": "antigravity-plugins-partners",
        "version": "1.8.0"
      },
      "mcp": {
        "variables": {
          "SPACE_KEY": "keep"
        }
      }
    },
    "space-only": {
      "installedFrom": {
        "id": "antigravity-plugins-partners/plugin/space-only",
        "marketplace": "antigravity-plugins-partners",
        "version": "1.0.0"
      }
    }
  }
}"#;
        fs::write(&dst_cfg, original_dst).expect("write dst cfg");

        reconcile_sanitized_gemini_config_with_sources(
            &primary_cfg,
            &[],
            &[],
            SectionSyncMode::SharedTargetUnreadable,
            SectionSyncMode::SharedTargetUnreadable,
            &dst_cfg,
        )
        .expect("reconcile unreadable target must preserve dst");

        assert_eq!(
            fs::read_to_string(&dst_cfg).expect("read dst"),
            original_dst,
            "SharedTargetUnreadable must leave Space config.json untouched"
        );

        let _ = remove_tree_no_follow(&base);
    }
}
