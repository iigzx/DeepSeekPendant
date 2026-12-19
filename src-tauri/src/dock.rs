use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, State, WebviewWindow};

use crate::{log_event, read_config, update_config};

pub const SNAP_DIP: f64 = 90.0;
pub const PEEK_DIP: f64 = 16.0;
pub const GAP_DIP: f64 = 6.0;
pub const REVEAL_DIP: f64 = 32.0;
pub const REVEAL_Y_TOLERANCE_DIP: f64 = 8.0;
/// Compact window height; mirrors CARD_SIZES.collapsed.h in web/index.html.
pub const COMPACT_HEIGHT_DIP: f64 = 74.0;
/// Mirrors PET_SIZES in web/index.html. The companion stage is transparent;
/// only its 56×40 DIP whale canvas is visible at rest.
pub const COMPANION_REST_W_DIP: f64 = 64.0;
pub const COMPANION_PEEK_W_DIP: f64 = 196.0;
/// The visible whale hit box inside the transparent stage, matching
/// `.deepy-pet` (56×40 DIP, 2 DIP from the whale's fixed horizontal edge).
pub const COMPANION_WHALE_W_DIP: f64 = 56.0;
pub const COMPANION_WHALE_H_DIP: f64 = 40.0;
pub const COMPANION_WHALE_INSET_DIP: f64 = 2.0;
pub const HIDE_DELAY: Duration = Duration::from_millis(700);
pub const ANIMATION_DURATION: Duration = Duration::from_millis(140);
const TICK: Duration = Duration::from_millis(16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockEdge {
    Left,
    Right,
}

impl DockEdge {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }

    pub fn contains(self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    pub id: String,
    pub bounds: Rect,
    pub work: Rect,
    pub scale: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockPhase {
    Floating,
    DockedHidden,
    DockedShown,
}

impl DockPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Floating => "floating",
            Self::DockedHidden => "dockedHidden",
            Self::DockedShown => "dockedShown",
        }
    }
}

#[derive(Debug, Clone)]
struct Animation {
    from: Point,
    to: Point,
    started: Instant,
    duration: Duration,
}

#[derive(Debug, Clone)]
struct DockState {
    phase: DockPhase,
    /// Deepy is a persistent desktop companion, not a hideable card.
    companion: bool,
    /// For a floating companion which opens its bubble to the left, this is
    /// the fixed physical right edge of the transparent stage.
    companion_right: Option<i32>,
    /// Native hover state for the companion. DOM pointerenter/leave events are
    /// not reliable while the window itself is being resized and re-anchored.
    companion_hovered: bool,
    edge: Option<DockEdge>,
    monitor: Option<MonitorInfo>,
    anchor_y: i32,
    dragging: bool,
    ui_blocked: bool,
    tray_hidden: bool,
    reveal_armed: bool,
    hide_since: Option<Instant>,
    collapse_requested_at: Option<Instant>,
    animation: Option<Animation>,
    last_error: Option<String>,
}

impl DockState {
    fn new() -> Self {
        Self {
            phase: DockPhase::Floating,
            companion: false,
            companion_right: None,
            companion_hovered: false,
            edge: None,
            monitor: None,
            anchor_y: 0,
            dragging: false,
            ui_blocked: false,
            tray_hidden: false,
            reveal_armed: true,
            hide_since: None,
            collapse_requested_at: None,
            animation: None,
            last_error: None,
        }
    }
}

#[derive(Clone)]
pub struct DockShared(Arc<Mutex<DockState>>);

impl DockShared {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(DockState::new())))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockSnapshot {
    pub phase: &'static str,
    pub companion: bool,
    pub companion_grow_left: bool,
    pub companion_hovered: bool,
    pub edge: Option<DockEdge>,
    pub dragging: bool,
    pub ui_blocked: bool,
    pub tray_hidden: bool,
    pub monitor_id: Option<String>,
    pub last_error: Option<String>,
}

fn snapshot(s: &DockState) -> DockSnapshot {
    DockSnapshot {
        phase: s.phase.as_str(),
        companion: s.companion,
        companion_grow_left: companion_grows_left(s),
        companion_hovered: s.companion_hovered,
        edge: s.edge,
        dragging: s.dragging,
        ui_blocked: s.ui_blocked,
        tray_hidden: s.tray_hidden,
        monitor_id: s.monitor.as_ref().map(|m| m.id.clone()),
        last_error: s.last_error.clone(),
    }
}

fn companion_grows_left(s: &DockState) -> bool {
    if !s.companion || s.phase == DockPhase::DockedHidden {
        return false;
    }
    match s.phase {
        DockPhase::DockedShown => s.edge == Some(DockEdge::Right),
        DockPhase::Floating => s.companion_right.is_some(),
        DockPhase::DockedHidden => false,
    }
}

/// Screen-space hit box of the whale, derived from its fixed anchor rather
/// than the transient width/position of the transparent stage. Windows emits
/// WM_SIZE/WM_MOVE while a stage is growing; CUA and DOM pointerleave events
/// during that interval must never be allowed to feed back into hover state.
fn companion_hit_rect(s: &DockState, rect: Rect, work: Rect, scale: f64) -> Rect {
    let w = px(COMPANION_WHALE_W_DIP, scale);
    let h = px(COMPANION_WHALE_H_DIP, scale);
    let inset = px(COMPANION_WHALE_INSET_DIP, scale);
    let x = if companion_grows_left(s) {
        // A right-docked stage is pinned GAP_DIP inside the work-area edge
        // (the bubble grows leftward inside that same shown rect); a floating
        // one opening leftward is pinned to its saved physical right edge.
        let right = if s.phase == DockPhase::Floating {
            s.companion_right.unwrap_or_else(|| rect.right())
        } else {
            work.right().saturating_sub(px(GAP_DIP, scale))
        };
        right.saturating_sub(w).saturating_sub(inset)
    } else if s.phase == DockPhase::Floating {
        // Floating stages opening rightward keep their left edge while the
        // transparent space grows to the right.
        rect.x.saturating_add(inset)
    } else {
        // A left-docked stage is pinned GAP_DIP inside the work-area edge.
        work.x.saturating_add(px(GAP_DIP, scale)).saturating_add(inset)
    };
    Rect {
        x,
        y: rect.bottom().saturating_sub(h),
        w,
        h,
    }
}

/// The native tick is the single source of hover truth for Deepy. Events fire
/// only on real transitions, so moving/resizing the stage cannot retrigger the
/// frontend's horizontal bubble layout.
fn update_companion_hover(
    app: &AppHandle,
    win: &WebviewWindow,
    s: &mut DockState,
    cursor: Point,
) {
    if !s.companion || s.dragging {
        return;
    }
    let Ok(rect) = window_rect(win) else { return };
    let (monitor, _) = resolve_monitor(win, s.monitor.as_ref().map(|m| m.id.as_str()));
    s.monitor = Some(monitor.clone());
    let hit = companion_hit_rect(s, rect, monitor.work, monitor.scale);
    let hovered = hit.contains(cursor);
    if hovered != s.companion_hovered {
        s.companion_hovered = hovered;
        let _ = app.emit("companion-hover", hovered);
    }
}

