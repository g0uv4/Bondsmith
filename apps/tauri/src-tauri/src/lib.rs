//! Bondsmiths Tauri 2 — Rust owns state, bridge, scan, install, tray, window.
//! WebView paints the floating island UI.
mod bridge;
mod install;
mod scan;
mod state;
mod usage;
mod window_geom;

use bondsmiths_protocol::{AppSnapshot, DecisionKind, Source};
use install::{ApplyResult, DetectResult, PreviewResult};
use parking_lot::Mutex;
use scan::{discover_all, to_envelopes};
use serde::{Deserialize, Serialize};
use state::AppState;
use std::collections::HashSet;
use std::fs;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, State, WebviewWindow, WindowEvent,
};

const COLLAPSED_W: f64 = 360.0;
const COLLAPSED_H: f64 = 52.0;
const EXPANDED_DEFAULT_W: f64 = 440.0;
const EXPANDED_DEFAULT_H: f64 = 520.0;
const MIN_EXPANDED_W: f64 = 320.0;
const MIN_EXPANDED_H: f64 = 280.0;

struct Shared(Arc<AppState>);

struct UiFlags {
    expanded: Mutex<bool>,
    resizing: Mutex<bool>,
    programmatic_geometry: Mutex<bool>,
    work_area: Mutex<(f64, f64, f64, f64)>,
    scale_factor: Mutex<f64>,
    expanded_w: Mutex<f64>,
    expanded_h: Mutex<f64>,
    /// Last known logical position (None = never set → top-center once).
    position: Mutex<Option<(f64, f64)>>,
    /// UI theme preference: system | dark | light (persisted in window.json).
    theme: Mutex<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WindowPrefs {
    width: f64,
    height: f64,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    v: u32,
    /// system | dark | light — default system (follow OS).
    #[serde(default = "default_theme_pref")]
    theme: String,
}

fn default_theme_pref() -> String {
    "system".to_string()
}

fn normalize_theme_pref(raw: &str) -> String {
    match raw {
        "dark" | "light" | "system" => raw.to_string(),
        _ => default_theme_pref(),
    }
}

fn window_prefs_path() -> std::path::PathBuf {
    install::bondsmiths_data_dir().join("window.json")
}

fn load_window_prefs() -> WindowPrefs {
    let path = window_prefs_path();
    if let Ok(txt) = fs::read_to_string(&path) {
        if let Ok(p) = serde_json::from_str::<WindowPrefs>(&txt) {
            // Sanitize NaN / absurd values that break Win32 set_size.
            let (width, height) = window_geom::sanitize_pref_size(
                p.width,
                p.height,
                MIN_EXPANDED_W,
                MIN_EXPANDED_H,
                EXPANDED_DEFAULT_W,
                EXPANDED_DEFAULT_H,
            );
            let x = p.x.filter(|v| v.is_finite());
            let y = p.y.filter(|v| v.is_finite());
            return WindowPrefs {
                width,
                height,
                x,
                y,
                v: p.v.max(1),
                theme: normalize_theme_pref(&p.theme),
            };
        }
    }
    WindowPrefs {
        width: EXPANDED_DEFAULT_W,
        height: EXPANDED_DEFAULT_H,
        x: None,
        y: None,
        v: 1,
        theme: default_theme_pref(),
    }
}

fn save_window_prefs_full(flags: &UiFlags) {
    let dir = install::bondsmiths_data_dir();
    let _ = fs::create_dir_all(&dir);
    let position = *flags.position.lock();
    let theme = flags.theme.lock().clone();
    let body = WindowPrefs {
        width: *flags.expanded_w.lock(),
        height: *flags.expanded_h.lock(),
        x: position.map(|(x, _)| x),
        y: position.map(|(_, y)| y),
        v: 2,
        theme: normalize_theme_pref(&theme),
    };
    if let Ok(s) = serde_json::to_string_pretty(&body) {
        let _ = fs::write(window_prefs_path(), format!("{s}\n"));
    }
}

fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

/// Work area in logical pixels: (x, y, width, height).
fn work_area_logical(flags: &UiFlags) -> (f64, f64, f64, f64) {
    *flags.work_area.lock()
}

fn refresh_display_cache(app: &AppHandle, flags: &UiFlags) {
    if let Ok(Some(m)) = app.primary_monitor() {
        let scale = m.scale_factor();
        let size = m.size();
        let pos = m.position();
        *flags.scale_factor.lock() = scale;
        *flags.work_area.lock() = (
            pos.x as f64 / scale,
            pos.y as f64 / scale,
            size.width as f64 / scale,
            size.height as f64 / scale,
        );
    }
}

fn clamp_expanded(flags: &UiFlags, w: f64, h: f64) -> (f64, f64) {
    let (_, _, aw, ah) = work_area_logical(flags);
    window_geom::clamp_expanded_size(w, h, aw, ah, MIN_EXPANDED_W, MIN_EXPANDED_H)
}

fn clamp_position(flags: &UiFlags, x: f64, y: f64, w: f64, h: f64) -> (f64, f64) {
    let (ax, ay, aw, ah) = work_area_logical(flags);
    window_geom::clamp_position_in_work(x, y, w, h, ax, ay, aw, ah)
}

fn remember_position_from_physical(flags: &UiFlags, x: i32, y: i32) {
    let scale = *flags.scale_factor.lock();
    *flags.position.lock() = Some((x as f64 / scale, y as f64 / scale));
}

fn apply_size_at_position(app: &AppHandle, flags: &Arc<UiFlags>, w: f64, h: f64, expanded: bool) {
    // Prefer the last user-moved position, then top-center. Do not query HWND
    // position here: this function can be called by worker-backed commands.
    let (x, y) = flags
        .position
        .lock()
        .unwrap_or_else(|| default_top_center(flags, w, h));
    let (x, y) = clamp_position(flags, x, y, w, h);
    *flags.position.lock() = Some((x, y));
    set_bounds_main(app, Arc::clone(flags), x, y, w, h, expanded, true);
}

fn default_top_center(flags: &UiFlags, w: f64, _h: f64) -> (f64, f64) {
    let (ax, ay, aw, _) = work_area_logical(flags);
    (ax + ((aw - w) / 2.0).max(0.0), ay + 6.0)
}

/// Window geometry must run as one transaction on the UI thread on Windows.
fn set_bounds_main(
    app: &AppHandle,
    flags: Arc<UiFlags>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    expanded: bool,
    always_on_top: bool,
) {
    {
        let mut active = flags.programmatic_geometry.lock();
        if *active {
            return;
        }
        *active = true;
    }
    let app_c = app.clone();
    let flags_for_main = Arc::clone(&flags);
    let result = app.run_on_main_thread(move || {
        if let Some(win) = main_window(&app_c) {
            // Remove the old collapsed constraints before any size change.
            let _ = win.set_max_size(None::<LogicalSize<f64>>);
            let _ = win.set_min_size(Some(LogicalSize::new(200.0, 40.0)));
            let _ = win.set_resizable(true);
            let _ = win.set_size(LogicalSize::new(w, h));
            let _ = win.set_position(LogicalPosition::new(x, y));
            if expanded {
                let _ = win.set_min_size(Some(LogicalSize::new(MIN_EXPANDED_W, MIN_EXPANDED_H)));
            } else {
                let _ = win.set_min_size(Some(LogicalSize::new(COLLAPSED_W, COLLAPSED_H)));
                let _ = win.set_resizable(false);
            }
            if always_on_top {
                let _ = win.set_always_on_top(true);
            }
            let _ = win.set_ignore_cursor_events(false);
            let _ = win.show();
        }
        *flags_for_main.programmatic_geometry.lock() = false;
    });
    if result.is_err() {
        *flags.programmatic_geometry.lock() = false;
    }
}

fn place_initial(app: &AppHandle, flags: Arc<UiFlags>) {
    let w = COLLAPSED_W;
    let h = COLLAPSED_H;
    let (x, y) = match *flags.position.lock() {
        Some(position) => clamp_position(&flags, position.0, position.1, w, h),
        None => default_top_center(&flags, w, h),
    };
    *flags.position.lock() = Some((x, y));
    set_bounds_main(app, flags, x, y, w, h, false, true);
}

fn expand_window(app: &AppHandle, flags: Arc<UiFlags>) {
    let saved_w = *flags.expanded_w.lock();
    let saved_h = *flags.expanded_h.lock();
    let (w, h) = clamp_expanded(&flags, saved_w, saved_h);
    *flags.expanded_w.lock() = w;
    *flags.expanded_h.lock() = h;
    *flags.expanded.lock() = true;
    apply_size_at_position(app, &flags, w, h, true);
    save_window_prefs_full(&flags);
    let _ = app.emit("expanded://update", true);
}

fn collapse_window(app: &AppHandle, flags: Arc<UiFlags>) {
    *flags.expanded.lock() = false;
    apply_size_at_position(app, &flags, COLLAPSED_W, COLLAPSED_H, false);
    save_window_prefs_full(&flags);
    let _ = app.emit("expanded://update", false);
}

fn reset_position(app: &AppHandle, flags: Arc<UiFlags>) {
    let w = if *flags.expanded.lock() {
        *flags.expanded_w.lock()
    } else {
        COLLAPSED_W
    };
    let h = if *flags.expanded.lock() {
        *flags.expanded_h.lock()
    } else {
        COLLAPSED_H
    };
    let (x, y) = default_top_center(&flags, w, h);
    *flags.position.lock() = Some((x, y));
    apply_size_at_position(app, &flags, w, h, *flags.expanded.lock());
    save_window_prefs_full(&flags);
}

#[tauri::command]
fn get_snapshot(state: State<'_, Shared>) -> AppSnapshot {
    state.0.snapshot()
}

#[tauri::command]
fn submit_decision(state: State<'_, Shared>, id: String, decision: String) -> bool {
    let kind = if decision == "deny" {
        DecisionKind::Deny
    } else {
        DecisionKind::Allow
    };
    state.0.submit_decision(&id, kind)
}

#[tauri::command]
fn inject_permission(state: State<'_, Shared>, source: String) -> AppSnapshot {
    let src = match source.as_str() {
        "codex" => Source::Codex,
        "grok" => Source::Grok,
        _ => Source::Claude,
    };
    state.0.inject_debug_permission(src)
}

#[tauri::command]
fn detect_agents() -> DetectResult {
    install::detect_all()
}

#[tauri::command]
fn preview_install(agent: String) -> PreviewResult {
    install::preview(&agent)
}

#[tauri::command]
fn apply_install(agent: String) -> ApplyResult {
    install::apply(&agent)
}

#[tauri::command]
fn get_expanded(flags: State<'_, Arc<UiFlags>>) -> bool {
    *flags.expanded.lock()
}

#[tauri::command]
async fn set_expanded(
    app: AppHandle,
    flags: State<'_, Arc<UiFlags>>,
    expanded: bool,
) -> Result<bool, String> {
    if expanded {
        expand_window(&app, Arc::clone(flags.inner()));
    } else {
        collapse_window(&app, Arc::clone(flags.inner()));
    }
    Ok(expanded)
}

#[tauri::command]
async fn get_window_size(
    app: AppHandle,
    flags: State<'_, Arc<UiFlags>>,
) -> Result<(f64, f64), String> {
    if let Some(win) = main_window(&app) {
        if let Ok(size) = win.inner_size() {
            let scale = *flags.scale_factor.lock();
            return Ok((size.width as f64 / scale, size.height as f64 / scale));
        }
    }
    Ok((COLLAPSED_W, COLLAPSED_H))
}

#[tauri::command]
async fn resize_to(
    app: AppHandle,
    flags: State<'_, Arc<UiFlags>>,
    width: f64,
    height: f64,
) -> Result<(f64, f64), String> {
    if !*flags.expanded.lock() {
        return get_window_size(app, flags).await;
    }
    let (w, h) = clamp_expanded(flags.inner(), width, height);
    *flags.expanded_w.lock() = w;
    *flags.expanded_h.lock() = h;
    apply_size_at_position(&app, flags.inner(), w, h, true);
    Ok((w, h))
}

#[tauri::command]
fn set_resizing(flags: State<'_, Arc<UiFlags>>, active: bool) -> bool {
    *flags.resizing.lock() = active;
    if !active {
        save_window_prefs_full(&flags);
    }
    active
}

#[tauri::command]
fn set_ignore_cursor(app: AppHandle, ignore: bool) {
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = main_window(&app_c) {
            let _ = win.set_ignore_cursor_events(ignore);
        }
    });
}

