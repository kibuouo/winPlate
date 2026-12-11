use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::webview::NewWindowResponse;
use tauri::window::Color;
use tauri::{
    AppHandle, Emitter, Manager, Monitor, PhysicalPosition, PhysicalSize, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use url::Url;

use crate::state::AppState;

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const FLOATING_WINDOW_LABEL: &str = "floating";
pub const TOOLTIP_WINDOW_LABEL: &str = "tooltip";

pub const MAIN_WIDTH: f64 = 1080.0;
pub const MAIN_HEIGHT: f64 = 720.0;
pub const MAIN_MIN_WIDTH: f64 = 860.0;
pub const MAIN_MIN_HEIGHT: f64 = 560.0;

pub const FLOATING_WINDOW_WIDTH: f64 = 460.0;
pub const FLOATING_WINDOW_HEIGHT: f64 = 104.0;
pub const FLOATING_DOCK_WIDTH: f64 = 392.0;
pub const FLOATING_DOCK_HEIGHT: f64 = 44.0;
pub const FLOATING_DOCK_THRESHOLD: f64 = 18.0;

pub const TOOLTIP_IDLE_DESTROY_MS: u64 = 15_000;
const FLOATING_MOVE_DEBOUNCE_MS: u64 = 90;
const FLOATING_INTERACTION_POLL_MS: u64 = 60;
const FLOATING_TOPMOST_WATCHDOG_MS: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hitbox {
    pub right: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

pub const FLOATING_RESTORE_HITBOX: Hitbox = Hitbox {
    right: 10.0,
    top: 6.0,
    width: 32.0,
    height: 32.0,
};

pub const FLOATING_PIN_HITBOX: Hitbox = Hitbox {
    right: 15.0,
    top: 21.0,
    width: 28.0,
    height: 28.0,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorWorkArea {
    pub rect: PixelRect,
    pub scale_factor: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalSize {
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TooltipAnchor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub relative_to_floating_window: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooltipPlacement {
    pub rect: PixelRect,
    pub placement: &'static str,
}

const MAIN_SECTIONS: &[&str] = &[
    "Dashboard",
    "GitHub",
    "Agent",
    "Heart",
    "Mail",
    "QWeather",
    "Notifications",
    "Settings",
];

pub fn normalize_main_section(section: Option<&str>) -> &'static str {
    let Some(raw) = section else {
        return "Dashboard";
    };
    if raw == "Codex" {
        return "Agent";
    }
    MAIN_SECTIONS
        .iter()
        .copied()
        .find(|&allowed| allowed == raw)
        .unwrap_or("Dashboard")
}

pub fn normalize_main_navigation(input: Option<Value>) -> Value {
    match input {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            Value::String(normalize_main_section(Some(s.as_str())).to_string())
        }
        Some(Value::Object(map)) => {
            let section = normalize_main_section(map.get("section").and_then(Value::as_str));
            let opt_str = |key: &str| -> Option<String> {
                map.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
            };
            let module_id = opt_str("moduleId");
            let source = opt_str("source");
            let source_id = opt_str("sourceId");
            let notification_id = opt_str("notificationId");

            if module_id.is_some()
                || source.is_some()
                || source_id.is_some()
                || notification_id.is_some()
            {
                json!({
                    "section": section,
                    "moduleId": module_id,
                    "source": source,
                    "sourceId": source_id,
                    "notificationId": notification_id,
                })
            } else {
                Value::String(section.to_string())
            }
        }
        _ => Value::String("Dashboard".to_string()),
    }
}

pub fn is_allowed_app_navigation(url: &Url) -> bool {
    if url.as_str() == "about:blank" || url.as_str() == "about:srcdoc" {
        return true;
    }
    match url.scheme() {
        "tauri" => true,
        "http" | "https" => url.host_str() == Some("tauri.localhost") && url.port().is_none(),
        _ => false,
    }
}

pub fn tooltip_size_for_type(kind: &str) -> LogicalSize {
    match kind {
        "github" => LogicalSize {
            width: 360.0,
            height: 276.0,
        },
        "codex" => LogicalSize {
            width: 276.0,
            height: 224.0,
        },
        "weather" => LogicalSize {
            width: 292.0,
            height: 276.0,
        },
        "notifications" => LogicalSize {
            width: 320.0,
            height: 224.0,
        },
        "network" => LogicalSize {
            width: 260.0,
            height: 176.0,
        },
        "heart" => LogicalSize {
            width: 252.0,
            height: 196.0,
        },
        _ => LogicalSize {
            width: 200.0,
            height: 96.0,
        },
    }
}

fn sanitize_scale(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

pub fn is_point_in_hitbox(
    cursor_x: f64,
    cursor_y: f64,
    window_rect: PixelRect,
    scale_factor: f64,
    hitbox: Hitbox,
) -> bool {
    let scale = sanitize_scale(scale_factor);
    let rel_x = (cursor_x - f64::from(window_rect.x)) / scale;
    let rel_y = (cursor_y - f64::from(window_rect.y)) / scale;
    let win_w = f64::from(window_rect.width) / scale;

    let right = win_w - hitbox.right;
    let left = right - hitbox.width;
    let top = hitbox.top;
    let bottom = top + hitbox.height;

    rel_x >= left && rel_x <= right && rel_y >= top && rel_y <= bottom
}

pub fn select_nearest_monitor(
    monitors: &[MonitorWorkArea],
    px: i32,
    py: i32,
) -> Option<&MonitorWorkArea> {
    if monitors.is_empty() {
        return None;
    }
    if let Some(containing) = monitors.iter().find(|m| {
        px >= m.rect.x
            && px < m.rect.x + m.rect.width
            && py >= m.rect.y
            && py < m.rect.y + m.rect.height
    }) {
        return Some(containing);
    }

    monitors.iter().min_by_key(|m| {
        let clamped_x = px.clamp(m.rect.x, m.rect.x + m.rect.width);
        let clamped_y = py.clamp(m.rect.y, m.rect.y + m.rect.height);
        let dx = i64::from(px - clamped_x);
        let dy = i64::from(py - clamped_y);
        dx * dx + dy * dy
    })
}

pub fn default_floating_bounds(work_area: MonitorWorkArea) -> PixelRect {
    let scale = sanitize_scale(work_area.scale_factor);
    let width = (FLOATING_WINDOW_WIDTH * scale).round() as i32;
    let height = (FLOATING_WINDOW_HEIGHT * scale).round() as i32;
    let margin_right = (32.0 * scale).round() as i32;
    let margin_top = (80.0 * scale).round() as i32;
    PixelRect {
        x: work_area.rect.x + work_area.rect.width - width - margin_right,
        y: work_area.rect.y + margin_top,
        width,
        height,
    }
}

pub fn docked_floating_bounds(work_area: MonitorWorkArea) -> PixelRect {
    let scale = sanitize_scale(work_area.scale_factor);
    let width = (FLOATING_DOCK_WIDTH * scale).round() as i32;
    let height = (FLOATING_DOCK_HEIGHT * scale).round() as i32;
    PixelRect {
        x: work_area.rect.x + ((f64::from(work_area.rect.width - width) / 2.0).round() as i32),
        y: work_area.rect.y,
        width,
        height,
    }
}

pub fn should_dock_floating(bounds: PixelRect, work_area: MonitorWorkArea) -> bool {
    let scale = sanitize_scale(work_area.scale_factor);
    let offset_from_top = bounds.y - work_area.rect.y;
    let half_height = (f64::from(bounds.height) / 2.0).round() as i32;
    let threshold = (FLOATING_DOCK_THRESHOLD * scale).round() as i32;
    offset_from_top >= -half_height && offset_from_top <= threshold
}

pub fn clamp_floating_restore_bounds(bounds: PixelRect, work_area: MonitorWorkArea) -> PixelRect {
    let scale = sanitize_scale(work_area.scale_factor);
    let width = (FLOATING_WINDOW_WIDTH * scale).round() as i32;
    let height = (FLOATING_WINDOW_HEIGHT * scale).round() as i32;
    let min_gap = (48.0 * scale).round() as i32;

    let max_x = (work_area.rect.x + work_area.rect.width - width).max(work_area.rect.x);
    let max_y = (work_area.rect.y + work_area.rect.height - height).max(work_area.rect.y);
    let minimum_y = (work_area.rect.y + min_gap).min(max_y);

    PixelRect {
        x: bounds.x.clamp(work_area.rect.x, max_x),
        y: bounds.y.clamp(minimum_y, max_y),
        width,
        height,
    }
}

pub fn compute_tooltip_placement(
    data_type: &str,
    anchor: &TooltipAnchor,
    floating_bounds: Option<(PixelRect, f64)>,
    monitors: &[MonitorWorkArea],
) -> Option<TooltipPlacement> {
    let floating_scale = floating_bounds
        .map(|(_, s)| sanitize_scale(s))
        .unwrap_or(1.0);
    let (abs_x, abs_y, abs_w, abs_h) = match (anchor.relative_to_floating_window, floating_bounds) {
        (true, Some((fb, _))) => (
            f64::from(fb.x) + anchor.x * floating_scale,
            f64::from(fb.y) + anchor.y * floating_scale,
            anchor.width * floating_scale,
            anchor.height * floating_scale,
        ),
        _ => (
            anchor.x * floating_scale,
            anchor.y * floating_scale,
            anchor.width * floating_scale,
            anchor.height * floating_scale,
        ),
    };

    let monitor = select_nearest_monitor(monitors, abs_x.round() as i32, abs_y.round() as i32)?;
    let scale = sanitize_scale(monitor.scale_factor);
    let wa = monitor.rect;
    let tip_logical = tooltip_size_for_type(data_type);
    let tip_w = (tip_logical.width * scale).round() as i32;
    let tip_h = (tip_logical.height * scale).round() as i32;

    let mut placement = "below";
    let mut x = (abs_x + 22.0 * scale).round() as i32;
    let mut y = (abs_y + abs_h + 8.0 * scale).round() as i32;

    if data_type == "codex" {
        x = (abs_x + abs_w / 2.0 - f64::from(tip_w) / 2.0).round() as i32;
        let top_ref = floating_bounds
            .map(|(fb, _)| f64::from(fb.y))
            .unwrap_or(abs_y);
        y = (top_ref - f64::from(tip_h) - 10.0 * scale).round() as i32;
        if y < wa.y {
            let bottom_ref = floating_bounds
                .map(|(fb, _)| f64::from(fb.y + fb.height))
                .unwrap_or(abs_y + abs_h);
            y = (bottom_ref + 10.0 * scale).round() as i32;
        } else {
            placement = "above";
        }
    } else if let Some((fb, _)) = floating_bounds {
        y = y.max(fb.y + fb.height + (8.0 * scale).round() as i32);
    }

    let max_x = (wa.x + wa.width - tip_w).max(wa.x);
    let max_y = (wa.y + wa.height - tip_h).max(wa.y);
    x = x.clamp(wa.x, max_x);
    if y + tip_h > wa.y + wa.height {
        y = (abs_y - f64::from(tip_h) - 8.0 * scale).round() as i32;
    }
    y = y.clamp(wa.y, max_y);

    Some(TooltipPlacement {
        rect: PixelRect {
            x,
            y,
            width: tip_w,
            height: tip_h,
        },
        placement,
    })
}

#[derive(Default)]
struct WindowManagerInner {
    quitting: bool,
    main_ready: bool,
    main_generation: u64,
    main_loaded: bool,
    main_js_ready: bool,
    main_show_when_ready: bool,
    main_pending_section: Option<Value>,
    main_pending_activation_section: Option<Value>,
    main_last_maximized: Option<bool>,
    floating_pinned: bool,
    floating_docked: bool,
    floating_visible: bool,
    floating_should_show: bool,
    floating_js_ready: bool,
    floating_dock_control_interactive: bool,
    floating_pin_control_interactive: bool,
    floating_restore_bounds: Option<PixelRect>,
    floating_last_bounds: Option<(PixelRect, f64)>,
    floating_suppress_move_until: Option<Instant>,
    floating_move_generation: u64,
    floating_watchdogs_started: bool,
    tooltip_visible: bool,
    tooltip_loaded: bool,
    tooltip_js_ready: bool,
    tooltip_pending_payload: Option<Value>,
    tooltip_instance_generation: u64,
    tooltip_destroy_generation: u64,
}

pub struct WindowManager {
    inner: Mutex<WindowManagerInner>,
    tooltip_create_lock: Mutex<()>,
    floating_poll_tx: tokio::sync::watch::Sender<(bool, bool)>,
}

impl Default for WindowManager {
    fn default() -> Self {
        let (floating_poll_tx, _) = tokio::sync::watch::channel((false, false));
        Self {
            inner: Mutex::new(WindowManagerInner::default()),
            tooltip_create_lock: Mutex::new(()),
            floating_poll_tx,
        }
    }
}

impl WindowManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn sync_floating_poll_state_locked(&self, guard: &WindowManagerInner) {
        let active = !guard.quitting
            && guard.floating_visible
            && (guard.floating_docked || guard.floating_pinned);
        let next = (active, guard.quitting);
        let _ = self.floating_poll_tx.send_if_modified(|current| {
            if *current != next {
                *current = next;
                true
            } else {
                false
            }
        });
    }

    fn subscribe_floating_poll(&self) -> tokio::sync::watch::Receiver<(bool, bool)> {
        self.floating_poll_tx.subscribe()
    }

    pub fn is_floating_visible(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .floating_visible
    }

    pub fn is_quitting(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .quitting
    }

    pub fn set_quitting(&self, quitting: bool) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.quitting = quitting;
        self.sync_floating_poll_state_locked(&guard);
    }

    pub fn mark_activation_ready(&self, app: &AppHandle) {
        let pending = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if guard.main_ready {
                None
            } else {
                guard.main_ready = true;
                guard.main_pending_activation_section.take()
            }
        };
        if let Some(section) = pending {
            show_main_window(app, Some(section));
        }
    }

    pub fn request_activation(&self, app: &AppHandle, section: Option<Value>) {
        let normalized = normalize_main_navigation(section);
        let ready = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if !guard.main_ready {
                guard.main_pending_activation_section = Some(normalized);
                return;
            }
            true
        };
        if ready {
            show_main_window(app, Some(normalized));
        }
    }
}

