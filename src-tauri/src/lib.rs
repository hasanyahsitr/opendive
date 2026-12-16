pub mod agent;
#[cfg(any(target_os = "windows", target_os = "macos", test))]
mod app_catalog;
pub mod capture;
mod clock;
mod codex;
pub mod coords;
mod decide;
mod design;
#[cfg(all(test, target_os = "windows"))]
mod desktop_timing;
mod feedback;
pub mod input;
pub mod keys;
mod launch;
mod mcp;
mod photo;
pub mod platform_win;
pub mod providers;
mod recovery;
pub mod safety;
pub mod schema;
pub mod settings;
pub mod system_tools;
pub mod ui_tree;
pub mod ws_bridge;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, State, WebviewWindow,
    WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tokio::sync::RwLock;

use crate::agent::{align_overlay_to_bounds, AgentRuntime, AgentSnapshot, OverlayRenderEvent};
use crate::capture::primary_monitor_bounds;
use crate::coords::MouseSpeed;
use crate::providers::{validate_provider_url, SynthesizedSpeech};
use crate::schema::{Annotation, AnnotationType, OverlayStyle};
use crate::settings::{
    fallback_settings_path, load_settings, save_settings, AgentMode, AppSettings, ModelSpeed,
    OsKeyringStore, OverlayPublicSettings, ProviderKind, PublicSettings, PublicSettingsPatch,
    SecretStore,
};
use crate::ws_bridge::{start_ws_bridge, BridgeStatus, WsBridge, DEFAULT_BRIDGE_PORT};

pub struct TrayControls {
    pub guide_item: CheckMenuItem<tauri::Wry>,
    pub auto_item: CheckMenuItem<tauri::Wry>,
    pub fast_model_item: CheckMenuItem<tauri::Wry>,
    pub tts_item: CheckMenuItem<tauri::Wry>,
    pub barge_item: CheckMenuItem<tauri::Wry>,
    pub confirm_item: CheckMenuItem<tauri::Wry>,
}

pub struct AppState {
    mcp: mcp::Hub,
    pub settings: Arc<RwLock<AppSettings>>,
    pub settings_path: std::path::PathBuf,
    pub secrets: Arc<dyn SecretStore>,
    pub runtime: Arc<AgentRuntime>,
    pub ws_bridge: Arc<WsBridge>,
    pub tray: TrayControls,
}

fn require_window(window: &WebviewWindow, allowed: &[&str]) -> Result<(), String> {
    let label = window.label();
    if allowed.contains(&label) {
        Ok(())
    } else {
        Err(format!(
            "Forbidden: window `{label}` is not authorized for this command"
        ))
    }
}

fn sync_tray_checks(
    tray: &TrayControls,
    mode: AgentMode,
    model_speed: ModelSpeed,
    voice_reply_enabled: bool,
    hands_free_steering: bool,
    confirm_sensitive_actions: bool,
) {
    let is_guide = mode == AgentMode::Guide;
    let _ = tray.guide_item.set_checked(is_guide);
    let _ = tray.auto_item.set_checked(!is_guide);
    let _ = tray
        .fast_model_item
        .set_checked(model_speed == ModelSpeed::Fastest);
    let _ = tray.tts_item.set_checked(voice_reply_enabled);
    let _ = tray.barge_item.set_checked(hands_free_steering);
    let _ = tray.confirm_item.set_checked(confirm_sensitive_actions);
}

#[tauri::command]
async fn get_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<PublicSettings, String> {
    require_window(&window, &["settings", "command-bar"])?;
    let guard = state.settings.read().await;
    Ok(guard.to_public(state.secrets.as_ref()))
}

