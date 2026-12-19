mod dock;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_opener::OpenerExt;

use dock::{
    dock_to, get_cursor_viewport, get_dock_state, set_companion_mode, set_ui_blocked,
    start_dragging, undock, DockShared,
};

const BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
const USAGE_URL: &str = "https://platform.deepseek.com/usage";
const LOG_MAX_BYTES: u64 = 256 * 1024;

static CONFIG_LOCK: Mutex<()> = Mutex::new(());
static LOG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub api_key: String,
    pub refresh_minutes: u64,
    #[serde(default = "default_skin")]
    pub skin: String,
    // Legacy fields: logical pixels written by builds before the dock controller.
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    // Canonical floating position: physical pixels from the virtual desktop origin.
    #[serde(default)]
    pub float_x: Option<i32>,
    #[serde(default)]
    pub float_y: Option<i32>,
    pub opacity: f64,
    pub autostart: bool,
    #[serde(default)]
    pub edge_dock: Option<String>, // "left" | "right" | null
    #[serde(default)]
    pub dock_monitor: Option<String>,
    #[serde(default)]
    pub dock_y: Option<i32>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            refresh_minutes: 5,
            skin: default_skin(),
            x: None,
            y: None,
            float_x: None,
            float_y: None,
            opacity: 1.0,
            autostart: false,
            edge_dock: None,
            dock_monitor: None,
            dock_y: None,
        }
    }
}

fn default_skin() -> String {
    "deepseek".to_string()
}

fn normalize_skin(skin: &str) -> String {
    match skin {
        "deepy" => "deepy".to_string(),
        _ => default_skin(),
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
pub(crate) fn config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("config.json");
            if OpenOptions::new()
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
    let _ = fs::create_dir_all(&dir);
    dir.join("config.json")
}

fn write_config_inner(config: &AppConfig) -> Result<(), String> {
    let mut stored = config.clone();
    stored.api_key = encode_key(&config.api_key);
    let json = serde_json::to_string_pretty(&stored).map_err(|e| e.to_string())?;
    let path = config_path();
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json.as_bytes()).map_err(|e| format!("写入配置临时文件失败: {e}"))?;
    match fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(rename_error) => {
            // Some portable/antivirus setups do not permit replace-via-rename.
            let direct = fs::write(&path, json.as_bytes());
            let _ = fs::remove_file(&tmp);
            direct.map_err(|e| format!("写入配置失败: {e} (rename: {rename_error})"))
        }
    }
}

fn read_config_inner() -> AppConfig {
    let path = config_path();
    let raw = match fs::read_to_string(&path) {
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
            cfg.skin = normalize_skin(&cfg.skin);
            if !matches!(cfg.edge_dock.as_deref(), Some("left") | Some("right")) {
                cfg.edge_dock = None;
                cfg.dock_monitor = None;
                cfg.dock_y = None;
            }
            cfg
        }
        Err(_) => AppConfig::default(),
    }
}

pub(crate) fn read_config() -> AppConfig {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read_config_inner()
}

/// All configuration writers share this lock and update a freshly read file.
pub(crate) fn update_config<F>(update: F) -> Result<AppConfig, String>
where
    F: FnOnce(&mut AppConfig) -> Result<(), String>,
{
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = read_config_inner();
    update(&mut cfg)?;
    cfg.opacity = cfg.opacity.clamp(0.3, 1.0);
    if cfg.refresh_minutes == 0 {
        cfg.refresh_minutes = 5;
    }
    cfg.skin = normalize_skin(&cfg.skin);
    write_config_inner(&cfg)?;
    Ok(cfg)
}

fn merge_ui_config(stored: &mut AppConfig, incoming: &AppConfig) {
    // Geometry and dock state belong exclusively to DockController.
    stored.api_key = incoming.api_key.clone();
    stored.refresh_minutes = incoming.refresh_minutes.clamp(1, 1440);
    stored.opacity = incoming.opacity.clamp(0.3, 1.0);
    stored.autostart = incoming.autostart;
    stored.skin = normalize_skin(&incoming.skin);
}

pub(crate) fn log_event(message: &str) {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = config_path().with_file_name("pendant.log");
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > LOG_MAX_BYTES {
            let old = path.with_extension("log.old");
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&path, &old);
        }
    }
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{millis}] {message}");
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
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut stored = read_config_inner();
    merge_ui_config(&mut stored, &config);
    write_config_inner(&stored)?;
    Ok(config_path().to_string_lossy().to_string())
}