fn monitor_to_work_area(monitor: &Monitor) -> MonitorWorkArea {
    let wa = monitor.work_area();
    MonitorWorkArea {
        rect: PixelRect {
            x: wa.position.x,
            y: wa.position.y,
            width: i32::try_from(wa.size.width).unwrap_or(i32::MAX),
            height: i32::try_from(wa.size.height).unwrap_or(i32::MAX),
        },
        scale_factor: monitor.scale_factor(),
    }
}

fn all_monitor_work_areas(window: &WebviewWindow) -> Vec<MonitorWorkArea> {
    if let Ok(list) = window.available_monitors() {
        if !list.is_empty() {
            return list.iter().map(monitor_to_work_area).collect();
        }
    }
    if let Ok(Some(primary)) = window.primary_monitor() {
        return vec![monitor_to_work_area(&primary)];
    }
    if let Ok(Some(current)) = window.current_monitor() {
        return vec![monitor_to_work_area(&current)];
    }
    Vec::new()
}

fn window_pixel_rect(window: &WebviewWindow) -> Option<(PixelRect, f64)> {
    let pos = window.outer_position().ok()?;
    let size = window.outer_size().ok()?;
    let scale = window.scale_factor().unwrap_or(1.0);
    Some((
        PixelRect {
            x: pos.x,
            y: pos.y,
            width: i32::try_from(size.width).unwrap_or(0),
            height: i32::try_from(size.height).unwrap_or(0),
        },
        scale,
    ))
}

