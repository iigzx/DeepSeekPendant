use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_opener::OpenerExt;

const BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
const USAGE_URL: &str = "https://platform.deepseek.com/usage";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub api_key: String,
    pub refresh_minutes: u64,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub opacity: f64,
    pub autostart: bool,
    #[serde(default)]
    pub edge_dock: Option<String>, // "left" | "right" | null
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            refresh_minutes: 5,
            x: None,
            y: None,
            opacity: 1.0,
            autostart: false,
            edge_dock: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceInfo {
    pub currency: String,
    pub total_balance: String,
    pub granted_balance: String,
    pub topped_up_balance: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceResponse {
    pub is_available: bool,
    pub balance_infos: Vec<BalanceInfo>,
}

fn encode_key(raw: &str) -> String {
    let bytes: Vec<u8> = raw.bytes().map(|b| b ^ 0x5a).collect();
    STANDARD.encode(bytes)
}

fn decode_key(stored: &str) -> String {
    if stored.is_empty() {
        return String::new();
    }
    match STANDARD.decode(stored) {
        Ok(bytes) => {
            let raw: Vec<u8> = bytes.into_iter().map(|b| b ^ 0x5a).collect();
            String::from_utf8_lossy(&raw).into_owned()
        }
        Err(_) => stored.to_string(),
    }
}

/// Prefer a `config.json` beside the exe (true green-portable).
/// Fall back to %APPDATA%\DeepSeekPendant\ when the exe folder is read-only.
fn config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("config.json");
            if std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .open(&candidate)
                .is_ok()
            {
                return candidate;
            }
        }
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("DeepSeekPendant");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("config.json")
}

fn write_config(config: &AppConfig) -> Result<(), String> {
    let mut stored = config.clone();
    stored.api_key = encode_key(&config.api_key);
    let json = serde_json::to_string_pretty(&stored).map_err(|e| e.to_string())?;
    std::fs::write(config_path(), json).map_err(|e| e.to_string())
}

fn read_config() -> AppConfig {
    let path = config_path();
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(_) => return AppConfig::default(),
    };
    if raw.trim().is_empty() {
        return AppConfig::default();
    }
    match serde_json::from_str::<AppConfig>(&raw) {
        Ok(mut cfg) => {
            cfg.api_key = decode_key(&cfg.api_key);
            cfg.opacity = cfg.opacity.clamp(0.3, 1.0);
            if cfg.refresh_minutes == 0 {
                cfg.refresh_minutes = 5;
            }
            cfg
        }
        Err(_) => AppConfig::default(),
    }
}

#[tauri::command]
async fn get_balance(api_key: String) -> Result<BalanceResponse, String> {
    if api_key.trim().is_empty() {
        return Err("尚未设置 API Key".into());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(BALANCE_URL)
        .bearer_auth(api_key.trim())
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("网络请求失败: {}", e))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let snippet: String = body.chars().take(120).collect();
        return Err(format!("HTTP {} · {}", status, snippet));
    }
    serde_json::from_str::<BalanceResponse>(&body).map_err(|e| format!("解析失败: {}", e))
}

#[tauri::command]
fn load_config() -> AppConfig {
    read_config()
}

#[tauri::command]
fn save_config(config: AppConfig) -> Result<String, String> {
    write_config(&config)?;
    Ok(config_path().to_string_lossy().to_string())
}

#[tauri::command]
fn start_dragging(app: AppHandle) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    win.start_dragging().map_err(|e| e.to_string())
}

#[tauri::command]
fn save_window_position(app: AppHandle) -> Result<(), String> {
    let win: WebviewWindow = app.get_webview_window("main").ok_or("main window missing")?;
    let pos = win.inner_position().map_err(|e| e.to_string())?;
    let scale = win.scale_factor().unwrap_or(1.0);
    let mut cfg = read_config();
    cfg.x = Some(pos.x as f64 / scale);
    cfg.y = Some(pos.y as f64 / scale);
    write_config(&cfg)
}

#[tauri::command]
fn resize_window(app: AppHandle, expanded: bool) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let (width, height) = if expanded { (224.0, 196.0) } else { (200.0, 74.0) };
    win.set_size(tauri::Size::Logical(tauri::LogicalSize { width, height }))
        .map_err(|e| e.to_string())
}

// Used by the in-app input dialog so its content is never clipped.
#[tauri::command]
fn set_window_size(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    win.set_size(tauri::Size::Logical(tauri::LogicalSize { width, height }))
        .map_err(|e| e.to_string())
}

struct MoveState {
    t: Instant,
    x: i32,
    y: i32,
    pending: bool,
}