#[tauri::command]
async fn get_overlay_settings(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<OverlayPublicSettings, String> {
    require_window(&window, &["overlay", "command-bar", "settings"])?;
    Ok(state.settings.read().await.to_overlay_public())
}

#[tauri::command]
async fn save_settings_cmd(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    settings: PublicSettingsPatch,
) -> Result<PublicSettings, String> {
    require_window(&window, &["settings"])?;
    validate_provider_url(&settings.openai_base_url).map_err(|e| e.user_safe_message())?;
    validate_provider_url(&settings.ollama_base_url).map_err(|e| e.user_safe_message())?;

    let prev_mode = state.settings.read().await.mode;
    let new_mode = settings.mode;

    let (pub_dto, overlay_pub, style, model_speed, voice_reply, hands_free, confirm_actions) = {
        let mut guard = state.settings.write().await;
        let mut updated = guard.clone();
        settings.apply_into(&mut updated);
        if updated.openai_base_url != guard.openai_base_url
            && state.secrets.get_key(ProviderKind::OpenAi)?.is_some()
        {
            return Err("Remove the existing OpenAI key before changing its endpoint".into());
        }
        if updated.ollama_base_url != guard.ollama_base_url
            && state.secrets.get_key(ProviderKind::Ollama)?.is_some()
        {
            return Err("Remove the existing Ollama key before changing its endpoint".into());
        }
        save_settings(&state.settings_path, &updated)?;
        *guard = updated;
        (
            guard.to_public(state.secrets.as_ref()),
            guard.to_overlay_public(),
            guard.overlay_style.clone(),
            guard.model_speed,
            guard.voice_reply_enabled,
            guard.hands_free_steering,
            guard.confirm_sensitive_actions,
        )
    };

    if !pub_dto.learning_enabled {
        state.runtime.forget_choices();
    }
    if prev_mode != AgentMode::Guide && new_mode == AgentMode::Guide {
        state.runtime.switch_to_guide(&app).await;
    } else {
        state
            .runtime
            .coordinator
            .is_autonomous
            .store(new_mode == AgentMode::Autonomous, Ordering::SeqCst);
    }
    sync_tray_checks(
        &state.tray,
        new_mode,
        model_speed,
        voice_reply,
        hands_free,
        confirm_actions,
    );

    let _ = app.emit_to("overlay", "overlay:style-updated", style);
    let _ = app.emit_to("overlay", "overlay:settings-updated", overlay_pub);
    let _ = app.emit_to("command-bar", "settings:updated", pub_dto.clone());
    let _ = app.emit_to("settings", "settings:updated", pub_dto.clone());
    Ok(pub_dto)
}

#[tauri::command]
async fn mcp_session(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    enabled: Option<bool>,
) -> Result<Option<mcp::Connection>, String> {
    require_window(&window, &["settings"])?;
    state.mcp.configure(app, enabled).await
}

#[tauri::command]
async fn resolve_mcp(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: u64,
    approved: bool,
) -> Result<bool, String> {
    require_window(&window, &["command-bar"])?;
    Ok(state.mcp.resolve(id, approved).await)
}

#[tauri::command]
async fn codex_status(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, &["settings"])?;
    codex::status().await.map_err(|e| e.user_safe_message())
}