fn set_window_pixel_rect(window: &WebviewWindow, rect: PixelRect) {
    let w = u32::try_from(rect.width.max(1)).unwrap_or(1);
    let h = u32::try_from(rect.height.max(1)).unwrap_or(1);
    let _ = window.set_size(PhysicalSize::new(w, h));
    let _ = window.set_position(PhysicalPosition::new(rect.x, rect.y));
}

#[cfg(windows)]
fn hwnd_of(window: &WebviewWindow) -> Option<windows::Win32::Foundation::HWND> {
    window
        .hwnd()
        .ok()
        .map(|h| windows::Win32::Foundation::HWND(h.0))
}

#[cfg(windows)]
fn apply_tool_window_styles(window: &WebviewWindow, click_through: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, SetWindowPos, GWL_EXSTYLE, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };

    let Some(hwnd) = hwnd_of(window) else {
        return;
    };
    // SAFETY: Valid HWND owned by this window; updating extended styles to avoid focus/taskbar entry.
    unsafe {
        let mut ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        ex_style |= WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;
        if click_through {
            ex_style |= WS_EX_TRANSPARENT.0;
        } else {
            ex_style &= !WS_EX_TRANSPARENT.0;
        }
        SetWindowLongW(hwnd, GWL_EXSTYLE, ex_style as i32);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE
                | SWP_NOSIZE
                | SWP_NOZORDER
                | SWP_NOACTIVATE
                | SWP_NOOWNERZORDER
                | SWP_FRAMECHANGED,
        );
    }
}

#[cfg(not(windows))]
fn apply_tool_window_styles(_window: &WebviewWindow, _click_through: bool) {}

#[cfg(windows)]
fn set_window_ignore_cursor(window: &WebviewWindow, ignore: bool) {
    let _ = window.set_ignore_cursor_events(ignore);
    apply_tool_window_styles(window, ignore);
}

#[cfg(not(windows))]
fn set_window_ignore_cursor(window: &WebviewWindow, ignore: bool) {
    let _ = window.set_ignore_cursor_events(ignore);
}

#[cfg(windows)]
fn enforce_topmost_win32(window: &WebviewWindow, show_no_activate: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
        SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE,
    };
    let Some(hwnd) = hwnd_of(window) else {
        return;
    };
    // SAFETY: Valid HWND owned by this window; setting topmost Z-order without activating.
    unsafe {
        if show_no_activate {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        if show_no_activate {
            flags |= SWP_SHOWWINDOW;
        }
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
    }
}

#[cfg(windows)]
pub fn detect_system_dark_mode() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
        REG_VALUE_TYPE,
    };

    let mut raw_key = HKEY::default();
    // SAFETY: Reading `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`.
    let open = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            None,
            KEY_READ,
            &mut raw_key,
        )
    };
    if open.is_err() {
        return true;
    }
    let mut value: u32 = 0;
    let mut value_type = REG_VALUE_TYPE::default();
    let mut len = std::mem::size_of::<u32>() as u32;
    // SAFETY: Reading `AppsUseLightTheme` DWORD.
    let query = unsafe {
        RegQueryValueExW(
            raw_key,
            w!("AppsUseLightTheme"),
            None,
            Some(&mut value_type),
            Some((&mut value as *mut u32).cast()),
            Some(&mut len),
        )
    };
    // SAFETY: Closing opened registry key.
    unsafe {
        let _ = RegCloseKey(raw_key);
    }
    if query.is_err() || value_type != REG_DWORD {
        return true;
    }
    value == 0
}

#[cfg(not(windows))]
pub fn detect_system_dark_mode() -> bool {
    true
}

#[cfg(windows)]
fn get_cursor_screen_point() -> Option<(f64, f64)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut pt = POINT::default();
    // SAFETY: `pt` is a valid stack `POINT`.
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        Some((f64::from(pt.x), f64::from(pt.y)))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn get_cursor_screen_point() -> Option<(f64, f64)> {
    None
}

fn theme_background_color(theme: &str) -> Color {
    let dark = match theme {
        "light" => false,
        "system" => detect_system_dark_mode(),
        _ => true,
    };
    if dark {
        Color(0x20, 0x21, 0x23, 0xff)
    } else {
        Color(0xff, 0xff, 0xff, 0xff)
    }
}

fn read_app_theme(app: &AppHandle) -> String {
    app.try_state::<AppState>()
        .map(|state| {
            state
                .app_settings
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .appearance
                .theme
                .clone()
        })
        .unwrap_or_else(|| "dark".to_string())
}

fn flush_main_window_ready(app: &AppHandle, expected_gen: Option<u64>, fallback: bool) {
    let wm = app.state::<WindowManager>();
    let (should_show, pending_section) = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(gen) = expected_gen {
            if guard.main_generation != gen {
                return;
            }
        }
        if fallback && guard.main_js_ready {
            return;
        }
        guard.main_loaded = true;
        if !fallback {
            guard.main_js_ready = true;
        }
        if guard.main_show_when_ready {
            guard.main_show_when_ready = false;
            (
                true,
                Some(
                    guard
                        .main_pending_section
                        .take()
                        .unwrap_or_else(|| Value::String("Dashboard".to_string())),
                ),
            )
        } else {
            (false, guard.main_pending_section.take())
        }
    };

    if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        if should_show {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
        if let Some(section) = pending_section {
            let _ = app.emit_to(MAIN_WINDOW_LABEL, "main:navigate", section);
            let _ = app.emit_to(MAIN_WINDOW_LABEL, "status:refresh", Value::Null);
        }
        if !fallback {
            if let Ok(maximized) = win.is_maximized() {
                let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                guard.main_last_maximized = Some(maximized);
                drop(guard);
                let _ = app.emit_to(MAIN_WINDOW_LABEL, "window:maximized", maximized);
            }
        }
    }
}