/// Floating companions keep the whale still while the transparent stage grows
/// for its bubble. Prefer opening to the right; near the right work-area edge
/// open to the left when that is the roomier direction.
fn floating_companion_opens_left(rect: Rect, work: Rect, scale: f64) -> bool {
    let extra = px(COMPANION_PEEK_W_DIP, scale).saturating_sub(rect.w);
    let right_gap = work.right().saturating_sub(rect.right());
    let left_gap = rect.x.saturating_sub(work.x);
    right_gap < extra && left_gap > right_gap
}

fn emit_state(app: &AppHandle, s: &DockState) {
    let _ = app.emit("dock-state", snapshot(s));
}

fn px(dip: f64, scale: f64) -> i32 {
    (dip * scale.max(0.5)).round().max(1.0) as i32
}

/// The hidden rail must only inherit the compact card's height. Anything
/// taller is an expanded panel (or an auxiliary dialog, which is ui_blocked).
fn exceeds_compact_height(height: i32, scale: f64) -> bool {
    height > px(COMPACT_HEIGHT_DIP, scale).saturating_add(2)
}

fn clamp_axis(value: i32, length: i32, area_start: i32, area_len: i32) -> i32 {
    let max_value = area_start.saturating_add(area_len).saturating_sub(length);
    if max_value < area_start {
        area_start
    } else {
        value.max(area_start).min(max_value.max(area_start))
    }
}

pub fn clamp_y(value: i32, height: i32, work: Rect) -> i32 {
    clamp_axis(value, height, work.y, work.h)
}

pub fn clamp_window_to_work(rect: Rect, work: Rect) -> Point {
    Point {
        x: clamp_axis(rect.x, rect.w, work.x, work.w),
        y: clamp_axis(rect.y, rect.h, work.y, work.h),
    }
}

pub fn hidden_position(
    edge: DockEdge,
    work: Rect,
    width: i32,
    height: i32,
    anchor_y: i32,
    scale: f64,
) -> Point {
    let peek = px(PEEK_DIP, scale);
    let x = match edge {
        DockEdge::Left => work.x.saturating_sub(width).saturating_add(peek),
        DockEdge::Right => work.right().saturating_sub(peek),
    };
    Point {
        x,
        y: clamp_y(anchor_y, height, work),
    }
}

pub fn shown_position(
    edge: DockEdge,
    work: Rect,
    width: i32,
    height: i32,
    anchor_y: i32,
    scale: f64,
) -> Point {
    let gap = px(GAP_DIP, scale);
    let x = match edge {
        DockEdge::Left => work.x.saturating_add(gap),
        DockEdge::Right => work.right().saturating_sub(width).saturating_sub(gap),
    };
    Point {
        x,
        y: clamp_y(anchor_y, height, work),
    }
}

pub fn snap_edge(rect: Rect, cursor: Point, monitor: &MonitorInfo) -> Option<DockEdge> {
    let threshold = px(SNAP_DIP, monitor.scale);
    let left_gap = rect.x.saturating_sub(monitor.work.x);
    let right_gap = monitor.work.right().saturating_sub(rect.right());
    let left = left_gap <= threshold;
    let right = right_gap <= threshold;
    match (left, right) {
        (true, false) => Some(DockEdge::Left),
        (false, true) => Some(DockEdge::Right),
        (true, true) => {
            let dl = cursor.x.saturating_sub(monitor.work.x) as i64;
            let dr = monitor.work.right().saturating_sub(cursor.x) as i64;
            Some(if dl <= dr {
                DockEdge::Left
            } else {
                DockEdge::Right
            })
        }
        _ => None,
    }
}

pub fn pointer_in_reveal_band(
    pointer: Point,
    edge: DockEdge,
    window_y: i32,
    window_h: i32,
    work: Rect,
    scale: f64,
) -> bool {
    let reach = px(REVEAL_DIP, scale);
    let tolerance = px(REVEAL_Y_TOLERANCE_DIP, scale);
    let y_ok = pointer.y >= window_y.saturating_sub(tolerance)
        && pointer.y <= window_y.saturating_add(window_h).saturating_add(tolerance);
    let x_ok = match edge {
        DockEdge::Left => pointer.x >= work.x && pointer.x <= work.x.saturating_add(reach),
        DockEdge::Right => {
            pointer.x <= work.right() && pointer.x >= work.right().saturating_sub(reach)
        }
    };
    x_ok && y_ok
}

pub fn pointer_keeps_shown(
    pointer: Point,
    rect: Rect,
    edge: DockEdge,
    work: Rect,
    scale: f64,
) -> bool {
    rect.contains(pointer)
        || pointer_in_reveal_band(pointer, edge, rect.y, rect.h, work, scale)
}

pub fn animation_point(from: Point, to: Point, elapsed: Duration, duration: Duration) -> Point {
    let total = duration.as_secs_f64().max(f64::EPSILON);
    let t = (elapsed.as_secs_f64() / total).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(3);
    Point {
        x: from.x + ((to.x - from.x) as f64 * eased).round() as i32,
        y: from.y + ((to.y - from.y) as f64 * eased).round() as i32,
    }
}

fn monitor_from_tauri(monitor: &tauri::Monitor) -> MonitorInfo {
    let pos = monitor.position();
    let size = monitor.size();
    let work = monitor.work_area();
    let bounds = Rect {
        x: pos.x,
        y: pos.y,
        w: size.width as i32,
        h: size.height as i32,
    };
    let id = monitor
        .name()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("display:{}:{}:{}:{}", bounds.x, bounds.y, bounds.w, bounds.h));
    MonitorInfo {
        id,
        bounds,
        work: Rect {
            x: work.position.x,
            y: work.position.y,
            w: work.size.width as i32,
            h: work.size.height as i32,
        },
        scale: monitor.scale_factor().max(0.5),
    }
}

fn available_monitors(win: &WebviewWindow) -> Vec<MonitorInfo> {
    win.available_monitors()
        .map(|list| list.iter().map(monitor_from_tauri).collect())
        .unwrap_or_default()
}

fn primary_monitor(win: &WebviewWindow) -> Option<MonitorInfo> {
    win.primary_monitor()
        .ok()
        .flatten()
        .map(|m| monitor_from_tauri(&m))
}

fn resolve_monitor(win: &WebviewWindow, stored_id: Option<&str>) -> (MonitorInfo, bool) {
    let list = available_monitors(win);
    if let Some(id) = stored_id {
        if let Some(found) = list.iter().find(|m| m.id == id) {
            return (found.clone(), true);
        }
    }
    if let Some(primary) = primary_monitor(win) {
        if let Some(found) = list.iter().find(|m| m.id == primary.id) {
            return (found.clone(), stored_id.is_none());
        }
        return (primary, stored_id.is_none());
    }
    if let Ok(Some(current)) = win.current_monitor() {
        let info = monitor_from_tauri(&current);
        if let Some(found) = list.iter().find(|m| m.id == info.id) {
            return (found.clone(), stored_id.is_none());
        }
        return (info, stored_id.is_none());
    }
    if let Some(first) = list.first() {
        return (first.clone(), stored_id.is_none());
    }
    (
        MonitorInfo {
            id: "primary".to_string(),
            bounds: Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
            work: Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1040,
            },
            scale: 1.0,
        },
        stored_id.is_none(),
    )
}

fn monitor_for_point(win: &WebviewWindow, point: Point) -> MonitorInfo {
    let list = available_monitors(win);
    if let Some(found) = list.iter().find(|m| m.bounds.contains(point)) {
        return found.clone();
    }
    if let Some(found) = list.iter().min_by_key(|m| {
        let cx = m.bounds.x as i64 + m.bounds.w as i64 / 2;
        let cy = m.bounds.y as i64 + m.bounds.h as i64 / 2;
        let dx = cx - point.x as i64;
        let dy = cy - point.y as i64;
        dx * dx + dy * dy
    }) {
        return found.clone();
    }
    resolve_monitor(win, None).0
}