#[tauri::command]
fn mark_onboarded() {
    install::mark_onboarded();
}

#[tauri::command]
fn needs_onboarding() -> bool {
    install::needs_onboarding_flag()
}

#[tauri::command]
fn get_theme_pref(flags: State<'_, Arc<UiFlags>>) -> String {
    flags.theme.lock().clone()
}

#[tauri::command]
fn get_usage_snapshot() -> usage::UsageSnapshot {
    usage::get_usage_snapshot()
}

#[tauri::command]
fn set_theme_pref(flags: State<'_, Arc<UiFlags>>, theme: String) -> String {
    let next = normalize_theme_pref(&theme);
    *flags.theme.lock() = next.clone();
    save_window_prefs_full(&flags);
    next
}

#[tauri::command]
async fn reset_window_position(
    app: AppHandle,
    flags: State<'_, Arc<UiFlags>>,
) -> Result<(), String> {
    reset_position(&app, Arc::clone(flags.inner()));
    Ok(())
}

fn start_scan_loop(app: AppHandle, state: Arc<AppState>) {
    thread::spawn(move || loop {
        let found = discover_all();
        for env in to_envelopes(&found) {
            state.apply(env);
        }
        for source in [Source::Claude, Source::Codex, Source::Grok] {
            let visible: HashSet<String> = found
                .iter()
                .filter(|session| session.source == source)
                .map(|session| session.session_id.clone())
                .collect();
            state.reconcile_source(source, &visible);
        }
        let snapshot = state.snapshot();
        let _ = app.emit("sessions://update", &snapshot);

        thread::sleep(Duration::from_secs(5));
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let state = Arc::new(AppState::new());
    let state_for_setup = Arc::clone(&state);
    let prefs = load_window_prefs();
    let flags = Arc::new(UiFlags {
        expanded: Mutex::new(false),
        resizing: Mutex::new(false),
        programmatic_geometry: Mutex::new(false),
        work_area: Mutex::new((0.0, 0.0, 1920.0, 1080.0)),
        scale_factor: Mutex::new(1.0),
        expanded_w: Mutex::new(prefs.width),
        expanded_h: Mutex::new(prefs.height),
        position: Mutex::new(prefs.x.zip(prefs.y)),
        theme: Mutex::new(normalize_theme_pref(&prefs.theme)),
    });
    let flags_for_setup = Arc::clone(&flags);
    let flags_managed = Arc::clone(&flags);

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(Shared(Arc::clone(&state)))
        .manage(flags_managed)
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            submit_decision,
            inject_permission,
            detect_agents,
            preview_install,
            apply_install,
            get_expanded,
            set_expanded,
            get_window_size,
            resize_to,
            set_resizing,
            set_ignore_cursor,
            mark_onboarded,
            needs_onboarding,
            get_theme_pref,
            set_theme_pref,
            get_usage_snapshot,
            reset_window_position,
        ])
        .setup(move |app| {
            eprintln!("[bondsmiths] setup begin");
            let handle = app.handle().clone();
            refresh_display_cache(&handle, &flags);

            // CRITICAL: do not set_size/set_position during setup on Windows —
            // it can freeze the UI thread ("Not Responding") before the event loop runs.
            // Defer placement until after setup returns.
            if let Some(win) = app.get_webview_window("main") {
                eprintln!("[bondsmiths] configure window (light)");
                let _ = win.set_title("Bondsmiths");
                let _ = win.set_decorations(false);
                let _ = win.set_skip_taskbar(true);
                let _ = win.set_ignore_cursor_events(false);
                let _ = win.set_resizable(false);

                let flags_move = Arc::clone(&flags);
                win.on_window_event(move |event| {
                    if let WindowEvent::Moved(position) = event {
                        if *flags_move.resizing.lock() || *flags_move.programmatic_geometry.lock() {
                            return;
                        }
                        remember_position_from_physical(&flags_move, position.x, position.y);
                        // Debounce: only persist; never resize from Moved.
                        save_window_prefs_full(&flags_move);
                    }
                });
            } else {
                eprintln!("[bondsmiths] WARNING: main window missing");
            }

            {
                let app_pos = handle.clone();
                let flags_pos = Arc::clone(&flags);
                // Delay then schedule on UI thread (never touch HWND off-thread).
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(100));
                    eprintln!("[bondsmiths] deferred place_initial");
                    place_initial(&app_pos, flags_pos);
                    let app2 = app_pos.clone();
                    let _ = app_pos.run_on_main_thread(move || {
                        if let Some(win) = main_window(&app2) {
                            let _ = win.set_always_on_top(true);
                            let _ = win.set_shadow(true);
                            let _ = win.show();
                        }
                        eprintln!("[bondsmiths] place_initial done");
                    });
                });
            }

            eprintln!("[bondsmiths] build tray");
            let show_i = MenuItem::with_id(app, "show", "Show Bondsmiths", true, None::<&str>)?;
            let reset_i = MenuItem::with_id(
                app,
                "reset_pos",
                "Reset window position",
                true,
                None::<&str>,
            )?;
            #[cfg(debug_assertions)]
            let sim_i = MenuItem::with_id(
                app,
                "simulate",
                "Simulate permission (debug)",
                true,
                None::<&str>,
            )?;
            let quit_i = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            #[cfg(debug_assertions)]
            let menu = Menu::with_items(app, &[&show_i, &reset_i, &sim_i, &quit_i])?;
            #[cfg(not(debug_assertions))]
            let menu = Menu::with_items(app, &[&show_i, &reset_i, &quit_i])?;

            #[cfg(debug_assertions)]
            let state_tray = Arc::clone(&state_for_setup);
            let flags_tray = Arc::clone(&flags_for_setup);
            let mut tray = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("Bondsmiths · Agentic AI")
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "quit" => app.exit(0),
                    "show" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    }
                    "reset_pos" => {
                        let app_reset = app.clone();
                        let flags_reset = Arc::clone(&flags_tray);
                        thread::spawn(move || reset_position(&app_reset, flags_reset));
                    }
                    #[cfg(debug_assertions)]
                    "simulate" => {
                        let app_sim = app.clone();
                        let state_sim = Arc::clone(&state_tray);
                        thread::spawn(move || {
                            let snapshot = state_sim.inject_debug_permission(Source::Claude);
                            let _ = app_sim.emit("sessions://update", &snapshot);
                        });
                    }
                    _ => {}
                });

            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            let _tray = tray.build(app)?;
            eprintln!("[bondsmiths] tray ok");

            thread::spawn(|| {
                eprintln!("[bondsmiths] hooks install thread");
                if let Err(error) = install::ensure_hooks_exe() {
                    eprintln!("[bondsmiths] hooks staging failed: {error}");
                    return;
                }
                for (agent, result) in [
                    ("claude", install::apply_claude()),
                    ("grok", install::apply_grok()),
                    ("codex", install::apply_codex()),
                ] {
                    if !result.ok {
                        eprintln!(
                            "[bondsmiths] {agent} hooks install failed: {}",
                            result.error.as_deref().unwrap_or("unknown error")
                        );
                    }
                }
                eprintln!("[bondsmiths] hooks install done");
            });

            eprintln!("[bondsmiths] start bridge");
            bridge::start_bridge(handle.clone(), Arc::clone(&state_for_setup));
            eprintln!("[bondsmiths] start scan loop");
            start_scan_loop(handle.clone(), state_for_setup);

            // Do not auto-expand onboarding on UI thread heavy path; emit only.
            if install::needs_onboarding_flag() {
                eprintln!("[bondsmiths] needs onboarding");
                let _ = handle.emit("onboarding://show", true);
            }

            eprintln!("[bondsmiths] setup done");
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Bondsmiths (Tauri 2)");
}

#[cfg(test)]
mod theme_pref_tests {
    use super::{default_theme_pref, normalize_theme_pref};

    #[test]
    fn normalize_accepts_known_values() {
        assert_eq!(normalize_theme_pref("system"), "system");
        assert_eq!(normalize_theme_pref("dark"), "dark");
        assert_eq!(normalize_theme_pref("light"), "light");
    }

    #[test]
    fn normalize_falls_back_to_system() {
        assert_eq!(normalize_theme_pref(""), default_theme_pref());
        assert_eq!(normalize_theme_pref("midnight"), "system");
        assert_eq!(normalize_theme_pref("nord"), "system");
        assert_eq!(normalize_theme_pref("SYSTEM"), "system");
    }
}