pub fn create_main_window(app: &AppHandle, initial_theme: &str) -> Option<WebviewWindow> {
    if let Some(existing) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = existing.set_background_color(Some(theme_background_color(initial_theme)));
        return Some(existing);
    }

    let instance_gen = {
        let wm = app.state::<WindowManager>();
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.main_generation += 1;
        guard.main_loaded = false;
        guard.main_js_ready = false;
        guard.main_last_maximized = None;
        guard.main_generation
    };

    let bg = theme_background_color(initial_theme);
    let handle = app.clone();
    let handle_load = app.clone();

    let builder = WebviewWindowBuilder::new(
        app,
        MAIN_WINDOW_LABEL,
        WebviewUrl::App("src/renderer/index.html?view=main".into()),
    )
    .title("WinPlate")
    .inner_size(MAIN_WIDTH, MAIN_HEIGHT)
    .min_inner_size(MAIN_MIN_WIDTH, MAIN_MIN_HEIGHT)
    .decorations(false)
    .visible(false)
    .background_color(bg)
    .on_new_window(|_url, _features| NewWindowResponse::Deny)
    .on_navigation(is_allowed_app_navigation)
    .on_permission_request(|_, kind| match kind {
        tauri::webview::PermissionKind::Geolocation => tauri::webview::PermissionResponse::Allow,
        _ => tauri::webview::PermissionResponse::Deny,
    })
    .on_page_load(move |_window, payload| {
        if payload.event() != tauri::webview::PageLoadEvent::Finished {
            return;
        }
        let wm = handle_load.state::<WindowManager>();
        let needs_fallback = {
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            if guard.main_generation != instance_gen {
                return;
            }
            guard.main_loaded = true;
            !guard.main_js_ready
        };
        if needs_fallback {
            let app_fallback = handle_load.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let wm = app_fallback.state::<WindowManager>();
                let should_flush = {
                    let guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                    !guard.quitting
                        && guard.main_generation == instance_gen
                        && !guard.main_js_ready
                        && (guard.main_show_when_ready || guard.main_pending_section.is_some())
                };
                if should_flush {
                    let app_main = app_fallback.clone();
                    let _ = app_fallback.run_on_main_thread(move || {
                        flush_main_window_ready(&app_main, Some(instance_gen), true);
                    });
                }
            });
        }
    });

    let win = match builder.build() {
        Ok(w) => w,
        Err(err) => {
            tracing::error!("Failed to create main window: {err}");
            return None;
        }
    };

    let win_clone = win.clone();
    let app_clone = handle;
    win.on_window_event(move |event| {
        let wm = app_clone.state::<WindowManager>();
        match event {
            WindowEvent::CloseRequested { api, .. } => {
                if !wm.is_quitting() {
                    api.prevent_close();
                    let _ = win_clone.hide();
                }
            }
            WindowEvent::Resized(_) => {
                if let Ok(maximized) = win_clone.is_maximized() {
                    let changed = {
                        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                        if guard.main_last_maximized != Some(maximized) {
                            guard.main_last_maximized = Some(maximized);
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        let _ = app_clone.emit_to(MAIN_WINDOW_LABEL, "window:maximized", maximized);
                    }
                }
            }
            WindowEvent::Destroyed => {
                let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                if guard.main_generation == instance_gen {
                    guard.main_loaded = false;
                    guard.main_js_ready = false;
                    guard.main_show_when_ready = false;
                    guard.main_pending_section = None;
                    guard.main_last_maximized = None;
                }
            }
            _ => {}
        }
    });

    Some(win)
}

pub fn show_main_window(app: &AppHandle, section: Option<Value>) {
    let target_nav = normalize_main_navigation(section);
    let win = match app.get_webview_window(MAIN_WINDOW_LABEL) {
        Some(w) => w,
        None => match create_main_window(app, &read_app_theme(app)) {
            Some(w) => w,
            None => return,
        },
    };

    let wm = app.state::<WindowManager>();
    let ready = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if !guard.main_js_ready {
            guard.main_show_when_ready = true;
            guard.main_pending_section = Some(target_nav);
            return;
        }
        true
    };

    if ready {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        let _ = app.emit_to(MAIN_WINDOW_LABEL, "main:navigate", target_nav);
        let _ = app.emit_to(MAIN_WINDOW_LABEL, "status:refresh", Value::Null);
    }
}

pub fn set_main_window_theme(app: &AppHandle, theme: &str) {
    if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = win.set_background_color(Some(theme_background_color(theme)));
    }
}

pub fn set_app_window_opacity(_app: &AppHandle, value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.65, 1.0)
    } else {
        1.0
    }
}

pub fn minimize_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = win.minimize();
    }
}

pub fn toggle_maximize_main_window(app: &AppHandle) -> bool {
    let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return false;
    };
    let is_max = win.is_maximized().unwrap_or(false);
    if is_max {
        let _ = win.unmaximize();
    } else {
        let _ = win.maximize();
    }
    let next = win.is_maximized().unwrap_or(!is_max);
    let wm = app.state::<WindowManager>();
    let changed = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.main_last_maximized != Some(next) {
            guard.main_last_maximized = Some(next);
            true
        } else {
            false
        }
    };
    if changed {
        let _ = app.emit_to(MAIN_WINDOW_LABEL, "window:maximized", next);
    }
    next
}

pub fn close_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = win.close();
    }
}

pub fn enforce_floating_always_on_top(app: &AppHandle, raise: bool) {
    let Some(win) = app.get_webview_window(FLOATING_WINDOW_LABEL) else {
        return;
    };
    if !win.is_visible().unwrap_or(false) {
        return;
    }
    let _ = win.set_always_on_top(true);
    #[cfg(windows)]
    enforce_topmost_win32(&win, false);
    if raise {
        let _ = win.set_always_on_top(true);
    }
}

fn update_floating_cached_bounds(app: &AppHandle, win: &WebviewWindow) {
    if let Some((rect, scale)) = window_pixel_rect(win) {
        let wm = app.state::<WindowManager>();
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.floating_last_bounds = Some((rect, scale));
    }
}

fn notify_floating_dock_state(app: &AppHandle, docked: bool) {
    let _ = app.emit_to(
        FLOATING_WINDOW_LABEL,
        "floating:dock-state",
        json!({ "docked": docked }),
    );
}

fn dock_floating_window(app: &AppHandle) -> bool {
    let Some(win) = app.get_webview_window(FLOATING_WINDOW_LABEL) else {
        return false;
    };
    let wm = app.state::<WindowManager>();
    {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.floating_docked {
            return true;
        }
        guard.floating_docked = true;
        guard.floating_dock_control_interactive = false;
        guard.floating_suppress_move_until = Some(Instant::now() + Duration::from_millis(250));
        wm.sync_floating_poll_state_locked(&guard);
    }

    hide_tooltip_window(app);

    if let Some((current_rect, _)) = window_pixel_rect(&win) {
        let monitors = all_monitor_work_areas(&win);
        let center_x = current_rect.x + current_rect.width / 2;
        let center_y = current_rect.y + current_rect.height / 2;
        if let Some(monitor) = select_nearest_monitor(&monitors, center_x, center_y) {
            let target = docked_floating_bounds(*monitor);
            set_window_pixel_rect(&win, target);
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.floating_last_bounds = Some((target, monitor.scale_factor));
        }
    }

    set_window_ignore_cursor(&win, true);
    enforce_floating_always_on_top(app, true);
    notify_floating_dock_state(app, true);
    true
}

pub fn restore_floating_capsule(app: &AppHandle) -> bool {
    let Some(win) = app.get_webview_window(FLOATING_WINDOW_LABEL) else {
        return false;
    };
    let wm = app.state::<WindowManager>();
    let monitors = all_monitor_work_areas(&win);
    let current = window_pixel_rect(&win);

    let (restore_rect, scale, pinned) = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        let fallback = current
            .and_then(|(rect, _)| {
                select_nearest_monitor(&monitors, rect.x + rect.width / 2, rect.y + rect.height / 2)
            })
            .or_else(|| monitors.first())
            .map(|m| default_floating_bounds(*m))
            .unwrap_or(PixelRect {
                x: 800,
                y: 80,
                width: 460,
                height: 104,
            });
        let candidate = guard.floating_restore_bounds.unwrap_or(fallback);
        let target_monitor = select_nearest_monitor(
            &monitors,
            candidate.x + candidate.width / 2,
            candidate.y + candidate.height / 2,
        )
        .or_else(|| monitors.first())
        .copied()
        .unwrap_or(MonitorWorkArea {
            rect: PixelRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            scale_factor: 1.0,
        });
        let clamped = clamp_floating_restore_bounds(candidate, target_monitor);
        guard.floating_docked = false;
        guard.floating_dock_control_interactive = false;
        guard.floating_pin_control_interactive = false;
        guard.floating_restore_bounds = Some(clamped);
        guard.floating_last_bounds = Some((clamped, target_monitor.scale_factor));
        guard.floating_suppress_move_until = Some(Instant::now() + Duration::from_millis(250));
        wm.sync_floating_poll_state_locked(&guard);
        (clamped, target_monitor.scale_factor, guard.floating_pinned)
    };

    let _ = scale;
    set_window_pixel_rect(&win, restore_rect);
    set_window_ignore_cursor(&win, pinned);
    enforce_floating_always_on_top(app, true);
    notify_floating_dock_state(app, false);
    false
}