fn monitor_for_window(win: &WebviewWindow) -> MonitorInfo {
    if let Ok(Some(current)) = win.current_monitor() {
        let info = monitor_from_tauri(&current);
        let list = available_monitors(win);
        if let Some(found) = list.iter().find(|m| m.id == info.id) {
            return found.clone();
        }
        return info;
    }
    resolve_monitor(win, None).0
}

fn window_rect(win: &WebviewWindow) -> Result<Rect, String> {
    let pos = win.inner_position().map_err(|e| e.to_string())?;
    let size = win.inner_size().map_err(|e| e.to_string())?;
    Ok(Rect {
        x: pos.x,
        y: pos.y,
        w: size.width as i32,
        h: size.height as i32,
    })
}

fn cursor_point(win: &WebviewWindow) -> Result<Point, String> {
    let c = win.cursor_position().map_err(|e| e.to_string())?;
    Ok(Point {
        x: c.x.round() as i32,
        y: c.y.round() as i32,
    })
}

fn set_position(win: &WebviewWindow, point: Point) -> Result<(), String> {
    win.set_position(tauri::Position::Physical(PhysicalPosition {
        x: point.x,
        y: point.y,
    }))
    .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn left_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // VK_LBUTTON = 0x01; the high bit means the physical button is down.
    unsafe { (GetAsyncKeyState(0x01) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
fn left_button_down() -> bool {
    false
}

fn note_error(s: &mut DockState, message: impl Into<String>) {
    let message = message.into();
    log_event(&format!("ERROR {message}"));
    s.last_error = Some(message);
}

fn persist_geometry(
    s: &DockState,
    floating: Option<Point>,
) -> Result<(), String> {
    update_config(|cfg| {
        match floating {
            Some(p) => {
                cfg.float_x = Some(p.x);
                cfg.float_y = Some(p.y);
                cfg.x = None;
                cfg.y = None;
                cfg.edge_dock = None;
                cfg.dock_monitor = None;
                cfg.dock_y = None;
            }
            None => {
                cfg.float_x = None;
                cfg.float_y = None;
                cfg.x = None;
                cfg.y = None;
                cfg.edge_dock = s.edge.map(|e| e.as_str().to_string());
                cfg.dock_monitor = s.monitor.as_ref().map(|m| m.id.clone());
                cfg.dock_y = Some(s.anchor_y);
            }
        }
        Ok(())
    })
    .map(|_| ())
}

fn start_animation(s: &mut DockState, from: Point, to: Point, now: Instant) {
    s.animation = Some(Animation {
        from,
        to,
        started: now,
        duration: ANIMATION_DURATION,
    });
}

fn current_rect_or_default(win: &WebviewWindow, s: &DockState) -> Rect {
    window_rect(win).unwrap_or_else(|_| {
        let m = s.monitor.clone().unwrap_or(MonitorInfo {
            id: "primary".to_string(),
            bounds: Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
            work: Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1040,
            },
            scale: 1.0,
        });
        Rect {
            x: m.work.x,
            y: m.work.y,
            w: px(200.0, m.scale),
            h: px(74.0, m.scale),
        }
    })
}

pub fn initialize(app: &AppHandle, shared: &DockShared) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let cfg = read_config();
    let companion = cfg.skin == "deepy";
    if companion {
        // Deepy's persisted free position is the corner of its small stage,
        // not of the classic 200 DIP card. Size first so clamping/migration
        // below uses the geometry that will actually be shown.
        let _ = win.set_size(tauri::Size::Logical(tauri::LogicalSize {
            width: COMPANION_REST_W_DIP,
            height: COMPACT_HEIGHT_DIP,
        }));
    }
    log_event(&format!(
        "startup version={} config={}",
        env!("CARGO_PKG_VERSION"),
        crate::config_path().to_string_lossy()
    ));
    let mut s = match shared.0.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    s.companion = companion;
    s.companion_right = None;
    let rect = current_rect_or_default(&win, &s);
    if let Some(edge) = cfg.edge_dock.as_deref().and_then(DockEdge::parse) {
        let (monitor, matched) = resolve_monitor(&win, cfg.dock_monitor.as_deref());
        let default_anchor = monitor.work.y + px(12.0, monitor.scale);
        let anchor_y = if matched {
            cfg.dock_y.unwrap_or(default_anchor)
        } else {
            default_anchor
        };
        let target = if companion {
            shown_position(edge, monitor.work, rect.w, rect.h, anchor_y, monitor.scale)
        } else {
            hidden_position(edge, monitor.work, rect.w, rect.h, anchor_y, monitor.scale)
        };
        if let Err(e) = set_position(&win, target) {
            note_error(&mut s, format!("restore dock position failed: {e}"));
            let clamp = clamp_window_to_work(rect, monitor.work);
            let _ = set_position(&win, clamp);
            s.phase = DockPhase::Floating;
        } else {
            s.phase = if companion { DockPhase::DockedShown } else { DockPhase::DockedHidden };
            s.edge = Some(edge);
            s.anchor_y = clamp_y(anchor_y, rect.h, monitor.work);
        }
        s.monitor = Some(monitor);
        s.reveal_armed = false;
        s.hide_since = None;
        s.animation = None;
        if s.phase == DockPhase::DockedHidden {
            if let Err(e) = persist_geometry(&s, None) {
                note_error(&mut s, format!("persist restored dock failed: {e}"));
            }
            log_event(&format!("restore hidden edge={}", edge.as_str()));
        } else if companion {
            if let Err(e) = persist_geometry(&s, None) {
                note_error(&mut s, format!("persist companion dock failed: {e}"));
            }
            log_event(&format!("restore companion edge={}", edge.as_str()));
        }
    } else if companion && cfg.float_x.is_none() && cfg.float_y.is_none() {
        // A new Deepy has no classic geometry to inherit. Its home is resting
        // at the right edge; dragging can later place it freely or dock left.
        let monitor = monitor_for_window(&win);
        let edge = DockEdge::Right;
        let anchor_y = monitor.work.y + px(12.0, monitor.scale);
        let target = shown_position(edge, monitor.work, rect.w, rect.h, anchor_y, monitor.scale);
        if let Err(e) = set_position(&win, target) {
            note_error(&mut s, format!("place companion failed: {e}"));
        }
        s.phase = DockPhase::DockedShown;
        s.edge = Some(edge);
        s.anchor_y = clamp_y(anchor_y, rect.h, monitor.work);
        s.monitor = Some(monitor);
        s.reveal_armed = true;
        s.hide_since = None;
        s.animation = None;
        if let Err(e) = persist_geometry(&s, None) {
            note_error(&mut s, format!("persist companion home failed: {e}"));
        }
        log_event("restore companion edge=right");
    } else {
        let monitor;
        let target;
        if let (Some(x), Some(y)) = (cfg.float_x, cfg.float_y) {
            monitor = monitor_for_point(&win, Point { x, y });
            let clamped = clamp_window_to_work(
                Rect {
                    x,
                    y,
                    w: rect.w,
                    h: rect.h,
                },
                monitor.work,
            );
            target = clamped;
        } else if let (Some(x), Some(y)) = (cfg.x, cfg.y) {
            if x > 2.0 && y > 2.0 {
                let _ = win.set_position(tauri::Position::Logical(tauri::LogicalPosition {
                    x,
                    y,
                }));
                let moved = current_rect_or_default(&win, &s);
                monitor = monitor_for_point(
                    &win,
                    Point {
                        x: moved.x + moved.w / 2,
                        y: moved.y + moved.h / 2,
                    },
                );
                target = clamp_window_to_work(moved, monitor.work);
            } else {
                monitor = monitor_for_window(&win);
                target = clamp_window_to_work(rect, monitor.work);
            }
        } else {
            monitor = monitor_for_window(&win);
            target = clamp_window_to_work(
                Rect {
                    x: monitor.work.right() - rect.w - px(12.0, monitor.scale),
                    y: monitor.work.y + px(12.0, monitor.scale),
                    w: rect.w,
                    h: rect.h,
                },
                monitor.work,
            );
        }
        if let Err(e) = set_position(&win, target) {
            note_error(&mut s, format!("place floating window failed: {e}"));
        }
        s.phase = DockPhase::Floating;
        s.edge = None;
        s.anchor_y = target.y;
        if companion {
            let rest = Rect { x: target.x, y: target.y, w: rect.w, h: rect.h };
            s.companion_right = if floating_companion_opens_left(rest, monitor.work, monitor.scale) {
                Some(rest.right())
            } else { None };
        }
        s.monitor = Some(monitor);
        s.reveal_armed = true;
        s.hide_since = None;
        s.animation = None;
        if let Err(e) = persist_geometry(&s, Some(target)) {
            note_error(&mut s, format!("persist floating position failed: {e}"));
        }
    }
    emit_state(app, &s);
}

pub fn spawn_loop(app: AppHandle, shared: DockShared) {
    thread::spawn(move || loop {
        thread::sleep(TICK);
        let Some(win) = app.get_webview_window("main") else {
            break;
        };
        tick(&app, &win, &shared);
    });
}

fn tick(app: &AppHandle, win: &WebviewWindow, shared: &DockShared) {
    let mut s = match shared.0.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if s.tray_hidden {
        return;
    }
    let now = Instant::now();
    let cursor = match cursor_point(win) {
        Ok(p) => p,
        Err(_) => return,
    };

    if s.dragging {
        if left_button_down() {
            return;
        }
        s.dragging = false;
        let rect = match window_rect(win) {
            Ok(r) => r,
            Err(e) => {
                note_error(&mut s, format!("read window rect after drag: {e}"));
                return;
            }
        };
        finish_drag(app, win, &mut s, rect, cursor);
        return;
    }

    if let Some(anim) = s.animation.clone() {
        let elapsed = now.saturating_duration_since(anim.started);
        let point = animation_point(anim.from, anim.to, elapsed, anim.duration);
        if let Err(e) = set_position(win, point) {
            note_error(&mut s, format!("animate dock position: {e}"));
            s.animation = None;
        } else if elapsed >= anim.duration {
            s.animation = None;
            if let Err(e) = set_position(win, anim.to) {
                note_error(&mut s, format!("commit dock animation: {e}"));
            }
        }
        return;
    }

    update_companion_hover(app, win, &mut s, cursor);

    match s.phase {
        DockPhase::Floating => {}
        DockPhase::DockedShown => {
            let Some(edge) = s.edge else {
                return;
            };
            let (monitor, _) = resolve_monitor(
                win,
                s.monitor.as_ref().map(|m| m.id.as_str()),
            );
            let rect = match window_rect(win) {
                Ok(r) => r,
                Err(e) => {
                    note_error(&mut s, format!("read shown rect: {e}"));
                    return;
                }
            };
            let expected = shown_position(
                edge,
                monitor.work,
                rect.w,
                rect.h,
                s.anchor_y,
                monitor.scale,
            );
            if rect.x != expected.x || rect.y != expected.y {
                if let Err(e) = set_position(win, expected) {
                    note_error(&mut s, format!("re-anchor shown window: {e}"));
                }
            }
            s.monitor = Some(monitor.clone());
            let active = pointer_keeps_shown(cursor, rect, edge, monitor.work, monitor.scale);
            if s.ui_blocked || s.companion || active {
                s.hide_since = None;
                s.collapse_requested_at = None;
            } else if let Some(since) = s.hide_since {
                if now.saturating_duration_since(since) >= HIDE_DELAY {
                    if exceeds_compact_height(rect.h, monitor.scale) {
                        // Never hide an expanded panel: it would leave a tall
                        // rail. Ask the frontend to collapse first; the resize
                        // re-anchors the compact window, and a later tick hides it.
                        let ask = s.collapse_requested_at.map_or(true, |at| {
                            now.saturating_duration_since(at) >= Duration::from_millis(250)
                        });
                        if ask {
                            s.collapse_requested_at = Some(now);
                            let _ = app.emit("dock-collapse-request", ());
                        }
                        return;
                    }
                    s.collapse_requested_at = None;
                    let target = hidden_position(
                        edge,
                        monitor.work,
                        rect.w,
                        rect.h,
                        s.anchor_y,
                        monitor.scale,
                    );
                    s.phase = DockPhase::DockedHidden;
                    s.hide_since = None;
                    s.reveal_armed = true;
                    start_animation(&mut s, Point { x: rect.x, y: rect.y }, target, now);
                    emit_state(app, &s);
                    log_event(&format!("hide edge={}", edge.as_str()));
                }
            } else {
                s.hide_since = Some(now);
            }
        }
        DockPhase::DockedHidden => {
            let Some(edge) = s.edge else {
                return;
            };
            let (monitor, _) = resolve_monitor(
                win,
                s.monitor.as_ref().map(|m| m.id.as_str()),
            );
            let rect = match window_rect(win) {
                Ok(r) => r,
                Err(e) => {
                    note_error(&mut s, format!("read hidden rect: {e}"));
                    return;
                }
            };
            let expected = hidden_position(
                edge,
                monitor.work,
                rect.w,
                rect.h,
                s.anchor_y,
                monitor.scale,
            );
            if rect.x != expected.x || rect.y != expected.y {
                if let Err(e) = set_position(win, expected) {
                    note_error(&mut s, format!("maintain hidden position: {e}"));
                }
            }
            s.monitor = Some(monitor.clone());
            let in_zone = pointer_in_reveal_band(
                cursor,
                edge,
                rect.y,
                rect.h,
                monitor.work,
                monitor.scale,
            );
            if !in_zone {
                s.reveal_armed = true;
            }
            if s.reveal_armed && in_zone && !s.ui_blocked {
                let target = shown_position(
                    edge,
                    monitor.work,
                    rect.w,
                    rect.h,
                    s.anchor_y,
                    monitor.scale,
                );
                s.phase = DockPhase::DockedShown;
                s.hide_since = None;
                s.collapse_requested_at = None;
                s.reveal_armed = true;
                start_animation(&mut s, Point { x: rect.x, y: rect.y }, target, now);
                emit_state(app, &s);
                log_event(&format!("reveal edge={}", edge.as_str()));
            }
        }
    }
}

fn finish_drag(
    app: &AppHandle,
    win: &WebviewWindow,
    s: &mut DockState,
    rect: Rect,
    cursor: Point,
) {
    let monitor = monitor_for_point(win, cursor);
    if s.companion {
        // Re-arm native hover after the move loop. The next tick can then
        // bring the balance bubble back once the pet is resting under the
        // cursor, without relying on a synthetic DOM pointer event.
        s.companion_hovered = false;
        if let Some(edge) = snap_edge(rect, cursor, &monitor) {
            let anchor_y = clamp_y(rect.y, rect.h, monitor.work);
            let target = shown_position(
                edge,
                monitor.work,
                rect.w,
                rect.h,
                anchor_y,
                monitor.scale,
            );
            s.phase = DockPhase::DockedShown;
            s.edge = Some(edge);
            s.companion_right = None;
            s.monitor = Some(monitor);
            s.anchor_y = anchor_y;
            s.reveal_armed = true;
            s.hide_since = None;
            s.collapse_requested_at = None;
            s.animation = None;
            if let Err(e) = set_position(win, target) {
                note_error(s, format!("place companion at edge failed: {e}"));
            }
            if let Err(e) = persist_geometry(s, None) {
                note_error(s, format!("persist companion dock failed: {e}"));
            }
            emit_state(app, s);
            log_event(&format!("companion dock edge={} y={anchor_y}", edge.as_str()));
        } else {
            let target = clamp_window_to_work(rect, monitor.work);
            s.phase = DockPhase::Floating;
            s.edge = None;
            let rest_rect = Rect { x: target.x, y: target.y, w: rect.w, h: rect.h };
            s.companion_right = if floating_companion_opens_left(rest_rect, monitor.work, monitor.scale) {
                Some(rest_rect.right())
            } else { None };
            s.monitor = Some(monitor);
            s.anchor_y = target.y;
            s.reveal_armed = true;
            s.hide_since = None;
            s.collapse_requested_at = None;
            s.animation = None;
            if let Err(e) = set_position(win, target) {
                note_error(s, format!("place floating companion after drag: {e}"));
            }
            if let Err(e) = persist_geometry(s, Some(target)) {
                note_error(s, format!("persist floating companion failed: {e}"));
            }
            emit_state(app, s);
            log_event(&format!("companion float x={} y={}", target.x, target.y));
        }
        return;
    }
    if let Some(edge) = snap_edge(rect, cursor, &monitor) {
        let anchor_y = clamp_y(rect.y, rect.h, monitor.work);
        let target = hidden_position(
            edge,
            monitor.work,
            rect.w,
            rect.h,
            anchor_y,
            monitor.scale,
        );
        s.phase = DockPhase::DockedHidden;
        s.edge = Some(edge);
        s.monitor = Some(monitor);
        s.anchor_y = anchor_y;
        s.reveal_armed = false;
        s.hide_since = None;
        s.collapse_requested_at = None;
        s.animation = None;
        if let Err(e) = set_position(win, target) {
            note_error(s, format!("snap hidden position failed: {e}"));
        }
        if let Err(e) = persist_geometry(s, None) {
            note_error(s, format!("persist dock failed: {e}"));
        }
        emit_state(app, s);
        log_event(&format!("dock edge={} y={anchor_y}", edge.as_str()));
    } else {
        let target = clamp_window_to_work(rect, monitor.work);
        s.phase = DockPhase::Floating;
        s.edge = None;
        s.monitor = Some(monitor);
        s.anchor_y = target.y;
        s.reveal_armed = true;
        s.hide_since = None;
        s.collapse_requested_at = None;
        s.animation = None;
        if let Err(e) = set_position(win, target) {
            note_error(s, format!("place floating window after drag: {e}"));
        }
        if let Err(e) = persist_geometry(s, Some(target)) {
            note_error(s, format!("persist floating position failed: {e}"));
        }
        emit_state(app, s);
        log_event(&format!("undock x={} y={}", target.x, target.y));
    }
}

pub fn reanchor_after_resize(
    app: &AppHandle,
    shared: &DockShared,
    win: &WebviewWindow,
) -> Result<(), String> {
    let mut s = match shared.0.lock() {
        Ok(g) => g,
        Err(_) => return Err("dock state lock poisoned".to_string()),
    };
    if s.tray_hidden || s.dragging {
        return Ok(());
    }
    let rect = window_rect(win)?;
    let (monitor, _) = resolve_monitor(win, s.monitor.as_ref().map(|m| m.id.as_str()));
    let target = match s.phase {
        DockPhase::DockedShown => {
            let Some(edge) = s.edge else { return Ok(()); };
            shown_position(
                edge,
                monitor.work,
                rect.w,
                rect.h,
                s.anchor_y,
                monitor.scale,
            )
        }
        DockPhase::DockedHidden => {
            let Some(edge) = s.edge else { return Ok(()); };
            hidden_position(
                edge,
                monitor.work,
                rect.w,
                rect.h,
                s.anchor_y,
                monitor.scale,
            )
        }
        DockPhase::Floating => {
            // The card keeps its top-left corner when it grows, except near the
            // right/bottom work-area edges where a modal or menu would clip.
            let mut free = rect;
            if s.companion {
                if let Some(right) = s.companion_right {
                    // Right-side floating Deepy: keep its whale still while
                    // the transparent stage grows/shrinks leftward.
                    free.x = right.saturating_sub(rect.w);
                }
            }
            let target = clamp_window_to_work(free, monitor.work);
            if s.companion && s.companion_right.is_some() {
                s.companion_right = Some(target.x.saturating_add(rect.w));
            }
            s.monitor = Some(monitor);
            s.anchor_y = target.y;
            s.animation = None;
            set_position(win, target)?;
            emit_state(app, &s);
            return Ok(());
        }
    };
    s.monitor = Some(monitor);
    s.animation = None;
    set_position(win, target)?;
    emit_state(app, &s);
    Ok(())
}

#[tauri::command]
pub async fn start_dragging(app: AppHandle, dock: State<'_, DockShared>) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    {
        let mut s = dock
            .0
            .lock()
            .map_err(|_| "dock state lock poisoned".to_string())?;
        if s.tray_hidden {
            return Err("window is hidden in tray".to_string());
        }
        s.dragging = true;
        s.animation = None;
        s.hide_since = None;
        s.collapse_requested_at = None;
        s.ui_blocked = false;
    }
    if let Err(e) = win.start_dragging() {
        if let Ok(mut s) = dock.0.lock() {
            s.dragging = false;
        }
        return Err(e.to_string());
    }
    Ok(())
}

