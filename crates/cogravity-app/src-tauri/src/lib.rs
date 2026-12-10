//! Tauri v2 desktop backend and zero-RAM headless shortcut entrypoint for **CoGravity**.
//!
//! - When invoked as `CoGravity.exe --launch <space-id>` from a Desktop or Start Menu
//!   shortcut, spawns the isolated Antigravity 2.0 Space detached and returns immediately
//!   before initializing Tauri or WebView2 (`0 MB` idle RAM).
//! - When opened interactively, creates the `"main"` window inside `.setup(...)` from
//!   `tauri.conf.json` (`"create": false`) and attaches `.data_directory(<portable_dir>\WebView2)`
//!   in Portable Mode so `%LOCALAPPDATA%\dev.cogravity.app` stays untouched and child
//!   processes never inherit `WEBVIEW2_USER_DATA_FOLDER`.

use std::path::PathBuf;

use cogravity_core::{
    accept_current_terms, all_themes, create_space_shortcuts, detect_main_account,
    detect_space_account, focus_process_window, focus_space_window, generate_space_icon,
    has_accepted_current_terms,
    has_space_shortcut, launch_space_detached, load_settings, normalize_ui_language,
    open_creator_linkedin_url, open_directory_in_explorer, open_official_github_url, portable_dir,
    record_headless_launch_error, remove_space, remove_space_sandbox, remove_space_shortcuts,
    repair_stopped_space, reset_space_account as core_reset_space_account, resolve_antigravity_exe,
    resolve_theme, save_settings, scan_antigravity_processes, scan_running_spaces, space_paths,
    stop_space_by_id, sync_stopped_space_shared_skills, take_headless_launch_error,
    terminate_orphan_space_helpers, update_space, validate_space_id, AppSettings, DetectedAccount,
    LiveSpaceMetrics, SpaceConfig, SpaceThemePreset, CURRENT_TERMS_VERSION,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MainAccountView {
    email: Option<String>,
    signed_in: bool,
    running: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SpaceView {
    id: String,
    name: String,
    theme_id: String,
    badge_color: String,
    hub_surface_color: String,
    share_skills_and_plugins: bool,
    has_desktop_shortcut: bool,
    shortcut_name: String,
    running: bool,
    pid: Option<u32>,
    ram_mb: Option<u64>,
    process_count: Option<usize>,
    account: DetectedAccount,
    duplicate_account_of: Option<String>,
    sandbox_path: String,
}

const TERMS_REQUIRED_ERR: &str =
    "Please review and accept the CoGravity Terms of Use & Legal Disclaimer before creating or launching Spaces.";

fn ensure_terms_accepted(settings: &AppSettings) -> Result<(), String> {
    if has_accepted_current_terms(settings) {
        Ok(())
    } else {
        Err(TERMS_REQUIRED_ERR.to_string())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DashboardState {
    app_version: String,
    portable_mode: bool,
    ui_language: String,
    terms_accepted: bool,
    terms_version: u32,
    antigravity_found: bool,
    antigravity_path: Option<String>,
    spaces_root: String,
    main_account: MainAccountView,
    themes: Vec<SpaceThemePreset>,
    spaces: Vec<SpaceView>,
    last_launch_error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSpaceInput {
    name: String,
    theme_id: String,
    share_skills_and_plugins: bool,
    create_shortcut: bool,
    launch_now: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSpaceInput {
    id: String,
    name: String,
    theme_id: String,
    share_skills_and_plugins: bool,
    create_shortcut: bool,
}

fn resolve_duplicate_label(
    email: Option<&str>,
    main_email: Option<&str>,
    seen_space_emails: &[(String, String)],
) -> Option<String> {
    let needle = email?.trim();
    if needle.is_empty() {
        return None;
    }
    if main_email
        .map(str::trim)
        .is_some_and(|primary| !primary.is_empty() && primary.eq_ignore_ascii_case(needle))
    {
        return Some("Primary Antigravity 2.0".to_string());
    }
    seen_space_emails
        .iter()
        .find(|(seen_email, _)| seen_email.eq_ignore_ascii_case(needle))
        .map(|(_, seen_name)| seen_name.clone())
}

fn build_space_view_with_account(
    settings: &AppSettings,
    space: &SpaceConfig,
    live: Option<LiveSpaceMetrics>,
    account: DetectedAccount,
    duplicate_account_of: Option<String>,
) -> SpaceView {
    let theme = resolve_theme(&space.theme_id);
    let paths = space_paths(&settings.spaces_root, &space.id);
    let shortcut_present = has_space_shortcut(&space.name);

    SpaceView {
        id: space.id.clone(),
        name: space.name.clone(),
        theme_id: theme.id,
        badge_color: theme.badge_color,
        hub_surface_color: theme.hub_surface_color,
        share_skills_and_plugins: space.share_skills_and_plugins,
        has_desktop_shortcut: shortcut_present,
        shortcut_name: cogravity_core::shortcut_file_name(&space.name),
        running: live.is_some(),
        pid: live.map(|m| m.root_pid),
        ram_mb: live.map(|m| m.ram_mb),
        process_count: live.map(|m| m.process_count),
        account,
        duplicate_account_of,
        sandbox_path: paths.root.to_string_lossy().to_string(),
    }
}

fn build_single_space_view(
    settings: &AppSettings,
    space: &SpaceConfig,
    live: Option<LiveSpaceMetrics>,
) -> SpaceView {
    let main_email = detect_main_account().email;
    let mut prior_emails: Vec<(String, String)> = Vec::new();
    for other in &settings.spaces {
        if other.id == space.id {
            break;
        }
        let other_paths = space_paths(&settings.spaces_root, &other.id);
        let other_acct = detect_space_account(&other_paths.root);
        if let Some(email) = other_acct.email.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            prior_emails.push((email.to_string(), other.name.clone()));
        }
    }

    let paths = space_paths(&settings.spaces_root, &space.id);
    let account = detect_space_account(&paths.root);
    let dup = resolve_duplicate_label(account.email.as_deref(), main_email.as_deref(), &prior_emails);
    build_space_view_with_account(settings, space, live, account, dup)
}

fn build_dashboard_state(settings: &AppSettings) -> DashboardState {
    let resolved_exe = resolve_antigravity_exe(settings.antigravity_exe.as_deref()).ok();
    let scan =
        scan_antigravity_processes(&settings.spaces_root, &settings.spaces, resolved_exe.as_deref());
    let main_detected = detect_main_account();
    let main_email = main_detected.email.clone();

    let mut seen_space_emails: Vec<(String, String)> = Vec::new();
    let mut spaces = Vec::with_capacity(settings.spaces.len());

    for space in &settings.spaces {
        let paths = space_paths(&settings.spaces_root, &space.id);
        let account = detect_space_account(&paths.root);
        let dup =
            resolve_duplicate_label(account.email.as_deref(), main_email.as_deref(), &seen_space_emails);

        if let Some(email) = account.email.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            seen_space_emails.push((email.to_string(), space.name.clone()));
        }

        let live = scan.spaces.get(&space.id).copied();
        spaces.push(build_space_view_with_account(settings, space, live, account, dup));
    }

    DashboardState {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        portable_mode: portable_dir().is_some(),
        ui_language: normalize_ui_language(&settings.ui_language).to_string(),
        terms_accepted: has_accepted_current_terms(settings),
        terms_version: CURRENT_TERMS_VERSION,
        antigravity_found: resolved_exe.is_some(),
        antigravity_path: resolved_exe.map(|p| p.to_string_lossy().to_string()),
        spaces_root: settings.spaces_root.to_string_lossy().to_string(),
        main_account: MainAccountView {
            email: main_detected.email,
            signed_in: main_detected.signed_in,
            running: scan.main_running,
        },
        themes: all_themes(),
        spaces,
        last_launch_error: take_headless_launch_error(),
    }
}

fn sync_shortcut_for_space(
    settings: &AppSettings,
    space: &SpaceConfig,
    enabled: bool,
) -> Result<bool, String> {
    if !enabled {
        remove_space_shortcuts(&space.name);
        return Ok(false);
    }

    let cogravity_exe = std::env::current_exe()
        .map_err(|e| format!("Could not resolve CoGravity executable path: {e}"))?;
    let antigravity_exe = resolve_antigravity_exe(settings.antigravity_exe.as_deref())
        .map_err(|e| e.to_string())?;
    let paths = space_paths(&settings.spaces_root, &space.id);
    let theme = resolve_theme(&space.theme_id);
    let custom_ico = generate_space_icon(
        &paths.root,
        &theme.id,
        &theme.badge_color,
        &antigravity_exe,
    )
    .ok();

    create_space_shortcuts(
        &space.id,
        &space.name,
        &cogravity_exe,
        &antigravity_exe,
        custom_ico.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    Ok(true)
}

async fn run_blocking<T, F>(task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|e| format!("Background task error: {e}"))?
}

#[tauri::command]
async fn get_dashboard_state() -> Result<DashboardState, String> {
    run_blocking(|| {
        let settings = load_settings().map_err(|e| e.to_string())?;
        Ok(build_dashboard_state(&settings))
    })
    .await
}

#[tauri::command]
async fn create_space(input: CreateSpaceInput) -> Result<SpaceView, String> {
    run_blocking(move || {
        let mut settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        // Validate Antigravity 2.0 binary before persisting if shortcut or immediate launch is requested.
        if input.create_shortcut || input.launch_now {
            resolve_antigravity_exe(settings.antigravity_exe.as_deref())
                .map_err(|e| e.to_string())?;
        }

        let space = cogravity_core::create_space(
            &mut settings,
            input.name,
            input.theme_id,
            input.share_skills_and_plugins,
            input.create_shortcut,
        )
        .map_err(|e| e.to_string())?;

        if input.create_shortcut {
            if let Err(err) = sync_shortcut_for_space(&settings, &space, true) {
                if let Some(saved) = settings.spaces.iter_mut().find(|s| s.id == space.id) {
                    saved.has_desktop_shortcut = false;
                }
                let _ = save_settings(&settings);
                return Err(format!(
                    "Space '{}' was created, but shortcut creation failed: {err}",
                    space.name
                ));
            }
        }

        if input.launch_now {
            launch_space_detached(&mut settings, &space.id).map_err(|e| {
                format!(
                    "Space '{}' was created, but launching Antigravity 2.0 failed: {e}",
                    space.name
                )
            })?;
        }

        let live = scan_running_spaces(&settings.spaces_root, &settings.spaces);
        Ok(build_single_space_view(
            &settings,
            &space,
            live.get(&space.id).copied(),
        ))
    })
    .await
}

#[tauri::command]
async fn update_space_config(input: UpdateSpaceInput) -> Result<SpaceView, String> {
    run_blocking(move || {
        let mut settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        if input.create_shortcut {
            resolve_antigravity_exe(settings.antigravity_exe.as_deref())
                .map_err(|e| e.to_string())?;
        }
        let (previous_name, updated) = update_space(
            &mut settings,
            &input.id,
            input.name,
            input.theme_id,
            input.share_skills_and_plugins,
            input.create_shortcut,
        )
        .map_err(|e| e.to_string())?;

        let live = scan_running_spaces(&settings.spaces_root, &settings.spaces);
        if !live.contains_key(&updated.id) {
            sync_stopped_space_shared_skills(
                &settings.spaces_root,
                &updated.id,
                updated.share_skills_and_plugins,
            )
            .map_err(|e| e.to_string())?;
        }

        let old_shortcut_file = cogravity_core::shortcut_file_name(&previous_name);
        let new_shortcut_file = cogravity_core::shortcut_file_name(&updated.name);
        let shortcut_renamed = !old_shortcut_file.eq_ignore_ascii_case(&new_shortcut_file);

        let shortcut_res = sync_shortcut_for_space(&settings, &updated, input.create_shortcut);
        if shortcut_renamed {
            remove_space_shortcuts(&previous_name);
        }
        if let Err(err) = shortcut_res {
            let actual_shortcut = has_space_shortcut(&updated.name);
            if let Some(saved) = settings.spaces.iter_mut().find(|s| s.id == updated.id) {
                saved.has_desktop_shortcut = actual_shortcut;
            }
            let _ = save_settings(&settings);
            return Err(format!(
                "Space '{}' was updated, but shortcut sync failed: {err}",
                updated.name
            ));
        }

        Ok(build_single_space_view(
            &settings,
            &updated,
            live.get(&updated.id).copied(),
        ))
    })
    .await
}

#[tauri::command]
async fn launch_space(id: String) -> Result<u32, String> {
    run_blocking(move || {
        let mut settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        launch_space_detached(&mut settings, &id).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn focus_space(id: String) -> Result<(), String> {
    run_blocking(move || {
        let settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        let space = settings
            .spaces
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| format!("Space '{id}' was not found."))?;
        let live = scan_running_spaces(&settings.spaces_root, &settings.spaces);
        let metrics = live
            .get(&space.id)
            .ok_or_else(|| "This Space is not currently running.".to_string())?;
        if focus_space_window(&settings.spaces_root, &space.id)
            || focus_process_window(metrics.root_pid)
        {
            Ok(())
        } else {
            Err("Could not bring the Antigravity 2.0 window to the front.".to_string())
        }
    })
    .await
}

#[tauri::command]
async fn stop_space(id: String) -> Result<(), String> {
    run_blocking(move || {
        let settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        let space = settings
            .spaces
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| format!("Space '{id}' was not found."))?;
        stop_space_by_id(&settings.spaces_root, &space.id).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn toggle_space_shortcut(id: String, enabled: bool) -> Result<bool, String> {
    run_blocking(move || {
        let mut settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        let space = settings
            .spaces
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| format!("Space '{id}' was not found."))?;

        let state = sync_shortcut_for_space(&settings, &space, enabled)?;
        if let Some(target) = settings.spaces.iter_mut().find(|s| s.id == id) {
            target.has_desktop_shortcut = state;
        }
        save_settings(&settings).map_err(|e| e.to_string())?;
        Ok(state)
    })
    .await
}

#[tauri::command]
async fn repair_space(id: String) -> Result<u64, String> {
    run_blocking(move || {
        let settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        let space = settings
            .spaces
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| format!("Space '{id}' was not found."))?;
        let live = scan_running_spaces(&settings.spaces_root, &settings.spaces);
        if live.contains_key(&space.id) {
            return Err(
                "Close this Space's Antigravity 2.0 window first before repairing.".to_string(),
            );
        }
        terminate_orphan_space_helpers(&settings.spaces_root, &space.id);
        repair_stopped_space(&settings.spaces_root, &space.id).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn reset_space_account(id: String) -> Result<SpaceView, String> {
    run_blocking(move || {
        let settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        let live = scan_running_spaces(&settings.spaces_root, &settings.spaces);
        if live.contains_key(&id) {
            return Err(
                "Close this Space's Antigravity 2.0 window first before switching its Google account."
                    .to_string(),
            );
        }
        let space = settings
            .spaces
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| format!("Space '{id}' was not found."))?;

        terminate_orphan_space_helpers(&settings.spaces_root, &space.id);
        core_reset_space_account(&settings.spaces_root, &space.id).map_err(|e| e.to_string())?;
        Ok(build_single_space_view(&settings, &space, None))
    })
    .await
}

#[tauri::command]
async fn delete_space(id: String) -> Result<(), String> {
    run_blocking(move || {
        let mut settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        let live = scan_running_spaces(&settings.spaces_root, &settings.spaces);
        if live.contains_key(&id) {
            return Err("Close this Space's Antigravity 2.0 window before deleting it.".to_string());
        }
        let space = settings
            .spaces
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| format!("Space '{id}' was not found."))?;

        remove_space_shortcuts(&space.name);
        terminate_orphan_space_helpers(&settings.spaces_root, &space.id);
        remove_space_sandbox(&settings.spaces_root, &space.id).map_err(|e| e.to_string())?;
        remove_space(&mut settings, &space.id).map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

#[tauri::command]
async fn set_antigravity_path(path: Option<String>) -> Result<DashboardState, String> {
    run_blocking(move || {
        let mut settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        let cleaned = path
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if let Some(ref custom) = cleaned {
            resolve_antigravity_exe(Some(custom.as_path())).map_err(|e| e.to_string())?;
        }
        settings.antigravity_exe = cleaned;
        save_settings(&settings).map_err(|e| e.to_string())?;
        Ok(build_dashboard_state(&settings))
    })
    .await
}

#[tauri::command]
async fn set_ui_language(language: String) -> Result<String, String> {
    run_blocking(move || {
        let mut settings = load_settings().map_err(|e| e.to_string())?;
        let normalized = normalize_ui_language(&language).to_string();
        settings.ui_language = normalized.clone();
        save_settings(&settings).map_err(|e| e.to_string())?;
        Ok(normalized)
    })
    .await
}

#[tauri::command]
async fn accept_terms() -> Result<DashboardState, String> {
    run_blocking(|| {
        let mut settings = load_settings().map_err(|e| e.to_string())?;
        accept_current_terms(&mut settings).map_err(|e| e.to_string())?;
        Ok(build_dashboard_state(&settings))
    })
    .await
}

#[tauri::command]
async fn open_creator_linkedin() -> Result<(), String> {
    run_blocking(|| open_creator_linkedin_url().map_err(|e| e.to_string())).await
}

#[tauri::command]
async fn open_official_github() -> Result<(), String> {
    run_blocking(|| open_official_github_url().map_err(|e| e.to_string())).await
}

#[tauri::command]
async fn open_managed_folder(space_id: Option<String>) -> Result<(), String> {
    run_blocking(move || {
        let settings = load_settings().map_err(|e| e.to_string())?;
        ensure_terms_accepted(&settings)?;
        let target_dir = match space_id {
            None => settings.spaces_root.clone(),
            Some(id) => {
                validate_space_id(&id).map_err(|e| e.to_string())?;
                let space = settings
                    .spaces
                    .iter()
                    .find(|s| s.id == id)
                    .ok_or_else(|| format!("Space '{id}' was not found."))?;
                space_paths(&settings.spaces_root, &space.id).root
            }
        };
        std::fs::create_dir_all(&target_dir).map_err(|e| e.to_string())?;
        open_directory_in_explorer(&target_dir).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
fn exit_app(app: tauri::AppHandle) {
    app.exit(0);
}

fn parse_headless_launch_arg() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--launch" {
            if let Some(space_id) = args.next() {
                let trimmed = space_id.trim().to_string();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        } else if let Some(rest) = arg.strip_prefix("--launch=") {
            let trimmed = rest.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

pub fn run() {
    // Headless Desktop/Start Menu shortcut fast-path:
    // On success, launches the isolated Antigravity 2.0 Space detached and exits immediately (0 MB idle RAM).
    // On failure, records the error and falls through to open the GUI so the user sees it immediately.
    if let Some(space_id) = parse_headless_launch_arg() {
        match load_settings() {
            Ok(mut settings) => {
                if !has_accepted_current_terms(&settings) {
                    record_headless_launch_error(TERMS_REQUIRED_ERR);
                } else {
                    match launch_space_detached(&mut settings, &space_id) {
                        Ok(_) => return,
                        Err(err) => {
                            record_headless_launch_error(&format!(
                                "Could not launch Space '{space_id}' from shortcut: {err}"
                            ));
                        }
                    }
                }
            }
            Err(err) => {
                record_headless_launch_error(&format!(
                    "Could not load CoGravity spaces for shortcut '{space_id}': {err}"
                ));
            }
        }
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // Create the main window from tauri.conf.json (where `"create": false` defers auto-creation)
            // so Portable Mode attaches `.data_directory(<portable_dir>\WebView2)` directly to Tauri's
            // WebView2 context — preventing `%LOCALAPPDATA%\dev.cogravity.app` creation and avoiding
            // process-wide `WEBVIEW2_USER_DATA_FOLDER` leakage into detached `Antigravity.exe` children.
            let window_config = app
                .config()
                .app
                .windows
                .iter()
                .find(|w| w.label == "main")
                .ok_or("Missing 'main' window configuration in tauri.conf.json")?;
            let mut builder =
                tauri::WebviewWindowBuilder::from_config(app.handle(), window_config)?;
            if let Some(p_dir) = portable_dir() {
                builder = builder.data_directory(p_dir.join("WebView2"));
            }
            builder.build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_dashboard_state,
            create_space,
            update_space_config,
            launch_space,
            focus_space,
            stop_space,
            toggle_space_shortcut,
            repair_space,
            reset_space_account,
            delete_space,
            set_antigravity_path,
            set_ui_language,
            accept_terms,
            open_creator_linkedin,
            open_official_github,
            open_managed_folder,
            exit_app,
        ])
        .run(tauri::generate_context!())
        .expect("Failed to start CoGravity");
}