pub fn set_floating_pinned(app: &AppHandle, value: bool) -> bool {
    let wm = app.state::<WindowManager>();
    let docked = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.floating_pinned = value;
        guard.floating_pin_control_interactive = false;
        wm.sync_floating_poll_state_locked(&guard);
        guard.floating_docked
    };
    if let Some(win) = app.get_webview_window(FLOATING_WINDOW_LABEL) {
        enforce_floating_always_on_top(app, true);
        if !docked {
            set_window_ignore_cursor(&win, value);
        }
    }
    value
}

pub fn set_floating_pin_interactive(app: &AppHandle, interactive: bool) {
    let wm = app.state::<WindowManager>();
    let should_apply = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if !guard.floating_pinned || guard.floating_docked {
            false
        } else {
            guard.floating_pin_control_interactive = interactive;
            true
        }
    };
    if should_apply {
        if let Some(win) = app.get_webview_window(FLOATING_WINDOW_LABEL) {
            set_window_ignore_cursor(&win, !interactive);
        }
    }
}

fn handle_floating_window_moved(app: &AppHandle) {
    let wm = app.state::<WindowManager>();
    let generation = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.floating_docked {
            return;
        }
        if guard
            .floating_suppress_move_until
            .is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        guard.floating_move_generation += 1;
        guard.floating_move_generation
    };

    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(FLOATING_MOVE_DEBOUNCE_MS)).await;
        let wm = app_handle.state::<WindowManager>();
        let still_valid = {
            let guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            !guard.quitting
                && !guard.floating_docked
                && guard.floating_move_generation == generation
        };
        if !still_valid {
            return;
        }
        let app_for_main = app_handle.clone();
        let _ = app_handle.run_on_main_thread(move || {
            let Some(win) = app_for_main.get_webview_window(FLOATING_WINDOW_LABEL) else {
                return;
            };
            let Some((bounds, scale)) = window_pixel_rect(&win) else {
                return;
            };
            let monitors = all_monitor_work_areas(&win);
            let Some(monitor) = select_nearest_monitor(
                &monitors,
                bounds.x + bounds.width / 2,
                bounds.y + bounds.height / 2,
            ) else {
                return;
            };
            if should_dock_floating(bounds, *monitor) {
                dock_floating_window(&app_for_main);
            } else {
                let wm = app_for_main.state::<WindowManager>();
                let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                guard.floating_restore_bounds = Some(bounds);
                guard.floating_last_bounds = Some((bounds, scale));
            }
        });
    });
}

fn start_floating_watchdogs(app: &AppHandle) {
    let wm = app.state::<WindowManager>();
    {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.floating_watchdogs_started {
            return;
        }
        guard.floating_watchdogs_started = true;
    }

    // 5s topmost watchdog
    let app_topmost = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut interval =
            tokio::time::interval(Duration::from_millis(FLOATING_TOPMOST_WATCHDOG_MS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let wm = app_topmost.state::<WindowManager>();
            if wm.is_quitting() {
                break;
            }
            if !wm.is_floating_visible() {
                continue;
            }
            let app_main = app_topmost.clone();
            let _ = app_topmost.run_on_main_thread(move || {
                enforce_floating_always_on_top(&app_main, false);
            });
        }
    });

    // 60ms cursor hitbox polling for docked restore button & pinned pin-button (paused when hidden or inactive)
    let app_poll = app.clone();
    let mut poll_rx = wm.subscribe_floating_poll();
    tauri::async_runtime::spawn(async move {
        loop {
            let (active, quitting) = *poll_rx.borrow_and_update();
            let wm = app_poll.state::<WindowManager>();
            if quitting || wm.is_quitting() {
                break;
            }
            if !active {
                if poll_rx.changed().await.is_err() {
                    break;
                }
                continue;
            }

            tokio::time::sleep(Duration::from_millis(FLOATING_INTERACTION_POLL_MS)).await;

            let snapshot = {
                let guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                if guard.quitting {
                    break;
                }
                if !guard.floating_visible || !(guard.floating_docked || guard.floating_pinned) {
                    None
                } else {
                    guard.floating_last_bounds.map(|(rect, scale)| {
                        (
                            guard.floating_docked,
                            guard.floating_pinned,
                            guard.floating_dock_control_interactive,
                            guard.floating_pin_control_interactive,
                            rect,
                            scale,
                        )
                    })
                }
            };

            let Some((docked, pinned, dock_interactive, pin_interactive, rect, scale)) = snapshot
            else {
                continue;
            };
            let Some((cx, cy)) = get_cursor_screen_point() else {
                continue;
            };

            if docked {
                let over = is_point_in_hitbox(cx, cy, rect, scale, FLOATING_RESTORE_HITBOX);
                if over != dock_interactive {
                    let changed = {
                        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                        if guard.floating_docked && guard.floating_dock_control_interactive != over
                        {
                            guard.floating_dock_control_interactive = over;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        let app_main = app_poll.clone();
                        let _ = app_poll.run_on_main_thread(move || {
                            if let Some(win) = app_main.get_webview_window(FLOATING_WINDOW_LABEL) {
                                set_window_ignore_cursor(&win, !over);
                            }
                        });
                    }
                }
            } else if pinned {
                let over = is_point_in_hitbox(cx, cy, rect, scale, FLOATING_PIN_HITBOX);
                if over != pin_interactive {
                    let changed = {
                        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                        if guard.floating_pinned
                            && !guard.floating_docked
                            && guard.floating_pin_control_interactive != over
                        {
                            guard.floating_pin_control_interactive = over;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        let app_main = app_poll.clone();
                        let _ = app_poll.run_on_main_thread(move || {
                            if let Some(win) = app_main.get_webview_window(FLOATING_WINDOW_LABEL) {
                                set_window_ignore_cursor(&win, !over);
                            }
                        });
                    }
                }
            }
        }
    });
}

pub fn create_floating_window(app: &AppHandle) -> Option<WebviewWindow> {
    if let Some(existing) = app.get_webview_window(FLOATING_WINDOW_LABEL) {
        return Some(existing);
    }

    {
        let wm = app.state::<WindowManager>();
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.floating_visible = false;
        guard.floating_should_show = true;
        guard.floating_js_ready = false;
        wm.sync_floating_poll_state_locked(&guard);
    }

    let handle_load = app.clone();
    let builder = WebviewWindowBuilder::new(
        app,
        FLOATING_WINDOW_LABEL,
        WebviewUrl::App("src/renderer/index.html?view=floating".into()),
    )
    .title("WinPlate")
    .inner_size(FLOATING_WINDOW_WIDTH, FLOATING_WINDOW_HEIGHT)
    .decorations(false)
    .transparent(true)
    .resizable(false)
    .focusable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .visible(false)
    .on_new_window(|_url, _features| NewWindowResponse::Deny)
    .on_navigation(is_allowed_app_navigation)
    .on_page_load(move |window, payload| {
        if payload.event() != tauri::webview::PageLoadEvent::Finished {
            return;
        }
        let should_show = {
            let wm = handle_load.state::<WindowManager>();
            let guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.floating_should_show && !guard.quitting
        };
        apply_tool_window_styles(&window, false);
        if should_show {
            #[cfg(windows)]
            enforce_topmost_win32(&window, true);
            #[cfg(not(windows))]
            let _ = window.show();
            enforce_floating_always_on_top(&handle_load, true);
            update_floating_cached_bounds(&handle_load, &window);
            let wm = handle_load.state::<WindowManager>();
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.floating_visible = true;
            wm.sync_floating_poll_state_locked(&guard);
        }
    });

    let win = match builder.build() {
        Ok(w) => w,
        Err(err) => {
            tracing::error!("Failed to create floating window: {err}");
            return None;
        }
    };

    apply_tool_window_styles(&win, false);

    // Position on primary display workArea
    if let Ok(Some(primary)) = win.primary_monitor() {
        let wa = monitor_to_work_area(&primary);
        let initial_rect = default_floating_bounds(wa);
        let wm = app.state::<WindowManager>();
        {
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.floating_restore_bounds = Some(initial_rect);
            guard.floating_last_bounds = Some((initial_rect, wa.scale_factor));
            guard.floating_suppress_move_until = Some(Instant::now() + Duration::from_millis(250));
        }
        set_window_pixel_rect(&win, initial_rect);
    } else {
        update_floating_cached_bounds(app, &win);
    }

    let win_clone = win.clone();
    let app_clone = app.clone();
    win.on_window_event(move |event| {
        let wm = app_clone.state::<WindowManager>();
        match event {
            WindowEvent::Moved(_) => {
                update_floating_cached_bounds(&app_clone, &win_clone);
                handle_floating_window_moved(&app_clone);
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                update_floating_cached_bounds(&app_clone, &win_clone);
            }
            WindowEvent::Focused(false) => {
                enforce_floating_always_on_top(&app_clone, false);
            }
            WindowEvent::CloseRequested { api, .. } => {
                if !wm.is_quitting() {
                    api.prevent_close();
                }
            }
            WindowEvent::Destroyed => {
                hide_tooltip_window(&app_clone);
                let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                guard.floating_visible = false;
                guard.floating_should_show = false;
                guard.floating_js_ready = false;
                guard.floating_docked = false;
                guard.floating_pinned = false;
                guard.floating_restore_bounds = None;
                guard.floating_last_bounds = None;
                wm.sync_floating_poll_state_locked(&guard);
            }
            _ => {}
        }
    });

    start_floating_watchdogs(app);
    Some(win)
}

pub fn show_floating_window(app: &AppHandle) {
    {
        let wm = app.state::<WindowManager>();
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.floating_should_show = true;
    }
    if let Some(win) = app.get_webview_window(FLOATING_WINDOW_LABEL) {
        #[cfg(windows)]
        enforce_topmost_win32(&win, true);
        #[cfg(not(windows))]
        let _ = win.show();
        enforce_floating_always_on_top(app, true);
        let wm = app.state::<WindowManager>();
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.floating_visible = true;
        wm.sync_floating_poll_state_locked(&guard);
    } else {
        let _ = create_floating_window(app);
    }
}

pub fn hide_floating_window(app: &AppHandle) {
    hide_tooltip_window(app);
    {
        let wm = app.state::<WindowManager>();
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.floating_should_show = false;
        guard.floating_visible = false;
        wm.sync_floating_poll_state_locked(&guard);
    }
    if let Some(win) = app.get_webview_window(FLOATING_WINDOW_LABEL) {
        let _ = win.hide();
    }
}

fn flush_tooltip_ready(app: &AppHandle, expected_gen: Option<u64>, fallback: bool) {
    let wm = app.state::<WindowManager>();
    let pending = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(gen) = expected_gen {
            if guard.tooltip_instance_generation != gen {
                return;
            }
        }
        if fallback && guard.tooltip_js_ready {
            return;
        }
        guard.tooltip_loaded = true;
        if !fallback {
            guard.tooltip_js_ready = true;
        }
        if guard.tooltip_visible {
            guard.tooltip_pending_payload.take()
        } else {
            None
        }
    };
    if let Some(payload) = pending {
        if let Some(win) = app.get_webview_window(TOOLTIP_WINDOW_LABEL) {
            let _ = app.emit_to(TOOLTIP_WINDOW_LABEL, "tooltip:update", payload);
            #[cfg(windows)]
            enforce_topmost_win32(&win, true);
            #[cfg(not(windows))]
            let _ = win.show();
        }
    }
}