#[tauri::command]
pub async fn get_dock_state(dock: State<'_, DockShared>) -> Result<DockSnapshot, String> {
    let s = dock
        .0
        .lock()
        .map_err(|_| "dock state lock poisoned".to_string())?;
    Ok(snapshot(&s))
}

/// Cursor in CSS viewport coordinates. Used only when opening an auxiliary
/// menu: a right-docked window shifts left as it grows, so the original
/// clientX/clientY captured by the webview would point at the wrong place.
#[derive(Debug, Clone, Serialize)]
pub struct ViewportPoint {
    pub x: f64,
    pub y: f64,
}

#[tauri::command]
pub fn get_cursor_viewport(app: AppHandle) -> Result<ViewportPoint, String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let cursor = cursor_point(&win)?;
    let rect = window_rect(&win)?;
    let scale = win.scale_factor().map_err(|e| e.to_string())?.max(0.5);
    Ok(ViewportPoint {
        x: f64::from(cursor.x - rect.x) / scale,
        y: f64::from(cursor.y - rect.y) / scale,
    })
}

#[tauri::command]
pub async fn dock_to(
    app: AppHandle,
    dock: State<'_, DockShared>,
    edge: String,
) -> Result<(), String> {
    let edge = DockEdge::parse(&edge).ok_or("edge must be left or right")?;
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let now = Instant::now();
    let mut s = dock
        .0
        .lock()
        .map_err(|_| "dock state lock poisoned".to_string())?;
    let rect = window_rect(&win)?;
    let monitor = monitor_for_window(&win);
    let anchor_y = clamp_y(rect.y, rect.h, monitor.work);
    let target = shown_position(
        edge,
        monitor.work,
        rect.w,
        rect.h,
        anchor_y,
        monitor.scale,
    );
    s.phase = DockPhase::DockedShown;
    s.edge = Some(edge);
    if s.companion {
        s.companion_right = None;
    }
    s.monitor = Some(monitor);
    s.anchor_y = anchor_y;
    s.dragging = false;
    s.tray_hidden = false;
    s.reveal_armed = true;
    s.hide_since = None;
    s.collapse_requested_at = None;
    let _ = win.show();
    start_animation(&mut s, Point { x: rect.x, y: rect.y }, target, now);
    if let Err(e) = persist_geometry(&s, None) {
        note_error(&mut s, format!("persist manual dock failed: {e}"));
    }
    emit_state(&app, &s);
    log_event(&format!("manual dock edge={}", edge.as_str()));
    Ok(())
}