// The dock loop holds its mutex while dispatching window operations to the
// main thread. Every command which acquires that mutex must run off the main
// thread, otherwise a resize/menu request during a reveal animation can
// deadlock the event loop (the UI stops responding).
#[tauri::command]
async fn resize_window(
    app: AppHandle,
    dock: State<'_, DockShared>,
    expanded: bool,
) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let (width, height) = if expanded { (224.0, 196.0) } else { (200.0, 74.0) };
    win.set_size(tauri::Size::Logical(tauri::LogicalSize { width, height }))
        .map_err(|e| e.to_string())?;
    dock::reanchor_after_resize(&app, dock.inner(), &win)
}

// Used by the in-app input dialog so its content is never clipped.
#[tauri::command]
async fn set_window_size(
    app: AppHandle,
    dock: State<'_, DockShared>,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    win.set_size(tauri::Size::Logical(tauri::LogicalSize { width, height }))
        .map_err(|e| e.to_string())?;
    dock::reanchor_after_resize(&app, dock.inner(), &win)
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
    let dock_shared = DockShared::new();
    tauri::Builder::default()
        .manage(dock_shared.clone())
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
            resize_window,
            set_window_size,
            get_dock_state,
            get_cursor_viewport,
            dock_to,
            undock,
            set_companion_mode,
            set_ui_blocked,
            open_usage_page,
            set_autostart,
            get_autostart,
            get_config_path,
            exit_app,
        ])
        .setup(move |app| {
            let cfg = read_config();
            dock::initialize(app.handle(), &dock_shared);
            dock::spawn_loop(app.handle().clone(), dock_shared.clone());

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
            let tray_dock = dock_shared.clone();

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
                .on_tray_icon_event(move |tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        // Tray callbacks run on the event-loop thread. Never
                        // wait for the dock mutex there: the dock loop may be
                        // waiting for this thread to run a window operation.
                        let app = app.clone();
                        let dock = tray_dock.clone();
                        std::thread::spawn(move || {
                            if let Some(win) = app.get_webview_window("main") {
                                dock::handle_tray_click(&app, &dock, &win);
                            }
                        });
                    }
                })
                .build(app)?;

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running DeepSeekPendant");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_config_loads_with_canonical_defaults() {
        let old = r#"{
            "apiKey": "",
            "refreshMinutes": 3,
            "x": null,
            "y": null,
            "opacity": 1.0,
            "autostart": false,
            "edgeDock": "right"
        }"#;
        let cfg: AppConfig = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.edge_dock.as_deref(), Some("right"));
        assert_eq!(cfg.refresh_minutes, 3);
        assert_eq!(cfg.skin, "deepseek");
        assert_eq!(cfg.float_x, None);
        assert_eq!(cfg.dock_monitor, None);
        assert_eq!(cfg.dock_y, None);
    }

    #[test]
    fn ui_save_cannot_overwrite_dock_geometry() {
        let mut stored = AppConfig {
            api_key: "old".to_string(),
            refresh_minutes: 3,
            skin: "deepseek".to_string(),
            x: None,
            y: None,
            float_x: None,
            float_y: None,
            opacity: 1.0,
            autostart: false,
            edge_dock: Some("right".to_string()),
            dock_monitor: Some("monitor-A".to_string()),
            dock_y: Some(321),
        };
        let incoming = AppConfig {
            api_key: "new-key".to_string(),
            refresh_minutes: 0,
            skin: "deepy".to_string(),
            x: Some(10.0),
            y: Some(20.0),
            float_x: Some(999),
            float_y: Some(888),
            opacity: 0.5,
            autostart: true,
            edge_dock: Some("left".to_string()),
            dock_monitor: Some("stale".to_string()),
            dock_y: Some(1),
        };
        merge_ui_config(&mut stored, &incoming);
        assert_eq!(stored.api_key, "new-key");
        assert_eq!(stored.refresh_minutes, 1);
        assert_eq!(stored.opacity, 0.5);
        assert!(stored.autostart);
        assert_eq!(stored.skin, "deepy");
        assert_eq!(stored.edge_dock.as_deref(), Some("right"));
        assert_eq!(stored.dock_monitor.as_deref(), Some("monitor-A"));
        assert_eq!(stored.dock_y, Some(321));
        assert_eq!(stored.float_x, None);
        assert_eq!(stored.x, None);
    }

    #[test]
    fn unknown_skin_falls_back_to_classic() {
        assert_eq!(normalize_skin("deepseek"), "deepseek");
        assert_eq!(normalize_skin("deepy"), "deepy");
        assert_eq!(normalize_skin("../../other"), "deepseek");
        assert_eq!(normalize_skin(""), "deepseek");
    }
}