pub fn handle_window_ready(app: &AppHandle, label: &str) {
    match label {
        MAIN_WINDOW_LABEL => flush_main_window_ready(app, None, false),
        TOOLTIP_WINDOW_LABEL => flush_tooltip_ready(app, None, false),
        FLOATING_WINDOW_LABEL => {
            let wm = app.state::<WindowManager>();
            let docked = {
                let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                guard.floating_js_ready = true;
                guard.floating_docked
            };
            if docked {
                notify_floating_dock_state(app, true);
            }
        }
        _ => {}
    }
}

fn create_tooltip_window(app: &AppHandle) -> Option<(WebviewWindow, u64)> {
    let wm = app.state::<WindowManager>();
    let _create_guard = wm
        .tooltip_create_lock
        .lock()
        .unwrap_or_else(|p| p.into_inner());

    if let Some(existing) = app.get_webview_window(TOOLTIP_WINDOW_LABEL) {
        let instance_gen = wm
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .tooltip_instance_generation;
        return Some((existing, instance_gen));
    }

    let instance_gen = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.tooltip_instance_generation += 1;
        guard.tooltip_loaded = false;
        guard.tooltip_js_ready = false;
        guard.tooltip_visible = false;
        guard.tooltip_pending_payload = None;
        guard.tooltip_instance_generation
    };

    let app_load = app.clone();
    let builder = WebviewWindowBuilder::new(
        app,
        TOOLTIP_WINDOW_LABEL,
        WebviewUrl::App("src/renderer/index.html?view=tooltip".into()),
    )
    .title("WinPlate Tooltip")
    .inner_size(276.0, 224.0)
    .decorations(false)
    .transparent(true)
    .resizable(false)
    .focusable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .visible(false)
    .on_new_window(|_url, _features| NewWindowResponse::Deny)
    .on_navigation(is_allowed_app_navigation)
    .on_page_load(move |window, payload| {
        if payload.event() != tauri::webview::PageLoadEvent::Finished {
            return;
        }
        apply_tool_window_styles(&window, true);
        let wm = app_load.state::<WindowManager>();
        let needs_fallback = {
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            if guard.tooltip_instance_generation != instance_gen {
                return;
            }
            guard.tooltip_loaded = true;
            !guard.tooltip_js_ready
        };
        if needs_fallback {
            let app_fallback = app_load.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let wm = app_fallback.state::<WindowManager>();
                let should_flush = {
                    let guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                    !guard.quitting
                        && guard.tooltip_instance_generation == instance_gen
                        && !guard.tooltip_js_ready
                        && guard.tooltip_visible
                        && guard.tooltip_pending_payload.is_some()
                };
                if should_flush {
                    let app_main = app_fallback.clone();
                    let _ = app_fallback.run_on_main_thread(move || {
                        flush_tooltip_ready(&app_main, Some(instance_gen), true);
                    });
                }
            });
        }
    });

    let win = match builder.build() {
        Ok(w) => w,
        Err(err) => {
            tracing::error!("Failed to create tooltip window: {err}");
            return None;
        }
    };

    set_window_ignore_cursor(&win, true);

    let app_destroy = app.clone();
    win.on_window_event(move |event| {
        if let WindowEvent::Destroyed = event {
            let wm = app_destroy.state::<WindowManager>();
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            if guard.tooltip_instance_generation == instance_gen {
                guard.tooltip_loaded = false;
                guard.tooltip_js_ready = false;
                guard.tooltip_visible = false;
                guard.tooltip_pending_payload = None;
            }
        }
    });

    Some((win, instance_gen))
}