#[tauri::command]
pub async fn undock(app: AppHandle, dock: State<'_, DockShared>) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let rect = window_rect(&win)?;
    let mut s = dock
        .0
        .lock()
        .map_err(|_| "dock state lock poisoned".to_string())?;
    let monitor = monitor_for_window(&win);
    let base = if let Some(anim) = &s.animation {
        anim.to
    } else if s.phase == DockPhase::DockedHidden {
        s.edge.map_or(Point { x: rect.x, y: rect.y }, |edge| {
            shown_position(
                edge,
                monitor.work,
                rect.w,
                rect.h,
                s.anchor_y,
                monitor.scale,
            )
        })
    } else {
        Point {
            x: rect.x,
            y: rect.y,
        }
    };
    let target = clamp_window_to_work(
        Rect {
            x: base.x,
            y: base.y,
            w: rect.w,
            h: rect.h,
        },
        monitor.work,
    );
    s.phase = DockPhase::Floating;
    s.edge = None;
    s.anchor_y = target.y;
    if s.companion {
        let rest = Rect {
            x: target.x,
            y: target.y,
            w: rect.w,
            h: rect.h,
        };
        s.companion_right = if floating_companion_opens_left(rest, monitor.work, monitor.scale) {
            Some(rest.right())
        } else {
            None
        };
    }
    s.monitor = Some(monitor);
    s.dragging = false;
    s.tray_hidden = false;
    s.reveal_armed = true;
    s.hide_since = None;
    s.collapse_requested_at = None;
    s.animation = None;
    let _ = win.show();
    if let Err(e) = set_position(&win, target) {
        note_error(&mut s, format!("place floating window on undock: {e}"));
    }
    if let Err(e) = persist_geometry(&s, Some(target)) {
        note_error(&mut s, format!("persist undock failed: {e}"));
    }
    emit_state(&app, &s);
    log_event(&format!("manual undock x={} y={}", target.x, target.y));
    Ok(())
}

