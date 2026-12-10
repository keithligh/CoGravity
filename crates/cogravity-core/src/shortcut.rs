//! OneDrive-aware Windows Desktop and Start Menu `.lnk` shortcut management.
//!
//! Resolves real Windows Known Folders (`FOLDERID_Desktop`, Start Menu Programs) via
//! `directories::UserDirs` so shortcuts land on OneDrive-backed Desktops reliably.
//! Each shortcut invokes `CoGravity.exe --launch <space-id>` with the Space's badged
//! `.ico`, launching Antigravity 2.0 headlessly and exiting immediately (`0 MB` idle RAM).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use directories::UserDirs;

use crate::{hidden_command, CoGravityError};

fn sanitize_shortcut_label(space_name: &str) -> String {
    let mut cleaned: String = space_name
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                ' '
            } else {
                c
            }
        })
        .collect();

    while cleaned.contains("  ") {
        cleaned = cleaned.replace("  ", " ");
    }
    let trimmed = cleaned.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() {
        "Space".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn shortcut_file_name(space_name: &str) -> String {
    format!("Antigravity ({}).lnk", sanitize_shortcut_label(space_name))
}

/// Resolves the user's real Windows Desktop (via `FOLDERID_Desktop`, supporting OneDrive Backup)
/// and Start Menu Programs folder (`Win + S` searchable).
pub fn shortcut_locations(space_name: &str) -> Vec<PathBuf> {
    let file_name = shortcut_file_name(space_name);
    let mut locations = Vec::new();

    if let Some(user_dirs) = UserDirs::new() {
        if let Some(desktop) = user_dirs.desktop_dir() {
            if desktop.is_dir() {
                locations.push(desktop.join(&file_name));
            }
        }
    }

    if let Ok(appdata) = env::var("APPDATA") {
        let trimmed = appdata.trim();
        if !trimmed.is_empty() {
            let start_menu = PathBuf::from(trimmed)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs");
            if start_menu.is_dir() {
                locations.push(start_menu.join(&file_name));
            }
        }
    }

    locations
}

pub fn has_space_shortcut(space_name: &str) -> bool {
    shortcut_locations(space_name).iter().any(|p| p.is_file())
}

fn ps_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Creates independent Windows `.lnk` shortcuts on the Desktop and in Start Menu.
/// Each shortcut runs `CoGravity.exe --launch <space_id>` with the Space's color-badged `.ico`
/// (falling back to Antigravity 2.0's native binary icon), launching detached at `0 MB` idle RAM.
pub fn create_space_shortcuts(
    space_id: &str,
    space_name: &str,
    cogravity_exe: &Path,
    antigravity_exe: &Path,
    custom_icon_ico: Option<&Path>,
) -> Result<Vec<PathBuf>, CoGravityError> {
    #[cfg(not(windows))]
    {
        let _ = (
            space_id,
            space_name,
            cogravity_exe,
            antigravity_exe,
            custom_icon_ico,
        );
        return Err(CoGravityError::Shortcut(
            "Windows .lnk shortcuts are only supported on Windows.".to_string(),
        ));
    }

    #[cfg(windows)]
    {
        let targets = shortcut_locations(space_name);
        if targets.is_empty() {
            return Err(CoGravityError::Shortcut(
                "Could not locate Windows Desktop or Start Menu folder.".to_string(),
            ));
        }

        let target_exe = crate::strip_verbatim_and_normalize_slashes(cogravity_exe);
        let icon_source = custom_icon_ico
            .filter(|p| p.is_file())
            .unwrap_or(antigravity_exe);
        let icon_loc = format!(
            "{},0",
            crate::strip_verbatim_and_normalize_slashes(icon_source)
        );
        let work_dir = cogravity_exe
            .parent()
            .map(crate::strip_verbatim_and_normalize_slashes)
            .unwrap_or_default();
        let args = format!("--launch {space_id}");
        let safe_name = sanitize_shortcut_label(space_name);
        let desc = format!("Launch Antigravity 2.0 in CoGravity Space: {safe_name}");

        let mut created = Vec::new();
        for link_path in targets {
            let link_str = crate::strip_verbatim_and_normalize_slashes(&link_path);
            let script = format!(
                "$ErrorActionPreference = 'Stop'; \
                 $ws = New-Object -ComObject WScript.Shell; \
                 $s = $ws.CreateShortcut({link}); \
                 $s.TargetPath = {exe}; \
                 $s.Arguments = {args}; \
                 $s.IconLocation = {icon}; \
                 $s.WorkingDirectory = {wd}; \
                 $s.Description = {desc}; \
                 $s.Save()",
                link = ps_single_quote(&link_str),
                exe = ps_single_quote(&target_exe),
                args = ps_single_quote(&args),
                icon = ps_single_quote(&icon_loc),
                wd = ps_single_quote(&work_dir),
                desc = ps_single_quote(&desc),
            );

            let powershell = crate::resolve_windows_powershell_path()?;
            let out = hidden_command(&powershell)
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .output()
                .map_err(|e| {
                    CoGravityError::Shortcut(format!("Failed to invoke PowerShell for shortcut: {e}"))
                })?;

            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(CoGravityError::Shortcut(if stderr.is_empty() {
                    format!("Could not create shortcut at {}", link_path.display())
                } else {
                    stderr
                }));
            }

            if link_path.is_file() {
                created.push(link_path);
            }
        }

        if created.is_empty() {
            return Err(CoGravityError::Shortcut(
                "Shortcut command completed but no .lnk file was written.".to_string(),
            ));
        }

        Ok(created)
    }
}

pub fn remove_space_shortcuts(space_name: &str) {
    for path in shortcut_locations(space_name) {
        if path.is_file() {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_shortcut_names_and_escapes_powershell_quotes() {
        assert_eq!(
            shortcut_file_name("Account 2: Mobile / App?"),
            "Antigravity (Account 2 Mobile App).lnk"
        );
        assert_eq!(shortcut_file_name("  ...  "), "Antigravity (Space).lnk");
        assert_eq!(
            ps_single_quote(r"C:\Users\O'Brien\OneDrive\Desktop\Antigravity (Work).lnk"),
            r"'C:\Users\O''Brien\OneDrive\Desktop\Antigravity (Work).lnk'"
        );
    }
}