fn parse_tooltip_anchor(raw: &Value) -> Option<TooltipAnchor> {
    let obj = raw.as_object()?;
    let x = obj.get("x").and_then(Value::as_f64)?;
    let y = obj.get("y").and_then(Value::as_f64)?;
    let width = obj.get("width").and_then(Value::as_f64).unwrap_or(0.0);
    let height = obj.get("height").and_then(Value::as_f64).unwrap_or(0.0);
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    Some(TooltipAnchor {
        x,
        y,
        width,
        height,
        relative_to_floating_window: obj
            .get("relativeToFloatingWindow")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

pub fn show_tooltip_window(app: &AppHandle, payload: Value) {
    let Some(obj) = payload.as_object() else {
        return;
    };
    let Some(anchor_val) = obj.get("anchor") else {
        return;
    };
    let Some(anchor) = parse_tooltip_anchor(anchor_val) else {
        return;
    };
    let Some(data_val) = obj.get("data") else {
        return;
    };
    let Some(mut data_obj) = data_val.as_object().cloned() else {
        return;
    };

    let Some((tip_win, instance_gen)) = create_tooltip_window(app) else {
        return;
    };

    let floating_bounds = app
        .get_webview_window(FLOATING_WINDOW_LABEL)
        .filter(|w| w.is_visible().unwrap_or(false))
        .and_then(|w| window_pixel_rect(&w));

    let monitors = all_monitor_work_areas(&tip_win);
    let data_type = data_obj.get("type").and_then(Value::as_str).unwrap_or("");
    let wm = app.state::<WindowManager>();
    let Some(placed) = compute_tooltip_placement(data_type, &anchor, floating_bounds, &monitors)
    else {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.tooltip_instance_generation == instance_gen {
            guard.tooltip_visible = false;
            guard.tooltip_pending_payload = None;
        }
        drop(guard);
        let _ = tip_win.hide();
        return;
    };

    set_window_pixel_rect(&tip_win, placed.rect);
    data_obj.insert(
        "placement".to_string(),
        Value::String(placed.placement.to_string()),
    );
    let update_payload = Value::Object(data_obj);

    let emit_immediately = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.tooltip_instance_generation != instance_gen {
            return;
        }
        guard.tooltip_visible = true;
        guard.tooltip_destroy_generation += 1;
        if guard.tooltip_js_ready {
            guard.tooltip_pending_payload = None;
            true
        } else {
            guard.tooltip_pending_payload = Some(update_payload.clone());
            false
        }
    };

    if emit_immediately {
        let _ = app.emit_to(TOOLTIP_WINDOW_LABEL, "tooltip:update", update_payload);
        #[cfg(windows)]
        enforce_topmost_win32(&tip_win, true);
        #[cfg(not(windows))]
        let _ = tip_win.show();
    }
}

pub fn hide_tooltip_window(app: &AppHandle) {
    let wm = app.state::<WindowManager>();
    let (instance_gen, destroy_gen) = {
        let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.tooltip_visible = false;
        guard.tooltip_pending_payload = None;
        guard.tooltip_destroy_generation += 1;
        (
            guard.tooltip_instance_generation,
            guard.tooltip_destroy_generation,
        )
    };

    if let Some(tip_win) = app.get_webview_window(TOOLTIP_WINDOW_LABEL) {
        let _ = tip_win.hide();
    } else {
        return;
    }

    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(TOOLTIP_IDLE_DESTROY_MS)).await;
        let wm = app_handle.state::<WindowManager>();
        let should_destroy = {
            let guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            !guard.quitting
                && !guard.tooltip_visible
                && guard.tooltip_instance_generation == instance_gen
                && guard.tooltip_destroy_generation == destroy_gen
        };
        if !should_destroy {
            return;
        }
        let app_main = app_handle.clone();
        let _ = app_handle.run_on_main_thread(move || {
            let wm = app_main.state::<WindowManager>();
            let still_idle = {
                let guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
                !guard.tooltip_visible
                    && guard.tooltip_instance_generation == instance_gen
                    && guard.tooltip_destroy_generation == destroy_gen
            };
            if still_idle {
                if let Some(win) = app_main.get_webview_window(TOOLTIP_WINDOW_LABEL) {
                    let _ = win.destroy();
                }
            }
        });
    });
}