#[tauri::command]
pub async fn set_companion_mode(
    app: AppHandle,
    dock: State<'_, DockShared>,
    enabled: bool,
) -> Result<(), String> {
    let win = app.get_webview_window("main").ok_or("main window missing")?;
    let mut s = dock
        .0
        .lock()
        .map_err(|_| "dock state lock poisoned".to_string())?;
    if !enabled {
        if s.companion {
            s.companion = false;
            s.companion_hovered = false;
            s.companion_right = None;
            s.reveal_armed = true;
            s.hide_since = None;
            s.animation = None;
            emit_state(&app, &s);
            log_event("companion disabled");
        }
        return Ok(());
    }
    if s.companion {
        return Ok(());
    }

    // Switching from the classic card to its companion skin. Keep an existing
    // dock side; a card floating right next to an edge naturally snaps there.
    let actual = window_rect(&win)?;
    let monitor = monitor_for_window(&win);
    let rest_rect = Rect {
        x: actual.x,
        y: actual.y,
        w: px(COMPANION_REST_W_DIP, monitor.scale).max(1),
        h: actual.h,
    };
    let edge = match s.phase {
        DockPhase::DockedHidden | DockPhase::DockedShown => s.edge,
        DockPhase::Floating => {
            let probe = Rect { x: rest_rect.x, y: rest_rect.y, w: actual.w, h: actual.h };
            snap_edge(probe, cursor_point(&win).unwrap_or(Point::default()), &monitor)
        }
    };
    s.companion = true;
    s.companion_hovered = false;
    s.companion_right = None;
    s.dragging = false;
    s.hide_since = None;
    s.collapse_requested_at = None;
    s.animation = None;
    s.reveal_armed = true;
    s.tray_hidden = false;
    let _ = win.show();

    if let Some(edge) = edge {
        let anchor_y = clamp_y(actual.y, actual.h, monitor.work);
        let target = shown_position(
            edge,
            monitor.work,
            actual.w,
            actual.h,
            anchor_y,
            monitor.scale,
        );
        s.phase = DockPhase::DockedShown;
        s.edge = Some(edge);
        s.anchor_y = clamp_y(anchor_y, actual.h, monitor.work);
        s.monitor = Some(monitor);
        if let Err(e) = set_position(&win, target) {
            note_error(&mut s, format!("place companion on enable: {e}"));
        }
        if let Err(e) = persist_geometry(&s, None) {
            note_error(&mut s, format!("persist companion dock on enable: {e}"));
        }
        emit_state(&app, &s);
        log_event(&format!("companion enable dock edge={}", edge.as_str()));
    } else {
        let target = clamp_window_to_work(actual, monitor.work);
        s.phase = DockPhase::Floating;
        s.edge = None;
        s.anchor_y = target.y;
        let rest = Rect { x: target.x, y: target.y, w: rest_rect.w, h: actual.h };
        s.companion_right = if floating_companion_opens_left(rest, monitor.work, monitor.scale) {
            Some(rest.right())
        } else { None };
        s.monitor = Some(monitor);
        if let Err(e) = set_position(&win, target) {
            note_error(&mut s, format!("place floating companion on enable: {e}"));
        }
        if let Err(e) = persist_geometry(&s, Some(target)) {
            note_error(&mut s, format!("persist floating companion on enable: {e}"));
        }
        emit_state(&app, &s);
        log_event(&format!("companion enable float x={} y={}", target.x, target.y));
    }
    Ok(())
}

#[tauri::command]
pub async fn set_ui_blocked(
    app: AppHandle,
    dock: State<'_, DockShared>,
    blocked: bool,
) -> Result<(), String> {
    let mut s = dock
        .0
        .lock()
        .map_err(|_| "dock state lock poisoned".to_string())?;
    if s.ui_blocked != blocked {
        s.ui_blocked = blocked;
        if blocked {
            s.hide_since = None;
            s.collapse_requested_at = None;
        } else if s.phase == DockPhase::DockedShown {
            s.hide_since = Some(Instant::now());
        }
        emit_state(&app, &s);
    }
    Ok(())
}