#[tauri::command]
async fn list_gemini_models(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Vec<String>, String> {
    require_window(&window, &["settings"])?;
    providers::gemini_models(state.secrets.as_ref())
        .await
        .map_err(String::from)
}

#[tauri::command]
async fn set_api_key(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    provider: ProviderKind,
    api_key: String,
) -> Result<PublicSettings, String> {
    require_window(&window, &["settings"])?;
    if provider == ProviderKind::ChatGpt {
        return Err("Use codex login".into());
    }
    state.secrets.set_key(provider, &api_key)?;
    let pub_dto = state
        .settings
        .read()
        .await
        .to_public(state.secrets.as_ref());
    let _ = app.emit_to("command-bar", "settings:updated", pub_dto.clone());
    let _ = app.emit_to("settings", "settings:updated", pub_dto.clone());
    Ok(pub_dto)
}

#[tauri::command]
async fn delete_api_key(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    provider: ProviderKind,
) -> Result<PublicSettings, String> {
    require_window(&window, &["settings"])?;
    if provider == ProviderKind::ChatGpt {
        return Err("Use codex logout".into());
    }
    state.secrets.delete_key(provider)?;
    let pub_dto = state
        .settings
        .read()
        .await
        .to_public(state.secrets.as_ref());
    let _ = app.emit_to("command-bar", "settings:updated", pub_dto.clone());
    let _ = app.emit_to("settings", "settings:updated", pub_dto.clone());
    Ok(pub_dto)
}

#[tauri::command]
async fn submit_prompt(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    prompt: String,
    source: Option<String>,
) -> Result<bool, String> {
    require_window(&window, &["command-bar"])?;
    let src = source.unwrap_or_else(|| "text".to_string());
    state.runtime.submit_or_steer(app, prompt, src).await
}

#[tauri::command]
async fn steer_agent(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    prompt: String,
    source: Option<String>,
) -> Result<bool, String> {
    require_window(&window, &["command-bar"])?;
    let src = source.unwrap_or_else(|| "text".to_string());
    state.runtime.submit_or_steer(app, prompt, src).await
}

#[tauri::command]
async fn emergency_stop(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_window(&window, &["command-bar", "settings"])?;
    state
        .runtime
        .emergency_stop(&app, "Emergency stop triggered by user")
        .await;
    Ok(())
}

#[tauri::command]
async fn resolve_confirmation(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: u64,
    approved: bool,
) -> Result<bool, String> {
    require_window(&window, &["command-bar"])?;
    Ok(state
        .runtime
        .coordinator
        .resolve_confirmation(id, approved)
        .await)
}

#[tauri::command]
fn diagnostics(window: WebviewWindow, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    require_window(&window, &["settings"])?;
    Ok(state.runtime.diagnostics())
}

#[tauri::command]
async fn learning_summary(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Vec<String>, String> {
    require_window(&window, &["settings"])?;
    let mut items = state.runtime.launches.lock().await.summary();
    let (saved, session) = state.runtime.choice_counts();
    if saved + session > 0 {
        items.push(if state.settings.read().await.language == "tr" {
            format!("Düğme önerileri · {saved} kayıtlı · {session} oturumda")
        } else {
            format!("Control suggestions · {saved} saved · {session} this session")
        });
    }
    Ok(items)
}

#[tauri::command]
async fn clear_session(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_window(&window, &["command-bar", "settings"])?;
    state.runtime.clear_history().await;
    state.runtime.reset_choices()?;
    state.runtime.launches.lock().await.reset()?;
    let _ = app.emit("overlay:clear", ());
    Ok(())
}

#[tauri::command]
async fn set_mode(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    mode: AgentMode,
) -> Result<PublicSettings, String> {
    require_window(&window, &["settings", "command-bar"])?;
    apply_mode_change(&app, &state, mode).await
}

async fn apply_mode_change(
    app: &AppHandle,
    state: &AppState,
    mode: AgentMode,
) -> Result<PublicSettings, String> {
    let (pub_dto, overlay_pub, model_speed, voice_reply, hands_free, confirm_actions) = {
        let mut guard = state.settings.write().await;
        let mut updated = guard.clone();
        updated.mode = mode;
        save_settings(&state.settings_path, &updated)?;
        *guard = updated;
        (
            guard.to_public(state.secrets.as_ref()),
            guard.to_overlay_public(),
            guard.model_speed,
            guard.voice_reply_enabled,
            guard.hands_free_steering,
            guard.confirm_sensitive_actions,
        )
    };
    if mode == AgentMode::Guide {
        state.runtime.switch_to_guide(app).await;
    } else {
        state
            .runtime
            .coordinator
            .set_mode(AgentMode::Autonomous)
            .await;
        let _ = app.emit("overlay:clear", ());
    }
    sync_tray_checks(
        &state.tray,
        mode,
        model_speed,
        voice_reply,
        hands_free,
        confirm_actions,
    );
    let _ = app.emit_to("overlay", "overlay:settings-updated", overlay_pub);
    let _ = app.emit_to("command-bar", "settings:updated", pub_dto.clone());
    let _ = app.emit_to("settings", "settings:updated", pub_dto.clone());
    Ok(pub_dto)
}

#[tauri::command]
async fn set_mouse_speed(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    speed: MouseSpeed,
) -> Result<PublicSettings, String> {
    require_window(&window, &["settings"])?;
    let pub_dto = {
        let mut guard = state.settings.write().await;
        guard.mouse_speed = speed;
        save_settings(&state.settings_path, &guard)?;
        guard.to_public(state.secrets.as_ref())
    };
    let _ = app.emit_to("command-bar", "settings:updated", pub_dto.clone());
    let _ = app.emit_to("settings", "settings:updated", pub_dto.clone());
    Ok(pub_dto)
}

#[tauri::command]
async fn update_overlay_style(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    style: OverlayStyle,
) -> Result<OverlayStyle, String> {
    require_window(&window, &["settings", "command-bar"])?;
    let merged = {
        let mut guard = state.settings.write().await;
        guard.overlay_style.merge(&style);
        save_settings(&state.settings_path, &guard)?;
        guard.overlay_style.clone()
    };
    let _ = app.emit_to("overlay", "overlay:style-updated", merged.clone());
    Ok(merged)
}

#[tauri::command]
async fn clear_overlay(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    require_window(&window, &["command-bar", "settings", "overlay"])?;
    let _ = app.emit("overlay:clear", ());
    Ok(())
}

#[tauri::command]
async fn preview_overlay_style(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    style: OverlayStyle,
    language: Option<String>,
) -> Result<OverlayStyle, String> {
    require_window(&window, &["settings"])?;
    let (merged, mode, lang) = {
        let mut guard = state.settings.read().await.clone();
        guard.overlay_style.merge(&style);
        (
            guard.overlay_style.clone(),
            guard.mode,
            language.unwrap_or_else(|| guard.language.clone()),
        )
    };
    let preview_text = if lang.eq_ignore_ascii_case("en") {
        "OpenDive Overlay Preview".to_string()
    } else {
        "OpenDive Overlay Önizleme".to_string()
    };
    let _ = app.emit_to("overlay", "overlay:style-updated", merged.clone());
    let _ = app.emit_to(
        "overlay",
        "overlay:render",
        OverlayRenderEvent {
            annotations: vec![Annotation {
                kind: AnnotationType::Circle,
                x: 500,
                y: 260,
                w: Some(72),
                h: None,
                x2: None,
                y2: None,
                points: None,
                color: merged.accent_color.clone(),
                label: Some("OpenDive".to_string()),
            }],
            overlay_text: preview_text,
            mode,
            active: false,
        },
    );
    Ok(merged)
}

#[tauri::command]
async fn transcribe_audio(
    window: WebviewWindow,
    state: State<'_, AppState>,
    audio_base64: String,
    mime_type: String,
    engine: Option<String>,
) -> Result<String, String> {
    require_window(&window, &["command-bar"])?;
    let settings = state.settings.read().await.clone();
    if settings.voice_engine == crate::settings::VoiceEngine::Text {
        return Err("Voice is disabled".into());
    }
    state
        .runtime
        .llm_client()
        .transcribe_audio(
            &settings,
            state.secrets.as_ref(),
            &audio_base64,
            &mime_type,
            engine.as_deref(),
        )
        .await
        .map_err(|e| {
            let tr = settings.language == "tr";
            e.for_stage(if tr { "Ses tanıma" } else { "Transcription" }, tr)
        })
}

#[tauri::command]
async fn synthesize_speech(
    window: WebviewWindow,
    state: State<'_, AppState>,
    text: String,
) -> Result<Option<SynthesizedSpeech>, String> {
    require_window(&window, &["command-bar"])?;
    let settings = state.settings.read().await.clone();
    state
        .runtime
        .llm_client()
        .synthesize_speech(&text, &settings, state.secrets.as_ref())
        .await
        .map_err(|e| e.user_safe_message())
}

#[tauri::command]
async fn get_bridge_status(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<BridgeStatus, String> {
    require_window(&window, &["settings"])?;
    Ok(state.ws_bridge.status().await)
}

#[tauri::command]
async fn get_agent_snapshot(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<AgentSnapshot, String> {
    require_window(&window, &["command-bar", "settings"])?;
    Ok(state.runtime.snapshot())
}

#[tauri::command]
fn resize_command_bar(window: WebviewWindow, width: f64, height: f64) -> Result<(), String> {
    require_window(&window, &["command-bar"])?;
    let clamped_w = width.clamp(120.0, 460.0);
    let clamped_h = height.clamp(120.0, 360.0);
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let prev_pos = window.outer_position().ok();
    let prev_size = window.outer_size().ok();
    let new_w_px = (clamped_w * scale).round() as i32;
    let new_h_px = (clamped_h * scale).round() as i32;

    if let (Some(pos), Some(sz)) = (prev_pos, prev_size) {
        let center_x = pos.x + (sz.width as i32 / 2);
        let next_x = center_x - (new_w_px / 2);
        if platform_win::set_window_bounds_atomic(&window, next_x, pos.y, new_w_px, new_h_px) {
            return Ok(());
        }
        window
            .set_size(LogicalSize::new(clamped_w, clamped_h))
            .map_err(|e| e.to_string())?;
        let _ = window.set_position(PhysicalPosition::new(next_x, pos.y));
        return Ok(());
    }

    window
        .set_size(LogicalSize::new(clamped_w, clamped_h))
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn focus_pill_for_input(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, &["command-bar"])?;
    platform_win::set_window_no_activate(&window, false);
    let _ = window.set_focus();
    Ok(())
}

#[tauri::command]
fn hide_command_bar(window: WebviewWindow) -> Result<(), String> {
    require_window(&window, &["command-bar"])?;
    let _ = window.hide();
    Ok(())
}

#[tauri::command]
fn open_settings_window(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    require_window(&window, &["command-bar", "settings"])?;
    show_settings_window(&app);
    Ok(())
}

pub fn show_settings_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("settings") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

pub fn show_and_focus_pill(app: &AppHandle) {
    platform_win::capture_external_foreground();
    if let Some(win) = app.get_webview_window("command-bar") {
        platform_win::set_window_no_activate(&win, false);
        let _ = win.show();
        let _ = win.set_focus();
        let _ = app.emit_to("command-bar", "command-bar:focus", ());
    }
}

fn trigger_voice_orb(app: &AppHandle) {
    show_and_focus_pill(app);
    let _ = app.emit_to("command-bar", "command-bar:toggle-voice", ());
}

fn toggle_command_bar_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("command-bar") {
        let visible = win.is_visible().unwrap_or(true);
        if visible {
            let _ = win.hide();
        } else {
            show_and_focus_pill(app);
        }
    }
}

fn position_windows_on_startup(app: &AppHandle) -> bool {
    let mut excluded_pill = false;
    if let Some(pill) = app.get_webview_window("command-bar") {
        excluded_pill = platform_win::exclude_window_from_capture(&pill);
        if let Ok(Some(mon)) = pill.primary_monitor() {
            let pos = mon.position();
            let size = mon.size();
            let scale = mon.scale_factor().max(1.0);
            let orb_w_px = (136.0 * scale).round() as i32;
            let top_margin = (10.0 * scale).round() as i32;
            let x = pos.x + ((size.width as i32 - orb_w_px) / 2);
            let y = pos.y + top_margin;
            let _ = pill.set_position(PhysicalPosition::new(x, y));
        }
    }

    if let Some(overlay) = app.get_webview_window("overlay") {
        let _ = overlay.set_ignore_cursor_events(true);
        let _ = platform_win::exclude_window_from_capture(&overlay);
        if let Ok(Some(mon)) = overlay.primary_monitor() {
            let pos = mon.position();
            let size = mon.size();
            let _ = overlay.set_position(PhysicalPosition::new(pos.x, pos.y));
            let _ = overlay.set_size(PhysicalSize::new(size.width, size.height));
        } else if let Ok(bounds) = primary_monitor_bounds() {
            align_overlay_to_bounds(app, &bounds);
        }
    }

    excluded_pill
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt::try_init();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_and_focus_pill(app);
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if matches!(window.label(), "settings" | "command-bar") {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .setup(|app| {
            let settings_path = app
                .path()
                .app_config_dir()
                .map(|dir| dir.join("settings.json"))
                .unwrap_or_else(|_| fallback_settings_path());

            let secrets: Arc<dyn SecretStore> = Arc::new(OsKeyringStore);
            let initial_settings = load_settings(&settings_path, secrets.as_ref());
            let initial_mode = initial_settings.mode;
            let initial_autonomous = initial_mode == AgentMode::Autonomous;
            let initial_model_speed = initial_settings.model_speed;
            let initial_tts = initial_settings.voice_reply_enabled;
            let initial_barge = initial_settings.hands_free_steering;
            let initial_confirm = initial_settings.confirm_sensitive_actions;
            let settings_arc = Arc::new(RwLock::new(initial_settings));

            let (ws_bridge, actual_port) = tauri::async_runtime::block_on(async {
                match start_ws_bridge(DEFAULT_BRIDGE_PORT).await {
                    Ok(res) => res,
                    Err(err) => {
                        tracing::warn!("Default bridge port busy ({err}), binding fallback port");
                        start_ws_bridge(0).await.unwrap_or_else(|_| {
                            (WsBridge::new(DEFAULT_BRIDGE_PORT), DEFAULT_BRIDGE_PORT)
                        })
                    }
                }
            });
            tracing::info!("OpenDive Phase 2 WS Bridge active on ws://127.0.0.1:{actual_port}");

            let last_esc_ms = Arc::new(AtomicU64::new(0));
            let runtime = Arc::new(AgentRuntime::new(
                Arc::clone(&settings_arc),
                settings_path.clone(),
                Arc::clone(&secrets),
                Arc::clone(&ws_bridge),
                Arc::clone(&last_esc_ms),
                initial_autonomous,
            ));

            // Build System Tray icon & menu
            let voice_item =
                MenuItem::with_id(app, "tray_voice", "Konuş (Sesli Komut)", true, None::<&str>)?;
            let toggle_item = MenuItem::with_id(
                app,
                "tray_toggle",
                "Kapsülü Göster / Gizle",
                true,
                None::<&str>,
            )?;
            let settings_item = MenuItem::with_id(
                app,
                "tray_settings",
                "Ayarlar (API & Model)",
                true,
                None::<&str>,
            )?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let auto_item = CheckMenuItem::with_id(
                app,
                "tray_auto",
                "Otonom Mod",
                true,
                initial_mode == AgentMode::Autonomous,
                None::<&str>,
            )?;
            let guide_item = CheckMenuItem::with_id(
                app,
                "tray_guide",
                "Rehber Modu",
                true,
                initial_mode == AgentMode::Guide,
                None::<&str>,
            )?;
            let fast_model_item = CheckMenuItem::with_id(
                app,
                "tray_fast_model",
                "Hız: En Hızlı (Sıfır Bekleme)",
                true,
                initial_model_speed == ModelSpeed::Fastest,
                None::<&str>,
            )?;
            let tts_item = CheckMenuItem::with_id(
                app,
                "tray_tts",
                "Sesli Yanıt (TTS)",
                true,
                initial_tts,
                None::<&str>,
            )?;
            let barge_item = CheckMenuItem::with_id(
                app,
                "tray_barge",
                "Sesle Araya Girme (Barge-In)",
                true,
                initial_barge,
                None::<&str>,
            )?;
            let confirm_item = CheckMenuItem::with_id(
                app,
                "tray_confirm",
                "Hassas İşlem Onayı",
                true,
                initial_confirm,
                None::<&str>,
            )?;
            let clear_memory_item = MenuItem::with_id(
                app,
                "tray_clear_memory",
                "Belleği Sıfırla",
                true,
                None::<&str>,
            )?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItem::with_id(app, "tray_quit", "Çıkış", true, None::<&str>)?;

            let tray_menu = Menu::with_items(
                app,
                &[
                    &voice_item,
                    &toggle_item,
                    &settings_item,
                    &sep1,
                    &auto_item,
                    &guide_item,
                    &fast_model_item,
                    &tts_item,
                    &barge_item,
                    &confirm_item,
                    &clear_memory_item,
                    &sep2,
                    &quit_item,
                ],
            )?;

            let mut tray_builder = TrayIconBuilder::with_id("opendive-tray")
                .menu(&tray_menu)
                .tooltip(format!(
                    "{} {}",
                    app.package_info().name,
                    app.package_info().version
                ))
                .on_menu_event(|app_handle, event| {
                    let id = event.id.as_ref();
                    match id {
                        "tray_voice" => trigger_voice_orb(app_handle),
                        "tray_toggle" => toggle_command_bar_window(app_handle),
                        "tray_settings" => show_settings_window(app_handle),
                        "tray_guide" | "tray_auto" => {
                            let target_mode = if id == "tray_guide" {
                                AgentMode::Guide
                            } else {
                                AgentMode::Autonomous
                            };
                            let handle = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                let state = handle.state::<AppState>();
                                let _ = apply_mode_change(&handle, &state, target_mode).await;
                            });
                        }
                        "tray_fast_model" | "tray_tts" | "tray_barge" | "tray_confirm" => {
                            let kind = id.to_string();
                            let handle = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                let state = handle.state::<AppState>();
                                let (
                                    pub_dto,
                                    mode,
                                    model_speed,
                                    voice_reply,
                                    hands_free,
                                    confirm_actions,
                                ) = {
                                    let mut guard = state.settings.write().await;
                                    match kind.as_str() {
                                        "tray_fast_model" => {
                                            guard.model_speed =
                                                if guard.model_speed == ModelSpeed::Fastest {
                                                    ModelSpeed::Balanced
                                                } else {
                                                    ModelSpeed::Fastest
                                                };
                                        }
                                        "tray_tts" => {
                                            guard.voice_reply_enabled = !guard.voice_reply_enabled;
                                        }
                                        "tray_barge" => {
                                            guard.hands_free_steering = !guard.hands_free_steering;
                                        }
                                        _ => {
                                            guard.confirm_sensitive_actions =
                                                !guard.confirm_sensitive_actions;
                                        }
                                    }
                                    let _ = save_settings(&state.settings_path, &guard);
                                    (
                                        guard.to_public(state.secrets.as_ref()),
                                        guard.mode,
                                        guard.model_speed,
                                        guard.voice_reply_enabled,
                                        guard.hands_free_steering,
                                        guard.confirm_sensitive_actions,
                                    )
                                };
                                sync_tray_checks(
                                    &state.tray,
                                    mode,
                                    model_speed,
                                    voice_reply,
                                    hands_free,
                                    confirm_actions,
                                );
                                let _ = handle.emit_to(
                                    "command-bar",
                                    "settings:updated",
                                    pub_dto.clone(),
                                );
                                let _ = handle.emit_to("settings", "settings:updated", pub_dto);
                            });
                        }
                        "tray_clear_memory" => {
                            let handle = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                let state = handle.state::<AppState>();
                                state.runtime.clear_history().await;
                                let choices = state.runtime.reset_choices();
                                let timings = state.runtime.launches.lock().await.reset();
                                let _ = handle.emit("overlay:clear", ());
                                let is_tr = state
                                    .settings
                                    .read()
                                    .await
                                    .language
                                    .eq_ignore_ascii_case("tr");
                                let _ = handle.emit_to(
                                    "command-bar",
                                    "agent:reply",
                                    crate::agent::AgentReplyEvent {
                                        text: match (choices.is_ok() && timings.is_ok(), is_tr) {
                                            (true, true) => "Bellek sıfırlandı.",
                                            (true, false) => "Memory cleared.",
                                            (false, true) => "Belleğin bir kısmı silinemedi.",
                                            (false, false) => {
                                                "Some learning data could not be cleared."
                                            }
                                        }
                                        .into(),
                                        speak: false,
                                        timestamp_ms: std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .map(|d| d.as_millis() as u64)
                                            .unwrap_or(0),
                                    },
                                );
                            });
                        }
                        "tray_quit" => {
                            let handle = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                let state = handle.state::<AppState>();
                                state.runtime.emergency_stop(&handle, "Quit").await;
                                handle.exit(0);
                            });
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_and_focus_pill(tray.app_handle());
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _tray = tray_builder.build(app)?;

            app.manage(AppState {
                mcp: mcp::Hub::default(),
                settings: settings_arc,
                settings_path,
                secrets,
                runtime: Arc::clone(&runtime),
                ws_bridge,
                tray: TrayControls {
                    guide_item,
                    auto_item,
                    fast_model_item,
                    tts_item,
                    barge_item,
                    confirm_item,
                },
            });

            let excluded = position_windows_on_startup(app.handle());
            runtime.capture_excluded.store(excluded, Ordering::SeqCst);
            platform_win::start_foreground_tracker();

            // Global shortcut shows the orb and immediately toggles voice listening
            let mut registered_toggle = false;
            for combo in [
                "CommandOrControl+Shift+Space",
                "Alt+Shift+Space",
                "CommandOrControl+Alt+Space",
            ] {
                let app_toggle = app.handle().clone();
                match app
                    .global_shortcut()
                    .on_shortcut(combo, move |_app, _sc, event| {
                        if event.state == ShortcutState::Pressed {
                            trigger_voice_orb(&app_toggle);
                        }
                    }) {
                    Ok(()) => {
                        tracing::info!("Registered toggle shortcut: {combo}");
                        registered_toggle = true;
                        break;
                    }
                    Err(err) => {
                        tracing::debug!("Shortcut {combo} unavailable ({err}), trying fallback");
                    }
                }
            }
            if !registered_toggle {
                tracing::info!("All global toggle shortcuts occupied; tray icon remains active");
            }

            // Global emergency stop shortcut
            let app_abort = app.handle().clone();
            let rt_abort = Arc::clone(&runtime);
            if let Err(err) = app.global_shortcut().on_shortcut(
                "CommandOrControl+Shift+X",
                move |_app, _sc, event| {
                    if event.state == ShortcutState::Pressed {
                        let rt = Arc::clone(&rt_abort);
                        let handle = app_abort.clone();
                        tauri::async_runtime::spawn(async move {
                            rt.emergency_stop(&handle, "Global hotkey emergency stop")
                                .await;
                        });
                    }
                },
            ) {
                tracing::debug!("CommandOrControl+Shift+X unavailable: {err}");
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            get_overlay_settings,
            save_settings_cmd,
            mcp_session,
            resolve_mcp,
            codex_status,
            list_gemini_models,
            set_api_key,
            delete_api_key,
            submit_prompt,
            steer_agent,
            emergency_stop,
            resolve_confirmation,
            clear_session,
            learning_summary,
            diagnostics,
            set_mode,
            set_mouse_speed,
            update_overlay_style,
            clear_overlay,
            preview_overlay_style,
            transcribe_audio,
            synthesize_speech,
            get_bridge_status,
            get_agent_snapshot,
            resize_command_bar,
            focus_pill_for_input,
            hide_command_bar,
            open_settings_window,
        ])
        .run(tauri::generate_context!())
        .expect("error while running OpenDive");
}