/// Whether the physical left mouse button is currently held down.
#[cfg(windows)]
fn left_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // VK_LBUTTON = 0x01; high bit set means pressed.
    unsafe { (GetAsyncKeyState(0x01) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
fn left_button_down() -> bool {
    false
}

#[derive(Debug, Clone, Serialize)]
struct EdgeInfo {
    work_x: i32,
    work_y: i32,
    work_w: u32,
    work_h: u32,
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
}

fn monitor_work_area(win: &WebviewWindow) -> (i32, i32, u32, u32) {
    if let Some(m) = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten())
    {
        let a = m.work_area();
        (a.position.x, a.position.y, a.size.width, a.size.height)
    } else {
        (0, 0, 1920, 1080)
    }
}

/// Global cursor position (physical px) plus the window rect and monitor edges.
#[tauri::command]
fn get_cursor_edge(app: AppHandle) -> Result<serde_json::Value, String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let c = win.cursor_position().map_err(|e| e.to_string())?;
    let pos = win.inner_position().map_err(|e| e.to_string())?;
    let size = win.inner_size().map_err(|e| e.to_string())?;
    let (work_x, _, work_w, _) = monitor_work_area(&win);
    Ok(serde_json::json!({
        "cx": c.x,
        "cy": c.y,
        "winX": pos.x,
        "winY": pos.y,
        "winW": size.width,
        "winH": size.height,
        "left": work_x,
        "right": work_x + work_w as i32,
    }))
}

#[tauri::command]
fn get_edge_info(app: AppHandle) -> Result<EdgeInfo, String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let pos = win.inner_position().map_err(|e| e.to_string())?;
    let size = win.inner_size().map_err(|e| e.to_string())?;
    let (work_x, work_y, work_w, work_h) = monitor_work_area(&win);
    Ok(EdgeInfo {
        work_x,
        work_y,
        work_w,
        work_h,
        win_x: pos.x,
        win_y: pos.y,
        win_w: size.width,
        win_h: size.height,
    })
}