pub(crate) fn handle_tray_click(app: &AppHandle, shared: &DockShared, win: &WebviewWindow) {
    let mut s = match shared.0.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if s.tray_hidden {
        s.tray_hidden = false;
        s.dragging = false;
        let _ = win.show();
        if s.phase == DockPhase::DockedHidden {
            let rect = current_rect_or_default(win, &s);
            let monitor = resolve_monitor(win, s.monitor.as_ref().map(|m| m.id.as_str())).0;
            if let Some(edge) = s.edge {
                let target = shown_position(
                    edge,
                    monitor.work,
                    rect.w,
                    rect.h,
                    s.anchor_y,
                    monitor.scale,
                );
                set_position(win, target).or_else(|e| {
                    note_error(&mut s, format!("reveal from tray: {e}"));
                    Err(e)
                }).ok();
                s.phase = DockPhase::DockedShown;
                s.hide_since = None;
                s.collapse_requested_at = None;
                s.reveal_armed = true;
                s.monitor = Some(monitor);
            }
        }
        let _ = win.set_focus();
        emit_state(app, &s);
    } else {
        s.tray_hidden = true;
        s.dragging = false;
        s.animation = None;
        s.hide_since = None;
        s.collapse_requested_at = None;
        let _ = win.hide();
        emit_state(app, &s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(x: i32, y: i32, w: i32, h: i32, scale: f64) -> MonitorInfo {
        MonitorInfo {
            id: "test".to_string(),
            bounds: Rect { x, y, w, h },
            work: Rect {
                x,
                y,
                w,
                h: h - 72,
            },
            scale,
        }
    }

    #[test]
    fn hidden_and_shown_positions_scale_with_dpi() {
        let work = Rect {
            x: 0,
            y: 0,
            w: 2560,
            h: 1528,
        };
        assert_eq!(
            hidden_position(DockEdge::Right, work, 300, 111, 265, 1.5),
            Point { x: 2536, y: 265 }
        );
        assert_eq!(
            shown_position(DockEdge::Right, work, 300, 111, 265, 1.5),
            Point { x: 2251, y: 265 }
        );
        assert_eq!(
            hidden_position(DockEdge::Left, work, 300, 111, 265, 1.5),
            Point { x: -276, y: 265 }
        );
        assert_eq!(
            shown_position(DockEdge::Left, work, 300, 111, 265, 1.5),
            Point { x: 9, y: 265 }
        );
        assert_eq!(
            hidden_position(DockEdge::Right, work, 224, 196, 265, 2.0),
            Point { x: 2528, y: 265 }
        );
    }

    #[test]
    fn negative_origin_monitor_and_vertical_clamp() {
        let m = mon(-1920, -200, 1920, 1040, 1.25);
        assert_eq!(
            hidden_position(DockEdge::Left, m.work, 250, 93, -150, m.scale),
            Point { x: -2150, y: -150 }
        );
        assert_eq!(
            hidden_position(DockEdge::Right, m.work, 250, 93, 5000, m.scale),
            Point { x: -20, y: 675 }
        );
        assert_eq!(clamp_y(-999, 93, m.work), -200);
        assert_eq!(clamp_y(5000, 93, m.work), 675);
        assert_eq!(
            clamp_window_to_work(
                Rect {
                    x: -5000,
                    y: 9000,
                    w: 250,
                    h: 93
                },
                m.work
            ),
            Point { x: -1920, y: 675 }
        );
    }

    #[test]
    fn snap_threshold_is_logical_and_chooses_nearer_edge() {
        let m = mon(0, 0, 2560, 1600, 1.5);
        let cur = Point { x: 300, y: 300 };
        assert_eq!(
            snap_edge(
                Rect {
                    x: 135,
                    y: 300,
                    w: 300,
                    h: 111
                },
                cur,
                &m
            ),
            Some(DockEdge::Left)
        );
        assert_eq!(
            snap_edge(
                Rect {
                    x: 136,
                    y: 300,
                    w: 300,
                    h: 111
                },
                cur,
                &m
            ),
            None
        );
        assert_eq!(
            snap_edge(
                Rect {
                    x: 2125,
                    y: 300,
                    w: 300,
                    h: 111
                },
                Point { x: 2400, y: 300 },
                &m
            ),
            Some(DockEdge::Right)
        );
        let tiny = mon(-100, 0, 150, 100, 1.0);
        assert_eq!(
            snap_edge(
                Rect {
                    x: -100,
                    y: 0,
                    w: 150,
                    h: 30
                },
                Point { x: -10, y: 10 },
                &tiny
            ),
            Some(DockEdge::Right)
        );
    }

    #[test]
    fn reveal_band_is_tied_to_widget_height() {
        let m = mon(0, 0, 2560, 1600, 1.5);
        let edge = DockEdge::Right;
        let hidden = Rect {
            x: 2536,
            y: 300,
            w: 300,
            h: 111,
        };
        assert!(pointer_in_reveal_band(
            Point { x: 2555, y: 350 },
            edge,
            hidden.y,
            hidden.h,
            m.work,
            m.scale
        ));
        assert!(!pointer_in_reveal_band(
            Point { x: 2555, y: 50 },
            edge,
            hidden.y,
            hidden.h,
            m.work,
            m.scale
        ));
        assert!(!pointer_in_reveal_band(
            Point { x: 2500, y: 350 },
            edge,
            hidden.y,
            hidden.h,
            m.work,
            m.scale
        ));
        assert!(pointer_in_reveal_band(
            Point { x: 2555, y: 288 },
            edge,
            hidden.y,
            hidden.h,
            m.work,
            m.scale
        ));

        let shown = Rect {
            x: 2251,
            y: 300,
            w: 300,
            h: 111,
        };
        assert!(pointer_keeps_shown(
            Point { x: 2300, y: 350 },
            shown,
            edge,
            m.work,
            m.scale
        ));
        assert!(pointer_keeps_shown(
            Point { x: 2555, y: 350 },
            shown,
            edge,
            m.work,
            m.scale
        ));
        assert!(!pointer_keeps_shown(
            Point { x: 2000, y: 350 },
            shown,
            edge,
            m.work,
            m.scale
        ));
        assert!(!pointer_keeps_shown(
            Point { x: 2555, y: 50 },
            shown,
            edge,
            m.work,
            m.scale
        ));
    }

    #[test]
    fn reveal_band_mirrors_on_left_negative_monitor() {
        let m = mon(-1920, 0, 1920, 1080, 1.0);
        let hidden = Rect {
            x: -1920 - 200 + 16,
            y: 200,
            w: 200,
            h: 74,
        };
        assert!(pointer_in_reveal_band(
            Point { x: -1910, y: 220 },
            DockEdge::Left,
            hidden.y,
            hidden.h,
            m.work,
            m.scale
        ));
        assert!(!pointer_in_reveal_band(
            Point { x: -1850, y: 220 },
            DockEdge::Left,
            hidden.y,
            hidden.h,
            m.work,
            m.scale
        ));
    }

    #[test]
    fn animation_reaches_exact_target_and_is_monotonic() {
        let from = Point { x: 2200, y: 300 };
        let to = Point { x: 2550, y: 300 };
        let total = Duration::from_millis(140);
        assert_eq!(animation_point(from, to, Duration::ZERO, total), from);
        let mid = animation_point(from, to, Duration::from_millis(70), total);
        assert!(mid.x > from.x && mid.x < to.x);
        let quarter = animation_point(from, to, Duration::from_millis(35), total);
        assert!(quarter.x > from.x);
        assert_eq!(animation_point(from, to, total, total), to);
        assert_eq!(
            animation_point(from, to, Duration::from_secs(1), total),
            to
        );
    }

    #[test]
    fn only_expanded_height_requires_collapse_before_hide() {
        // 150% DPI: compact 74 DIP -> 111 px, expanded 196 DIP -> 294 px.
        assert!(!exceeds_compact_height(111, 1.5));
        assert!(exceeds_compact_height(294, 1.5));
        // Allow a couple of pixels for platform rounding at other scales.
        assert!(!exceeds_compact_height(93, 1.25));
        assert!(exceeds_compact_height(245, 1.25));
        assert!(!exceeds_compact_height(74, 1.0));
        assert!(exceeds_compact_height(196, 1.0));
        assert!(!exceeds_compact_height(148, 2.0));
        assert!(exceeds_compact_height(392, 2.0));
    }

    #[test]
    fn companion_bubble_grows_toward_free_space_without_moving_whale_anchor() {
        let m = mon(0, 0, 2560, 1600, 1.5);
        let rest_w = px(COMPANION_REST_W_DIP, m.scale);
        let peek_w = px(COMPANION_PEEK_W_DIP, m.scale);
        let height = px(COMPACT_HEIGHT_DIP, m.scale);

        // Docked right: both states keep the physical right edge fixed, so
        // CSS `right: 2px` leaves the whale at the same screen position.
        let rest = shown_position(DockEdge::Right, m.work, rest_w, height, 254, m.scale);
        let peek = shown_position(DockEdge::Right, m.work, peek_w, height, 254, m.scale);
        assert_eq!((rest_w, peek_w, height), (96, 294, 111));
        assert_eq!(rest.x, 2455);
        assert_eq!(peek.x, 2257);
        assert_eq!(rest.x + rest_w, peek.x + peek_w);

        // Docked left: both states keep the left edge fixed, and CSS uses its
        // default `left: 2px` anchor.
        let rest = shown_position(DockEdge::Left, m.work, rest_w, height, 254, m.scale);
        let peek = shown_position(DockEdge::Left, m.work, peek_w, height, 254, m.scale);
        assert_eq!(rest.x, peek.x);

        // A floating whale opens right except when the right work-area gap
        // cannot hold the growth and the left gap is roomier.
        let near_right = Rect { x: 2400, y: 254, w: rest_w, h: height };
        assert!(floating_companion_opens_left(near_right, m.work, m.scale));
        let roomy = Rect { x: 1800, y: 254, w: rest_w, h: height };
        assert!(!floating_companion_opens_left(roomy, m.work, m.scale));
        let near_left = Rect { x: 10, y: 254, w: rest_w, h: height };
        assert!(!floating_companion_opens_left(near_left, m.work, m.scale));
    }

    #[test]
    fn companion_growth_direction_is_derived_from_native_phase() {
        let mut s = DockState::new();
        assert!(!companion_grows_left(&s));
        s.companion = true;
        s.phase = DockPhase::DockedShown;
        s.edge = Some(DockEdge::Right);
        assert!(companion_grows_left(&s));
        s.edge = Some(DockEdge::Left);
        assert!(!companion_grows_left(&s));
        s.phase = DockPhase::Floating;
        s.edge = None;
        assert!(!companion_grows_left(&s));
        s.companion_right = Some(2551);
        assert!(companion_grows_left(&s));
        s.phase = DockPhase::DockedHidden;
        assert!(!companion_grows_left(&s));
    }

    #[test]
    fn companion_hover_uses_fixed_whale_anchor_during_stage_resize() {
        let m = mon(0, 0, 2560, 1600, 1.5);
        let rest_w = px(COMPANION_REST_W_DIP, m.scale);
        let peek_w = px(COMPANION_PEEK_W_DIP, m.scale);
        let height = px(COMPACT_HEIGHT_DIP, m.scale);
        let rect_at = |x: i32, y: i32, w: i32| Rect { x, y, w, h: height };
        let mut s = DockState::new();
        s.companion = true;

        // Right-docked: growing left and shrinking right only changes the
        // transparent stage's left edge. The whale stays at x=2464..2548.
        s.phase = DockPhase::DockedShown;
        s.edge = Some(DockEdge::Right);
        let rest = shown_position(DockEdge::Right, m.work, rest_w, height, 254, m.scale);
        let peek = shown_position(DockEdge::Right, m.work, peek_w, height, 254, m.scale);
        let hit_rest = companion_hit_rect(&s, rect_at(rest.x, rest.y, rest_w), m.work, m.scale);
        let hit_peek = companion_hit_rect(&s, rect_at(peek.x, peek.y, peek_w), m.work, m.scale);
        assert_eq!(hit_rest, Rect { x: 2464, y: 305, w: 84, h: 60 });
        assert_eq!(hit_peek, hit_rest);
        // This is the real cursor position that exposed the Windows feedback
        // loop: it remains inside the whale for both native widths.
        let cursor = Point { x: 2481, y: 340 };
        assert!(hit_rest.contains(cursor) && hit_peek.contains(cursor));
        // Even the transient right-extended stage seen from WebView2 (stage
        // moved while Windows resized it) must not move the native hit box.
        let transient = rect_at(rest.x, rest.y, peek_w);
        assert_eq!(companion_hit_rect(&s, transient, m.work, m.scale), hit_rest);

        // Left-docked: both widths start at the shown rect's left edge.
        s.edge = Some(DockEdge::Left);
        let rest = shown_position(DockEdge::Left, m.work, rest_w, height, 254, m.scale);
        let peek = shown_position(DockEdge::Left, m.work, peek_w, height, 254, m.scale);
        let hit_rest = companion_hit_rect(&s, rect_at(rest.x, rest.y, rest_w), m.work, m.scale);
        let hit_peek = companion_hit_rect(&s, rect_at(peek.x, peek.y, peek_w), m.work, m.scale);
        assert_eq!(hit_rest, Rect { x: 12, y: 305, w: 84, h: 60 });
        assert_eq!(hit_peek, hit_rest);

        // Floating with room on the right keeps its left edge while growing.
        s.phase = DockPhase::Floating;
        s.edge = None;
        s.companion_right = None;
        let hit_rest = companion_hit_rect(&s, rect_at(1800, 254, rest_w), m.work, m.scale);
        let hit_peek = companion_hit_rect(&s, rect_at(1800, 254, peek_w), m.work, m.scale);
        assert_eq!(hit_rest, Rect { x: 1803, y: 305, w: 84, h: 60 });
        assert_eq!(hit_peek, hit_rest);

        // Floating near the right edge: the bubble opens leftward and the
        // whale stays pinned to the rest stage's saved right edge (2496).
        let rest_right = 2400 + rest_w;
        s.companion_right = Some(rest_right);
        let hit_rest = companion_hit_rect(&s, rect_at(2400, 254, rest_w), m.work, m.scale);
        let peek_x = rest_right - peek_w;
        let hit_peek = companion_hit_rect(&s, rect_at(peek_x, 254, peek_w), m.work, m.scale);
        assert_eq!(hit_rest, Rect { x: 2409, y: 305, w: 84, h: 60 });
        assert_eq!(hit_peek, hit_rest);
        let cursor = Point { x: 2409, y: 340 };
        assert!(hit_rest.contains(cursor) && hit_peek.contains(cursor));
        assert!(!hit_rest.contains(Point { x: 2408, y: 340 }));
    }
}