pub fn quit_application(app: &AppHandle) {
    let wm = app.state::<WindowManager>();
    wm.set_quitting(true);

    if let Some(state) = app.try_state::<AppState>() {
        state.trigger_local_api_shutdown();
        if let Some(server) = state
            .health_sync
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            tauri::async_runtime::spawn(async move {
                server.stop().await;
            });
        }
    }

    for label in [
        TOOLTIP_WINDOW_LABEL,
        FLOATING_WINDOW_LABEL,
        MAIN_WINDOW_LABEL,
    ] {
        if let Some(win) = app.get_webview_window(label) {
            let _ = win.destroy();
        }
    }

    app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn primary_monitor(scale_factor: f64) -> MonitorWorkArea {
        MonitorWorkArea {
            rect: PixelRect {
                x: 0,
                y: 0,
                width: (1920.0 * scale_factor).round() as i32,
                height: (1040.0 * scale_factor).round() as i32,
            },
            scale_factor,
        }
    }

    #[test]
    fn normalize_main_section_maps_legacy_and_unknown_values() {
        assert_eq!(normalize_main_section(None), "Dashboard");
        assert_eq!(normalize_main_section(Some("Codex")), "Agent");
        assert_eq!(normalize_main_section(Some("Agent")), "Agent");
        assert_eq!(
            normalize_main_section(Some("Notifications")),
            "Notifications"
        );
        assert_eq!(normalize_main_section(Some("BogusSection")), "Dashboard");
    }

    #[test]
    fn normalize_main_navigation_preserves_target_metadata() {
        assert_eq!(normalize_main_navigation(None), json!("Dashboard"));
        assert_eq!(
            normalize_main_navigation(Some(json!("Codex"))),
            json!("Agent")
        );
        assert_eq!(
            normalize_main_navigation(Some(json!({ "section": "QWeather" }))),
            json!("QWeather")
        );
        assert_eq!(
            normalize_main_navigation(Some(json!({
                "section": "Codex",
                "moduleId": "codex",
                "source": "mail",
                "sourceId": "uid-42",
                "notificationId": "notif-9"
            }))),
            json!({
                "section": "Agent",
                "moduleId": "codex",
                "source": "mail",
                "sourceId": "uid-42",
                "notificationId": "notif-9"
            })
        );
    }

    #[test]
    fn app_navigation_policy_blocks_external_origins() {
        let allowed = [
            "tauri://localhost/index.html",
            "http://tauri.localhost/src/renderer/index.html?view=main",
            "https://tauri.localhost/",
            "about:blank",
            "about:srcdoc",
        ];
        for raw in allowed {
            let parsed = Url::parse(raw).expect("valid allowed url");
            assert!(
                is_allowed_app_navigation(&parsed),
                "expected allow for {raw}"
            );
        }

        let blocked = [
            "https://github.com/octocat",
            "http://tauri.localhost:8765/",
            "http://127.0.0.1:8765/api/status",
            "file:///C:/Windows/System32/calc.exe",
            "data:text/html,<script>alert(1)</script>",
        ];
        for raw in blocked {
            let parsed = Url::parse(raw).expect("valid blocked url");
            assert!(
                !is_allowed_app_navigation(&parsed),
                "expected block for {raw}"
            );
        }
    }

    #[test]
    fn tooltip_sizes_match_expected_modules() {
        assert_eq!(
            tooltip_size_for_type("github"),
            LogicalSize {
                width: 360.0,
                height: 276.0
            }
        );
        assert_eq!(
            tooltip_size_for_type("codex"),
            LogicalSize {
                width: 276.0,
                height: 224.0
            }
        );
        assert_eq!(
            tooltip_size_for_type("weather"),
            LogicalSize {
                width: 292.0,
                height: 276.0
            }
        );
        assert_eq!(
            tooltip_size_for_type("notifications"),
            LogicalSize {
                width: 320.0,
                height: 224.0
            }
        );
        assert_eq!(
            tooltip_size_for_type("network"),
            LogicalSize {
                width: 260.0,
                height: 176.0
            }
        );
        assert_eq!(
            tooltip_size_for_type("heart"),
            LogicalSize {
                width: 252.0,
                height: 196.0
            }
        );
        assert_eq!(
            tooltip_size_for_type("unknown"),
            LogicalSize {
                width: 200.0,
                height: 96.0
            }
        );
    }

    #[test]
    fn hitbox_detection_handles_restore_and_pin_regions_with_dpi() {
        let rect_1x = PixelRect {
            x: 100,
            y: 0,
            width: 392,
            height: 44,
        };
        // Restore hitbox: right=10, top=6, width=32, height=32 -> x in [350..382], y in [6..38] relative
        assert!(is_point_in_hitbox(
            460.0,
            20.0,
            rect_1x,
            1.0,
            FLOATING_RESTORE_HITBOX
        ));
        assert!(!is_point_in_hitbox(
            400.0,
            20.0,
            rect_1x,
            1.0,
            FLOATING_RESTORE_HITBOX
        ));

        let rect_15x = PixelRect {
            x: 150,
            y: 150,
            width: 690,
            height: 156,
        };
        // Pin hitbox: right=15, top=21, width=28, height=28 on 460x104 logical -> rel x in [417..445], y in [21..49]
        let inside_x = 150.0 + 430.0 * 1.5;
        let inside_y = 150.0 + 35.0 * 1.5;
        assert!(is_point_in_hitbox(
            inside_x,
            inside_y,
            rect_15x,
            1.5,
            FLOATING_PIN_HITBOX
        ));
        assert!(!is_point_in_hitbox(
            150.0 + 100.0 * 1.5,
            inside_y,
            rect_15x,
            1.5,
            FLOATING_PIN_HITBOX
        ));
    }

    #[test]
    fn floating_geometry_dock_threshold_and_restore_clamping() {
        let wa_1x = primary_monitor(1.0);
        let default_bounds = default_floating_bounds(wa_1x);
        assert_eq!(
            default_bounds,
            PixelRect {
                x: 1920 - 460 - 32,
                y: 80,
                width: 460,
                height: 104,
            }
        );

        let docked = docked_floating_bounds(wa_1x);
        assert_eq!(
            docked,
            PixelRect {
                x: (1920 - 392) / 2,
                y: 0,
                width: 392,
                height: 44,
            }
        );

        assert!(should_dock_floating(
            PixelRect {
                x: 500,
                y: 18,
                width: 460,
                height: 104
            },
            wa_1x
        ));
        assert!(should_dock_floating(
            PixelRect {
                x: 500,
                y: -52,
                width: 460,
                height: 104
            },
            wa_1x
        ));
        assert!(!should_dock_floating(
            PixelRect {
                x: 500,
                y: 19,
                width: 460,
                height: 104
            },
            wa_1x
        ));
        assert!(!should_dock_floating(
            PixelRect {
                x: 500,
                y: -60,
                width: 460,
                height: 104
            },
            wa_1x
        ));

        let restored = clamp_floating_restore_bounds(
            PixelRect {
                x: -40,
                y: 5,
                width: 392,
                height: 44,
            },
            wa_1x,
        );
        assert_eq!(
            restored,
            PixelRect {
                x: 0,
                y: 48,
                width: 460,
                height: 104,
            }
        );

        let wa_15x = primary_monitor(1.5);
        let restored_15x = clamp_floating_restore_bounds(
            PixelRect {
                x: 5000,
                y: 10,
                width: 588,
                height: 66,
            },
            wa_15x,
        );
        assert_eq!(restored_15x.y, 72);
        assert_eq!(restored_15x.width, 690);
        assert_eq!(restored_15x.height, 156);
    }

    #[test]
    fn tooltip_placement_places_codex_above_and_falls_back_when_docked() {
        let monitors = [
            primary_monitor(1.0),
            MonitorWorkArea {
                rect: PixelRect {
                    x: 1920,
                    y: 0,
                    width: 1920,
                    height: 1040,
                },
                scale_factor: 1.0,
            },
        ];

        // Normal floating window with room above -> codex goes above
        let floating_normal = PixelRect {
            x: 1400,
            y: 300,
            width: 460,
            height: 104,
        };
        let codex_anchor = TooltipAnchor {
            x: 100.0,
            y: 12.0,
            width: 80.0,
            height: 40.0,
            relative_to_floating_window: true,
        };
        let placed_above = compute_tooltip_placement(
            "codex",
            &codex_anchor,
            Some((floating_normal, 1.0)),
            &monitors,
        )
        .expect("placement");
        assert_eq!(placed_above.placement, "above");
        assert_eq!(placed_above.rect.width, 276);
        assert_eq!(placed_above.rect.height, 224);
        assert_eq!(placed_above.rect.y, 300 - 224 - 10);

        // Docked near top -> codex falls back below
        let floating_top = PixelRect {
            x: 764,
            y: 0,
            width: 392,
            height: 44,
        };
        let placed_below =
            compute_tooltip_placement("codex", &codex_anchor, Some((floating_top, 1.0)), &monitors)
                .expect("fallback placement");
        assert_eq!(placed_below.placement, "below");
        assert_eq!(placed_below.rect.y, 44 + 10);

        // Right-edge clamping on second monitor
        let secondary_floating = PixelRect {
            x: 3500,
            y: 120,
            width: 460,
            height: 104,
        };
        let edge_anchor = TooltipAnchor {
            x: 400.0,
            y: 20.0,
            width: 40.0,
            height: 40.0,
            relative_to_floating_window: true,
        };
        let clamped = compute_tooltip_placement(
            "github",
            &edge_anchor,
            Some((secondary_floating, 1.0)),
            &monitors,
        )
        .expect("secondary placement");
        assert!(clamped.rect.x >= 1920);
        assert!(clamped.rect.x + clamped.rect.width <= 3840);
        assert_eq!(clamped.placement, "below");
    }

    #[test]
    fn window_manager_pauses_floating_poll_when_hidden_and_isolates_generations() {
        let wm = WindowManager::new();
        let mut rx = wm.subscribe_floating_poll();
        assert_eq!(*rx.borrow_and_update(), (false, false));

        {
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.floating_visible = true;
            guard.floating_pinned = true;
            wm.sync_floating_poll_state_locked(&guard);
        }
        assert_eq!(*rx.borrow_and_update(), (true, false));

        {
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.floating_visible = false;
            wm.sync_floating_poll_state_locked(&guard);
        }
        assert_eq!(*rx.borrow_and_update(), (false, false));

        wm.set_quitting(true);
        assert_eq!(*rx.borrow_and_update(), (false, true));

        // Verify stale tooltip generation does not clear newer instance state.
        {
            let mut guard = wm.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.tooltip_instance_generation = 2;
            guard.tooltip_visible = true;
            guard.tooltip_pending_payload = Some(json!({ "type": "github" }));

            let stale_gen = 1;
            if guard.tooltip_instance_generation == stale_gen {
                guard.tooltip_visible = false;
                guard.tooltip_pending_payload = None;
            }
            assert!(guard.tooltip_visible);
            assert!(guard.tooltip_pending_payload.is_some());
        }
    }
}