/// Snap the window to a monitor edge. show=false hides it leaving a thin peek strip.
#[tauri::command]
fn dock_window(app: AppHandle, edge: String, show: bool) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let (work_x, work_y, work_w, _work_h) = monitor_work_area(&win);
    let size = win.inner_size().map_err(|e| e.to_string())?;
    let cur_y = win.inner_position().map_err(|e| e.to_string())?.y;
    let w = size.width as i32;
    // Width of the strip left visible when hidden (≈14 logical px, scales with DPI).
    let scale = win.scale_factor().unwrap_or(1.0);
    let peek = (14.0 * scale).round() as i32;
    let x = if edge == "left" {
        if show { work_x + 6 } else { work_x - w + peek }
    } else {
        if show { work_x + work_w as i32 - w - 6 } else { work_x + work_w as i32 - peek }
    };
    // Clamp y inside the work area so a docked window can't drift off-screen vertically.
    let y = cur_y.max(work_y + 2);
    win.set_position(tauri::Position::Physical(tauri::PhysicalPosition { x, y }))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn move_window(app: AppHandle, x: f64, y: f64) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    win.set_position(tauri::Position::Logical(tauri::LogicalPosition { x, y }))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn open_usage_page(app: AppHandle) -> Result<(), String> {
    app.opener()
        .open_url(USAGE_URL, None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<(), String> {
    if enabled {
        app.autolaunch().enable()
    } else {
        app.autolaunch().disable()
    }
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_autostart(app: AppHandle) -> Result<bool, String> {
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
fn get_config_path() -> String {
    config_path().to_string_lossy().to_string()
}

#[tauri::command]
fn exit_app(app: AppHandle) {
    app.exit(0);
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .invoke_handler(tauri::generate_handler![
            get_balance,
            load_config,
            save_config,
            start_dragging,
            save_window_position,
            resize_window,
            set_window_size,
            get_cursor_edge,
            get_edge_info,
            dock_window,
            move_window,
            open_usage_page,
            set_autostart,
            get_autostart,
            get_config_path,
            exit_app,
        ])
        .setup(|app| {
            let cfg = read_config();

            if let Some(win) = app.get_webview_window("main") {
                // Treat a stored position clamped at the top-left corner as invalid.
                let saved = match (cfg.x, cfg.y) {
                    (Some(x), Some(y)) if x > 2.0 && y > 2.0 => Some((x, y)),
                    _ => None,
                };
                if let Some((x, y)) = saved {
                    let _ = win.set_position(tauri::Position::Logical(
                        tauri::LogicalPosition { x, y },
                    ));
                } else {
                    // First run or invalid position: park near the top-right of the current monitor.
                    let monitor = win
                        .current_monitor()
                        .ok()
                        .flatten()
                        .or_else(|| win.primary_monitor().ok().flatten());
                    if let Some(m) = monitor {
                        let scale = m.scale_factor();
                        let area = m.work_area();
                        let right = area.position.x as f64 + area.size.width as f64;
                        let x = (right - 210.0 * scale - 12.0 * scale) / scale;
                        let y = (area.position.y as f64 + 12.0 * scale) / scale;
                    let _ = win.set_position(tauri::Position::Logical(
                        tauri::LogicalPosition { x, y },
                    ));
                    }
                }
                // Restore edge-docked (hidden) state on launch.
                if let Some(ref edge) = cfg.edge_dock {
                    let _ = dock_window(app.handle().clone(), edge.clone(), false);
                }

                // Native caption dragging swallows the webview's mouseup, so detect the end
                // of a drag on the Rust side via WindowEvent::Moved + debounce.
                let move_state = Arc::new(Mutex::new(MoveState {
                    t: Instant::now(),
                    x: 0,
                    y: 0,
                    pending: false,
                }));
                {
                    let ms = move_state.clone();
                    win.on_window_event(move |event| {
                        if let tauri::WindowEvent::Moved(pos) = event {
                            let mut s = ms.lock().unwrap();
                            s.t = Instant::now();
                            s.x = pos.x;
                            s.y = pos.y;
                            s.pending = true;
                        }
                    });
                }
                let ah = app.handle().clone();
                let ms = move_state.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(150));
                    let fire = {
                        let s = ms.lock().unwrap();
                        if s.pending && s.t.elapsed() >= Duration::from_millis(400) {
                            Some((s.x, s.y))
                        } else {
                            None
                        }
                    };
                    let (x, y) = match fire {
                        Some(v) => v,
                        None => continue,
                    };
                    // A pause mid-drag is not the end of a drag: wait until the button is released.
                    if left_button_down() {
                        continue;
                    }
                    {
                        let mut s = ms.lock().unwrap();
                        s.pending = false;
                    }
                    let _ = ah.emit("drag-end", ());
                    let win = match ah.get_webview_window("main") {
                        Some(w) => w,
                        None => continue,
                    };
                    let (work_x, _work_y, work_w, _work_h) = monitor_work_area(&win);
                    let size = match win.inner_size() {
                        Ok(s) => s,
                        Err(_) => continue,
                    };
                    let th = 80i32;
                    let left_gap = x - work_x;
                    let right_gap = (work_x + work_w as i32) - (x + size.width as i32);
                    let edge = if left_gap <= th {
                        Some("left")
                    } else if right_gap <= th {
                        Some("right")
                    } else {
                        None
                    };
                    let mut cfg = read_config();
                    match edge {
                        Some(e) => {
                            if cfg.edge_dock.as_deref() != Some(e) {
                                cfg.edge_dock = Some(e.to_string());
                                cfg.x = None;
                                cfg.y = None;
                                let _ = write_config(&cfg);
                                let _ = dock_window(ah.clone(), e.to_string(), false);
                                let _ = ah.emit("edge-dock", e);
                            }
                        }
                        None => {
                            let scale = win.scale_factor().unwrap_or(1.0);
                            let was_docked = cfg.edge_dock.is_some();
                            cfg.edge_dock = None;
                            cfg.x = Some(x as f64 / scale);
                            cfg.y = Some(y as f64 / scale);
                            let _ = write_config(&cfg);
                            if was_docked {
                                let _ = ah.emit("edge-undock", ());
                            }
                        }
                    }
                });
            }

            if cfg.autostart {
                let _ = app.autolaunch().enable();
            }

            let refresh = MenuItem::with_id(app, "refresh", "刷新余额", true, None::<&str>)?;
            let open = MenuItem::with_id(app, "open", "打开用量页", true, None::<&str>)?;
            let toggle = MenuItem::with_id(app, "toggle", "展开 / 收起", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&refresh, &open, &toggle, &quit])?;

            let icon = app
                .default_window_icon()
                .cloned()
                .expect("bundle icon missing");

            let _tray = TrayIconBuilder::new()
                .icon(icon)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip("DeepSeek 余额挂件")
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "refresh" => {
                        let _ = app.emit("tray-refresh", ());
                    }
                    "open" => {
                        let _ = app.emit("tray-open", ());
                    }
                    "toggle" => {
                        let _ = app.emit("tray-toggle", ());
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(win) = app.get_webview_window("main") {
                            let visible = win.is_visible().unwrap_or(false);
                            if visible {
                                let _ = win.hide();
                            } else {
                                let _ = win.show();
                                let _ = win.set_focus();
                            }
                        }
                    }
                })
                .build(app)?;

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running DeepSeekPendant");
}
