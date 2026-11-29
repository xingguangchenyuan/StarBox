//! A single native FIFO owns desktop notifications, independent of main-WebView timer throttling.
use std::{collections::{HashSet, VecDeque}, sync::{Condvar, Mutex}, time::{Duration, Instant}};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use crate::{db, diagnostics, state::AppState};
const LABEL: &str = "achievement-overlay";
const DISPLAY_MS: u64 = 4600;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AchievementNotice {
    pub id: String, pub game_id: String, pub achievement_id: i64, pub game_title: String,
    pub name: String, pub description: String, pub icon_url: Option<String>, pub duration_ms: u64,
}
impl AchievementNotice {
    fn key(&self) -> String { format!("{}:{}", self.game_id, self.achievement_id) }
}
#[derive(Default)]
struct NoticeQueue { pending: VecDeque<AchievementNotice>, seen: HashSet<String>, current: Option<AchievementNotice>, acknowledged: bool }
impl NoticeQueue {
    fn push(&mut self, notice: AchievementNotice) -> bool {
        if !self.seen.insert(notice.key()) { return false; }
        self.pending.push_back(notice); true
    }
    fn next(&mut self) -> Option<AchievementNotice> {
        let notice = self.pending.pop_front()?;
        self.current = Some(notice.clone()); self.acknowledged = false; Some(notice)
    }
    fn finish(&mut self) {
        if let Some(notice) = self.current.take() { self.seen.remove(&notice.key()); }
        self.acknowledged = false;
    }
}
pub struct NotificationService { queue: Mutex<NoticeQueue>, changed: Condvar, ready: Mutex<bool> }
impl NotificationService {
    pub fn new() -> Self { Self { queue: Mutex::new(NoticeQueue::default()), changed: Condvar::new(), ready: Mutex::new(false) } }
    pub fn is_ready(&self) -> bool { *self.ready.lock().unwrap_or_else(|e| e.into_inner()) }
    pub fn pending_count(&self) -> usize {
        let queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.pending.len() + usize::from(queue.current.is_some())
    }
}
fn settings(app: &tauri::AppHandle) -> (bool, bool) {
    let state = app.state::<AppState>(); let conn = state.db();
    (db::bool_setting(&conn, "achievement_notifications", true), db::bool_setting(&conn, "achievement_overlay", true))
}

pub fn enqueue(app: &tauri::AppHandle, game_id: &str, achievement_id: i64, name: &str, description: &str, icon_url: Option<String>) {
    if !settings(app).0 { return; }
    let game_title = { let state = app.state::<AppState>(); let conn = state.db();
        conn.query_row("SELECT title FROM games WHERE id = ?1", [game_id], |r| r.get::<_, String>(0)).unwrap_or_else(|_| "StarBox 通知测试".into()) };
    let notice = AchievementNotice { id: uuid::Uuid::new_v4().to_string(), game_id: game_id.into(), achievement_id,
        game_title, name: name.chars().take(180).collect(), description: description.chars().take(400).collect(), icon_url, duration_ms: DISPLAY_MS };
    let service = app.state::<NotificationService>();
    if service.queue.lock().unwrap_or_else(|e| e.into_inner()).push(notice) { service.changed.notify_one(); }
}

pub fn start(app: &tauri::AppHandle) {
    match WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("index.html?overlay=achievements".into()))
        .title("StarBox 成就通知").inner_size(420.0, 150.0).decorations(false).transparent(true)
        .background_color(tauri::webview::Color(0, 0, 0, 0)).shadow(false).resizable(false)
        .always_on_top(true).skip_taskbar(true).focused(false).focusable(false).visible(false).build() {
        Ok(window) => {
            if let Err(error) = window.set_ignore_cursor_events(true) { diagnostics::error("overlay.input", &error.to_string()); let _ = window.destroy(); }
            else { diagnostics::info("overlay.init", "Transparent, click-through, non-activating overlay created; exclusive fullscreen is not guaranteed"); }
        },
        Err(error) => diagnostics::error("overlay.init", &format!("Using inline fallback: {error}")),
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let service = app.state::<NotificationService>();
        loop {
            let notice = {
                let mut queue = service.queue.lock().unwrap_or_else(|e| e.into_inner());
                while queue.pending.is_empty() { queue = service.changed.wait(queue).unwrap_or_else(|e| e.into_inner()); }
                queue.next().expect("non-empty notification queue")
            };
            if !settings(&app).0 {
                service.queue.lock().unwrap_or_else(|e| e.into_inner()).finish(); continue;
            }
            let mut desktop = false;
            if settings(&app).1 {
                if let Some(window) = app.get_webview_window(LABEL) {
                    if service.is_ready() {
                        let emitted = window.emit("overlay://show", Some(&notice)).is_ok();
                        if emitted {
                            // Acknowledge React's commit before starting the native display timer.
                            let deadline = Instant::now() + Duration::from_secs(3);
                            let mut queue = service.queue.lock().unwrap_or_else(|e| e.into_inner());
                            while !queue.acknowledged && Instant::now() < deadline {
                                let remaining = deadline.saturating_duration_since(Instant::now());
                                queue = service.changed.wait_timeout(queue, remaining).unwrap_or_else(|e| e.into_inner()).0;
                            }
                            if queue.acknowledged {
                                drop(queue);
                                desktop = position_overlay(&app, &window).and_then(|_| window.show()).is_ok();
                                if desktop { keep_on_top(&window); }
                            }
                        }
                    }
                }
                if !desktop { diagnostics::warn_once("overlay-fallback", "overlay.fallback", "Overlay unavailable or presentation not acknowledged; falling back to launcher notification"); }
            }
            if !desktop {
                if let Err(error) = app.emit_to("main", "achievement://unlocked", &notice) { diagnostics::error("notification.inline", &error.to_string()); }
            }
            diagnostics::info("notification.display", &format!("game={} achievement={} target={}", notice.game_id, notice.achievement_id, if desktop { "desktop" } else { "inline" }));
            let deadline = Instant::now() + Duration::from_millis(notice.duration_ms);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(200));
                if !settings(&app).0 { break; }
                if desktop {
                    if let Some(window) = app.get_webview_window(LABEL) { keep_on_top(&window); }
                }
            }
            if let Some(window) = app.get_webview_window(LABEL) {
                let _ = window.hide(); let _ = window.emit("overlay://show", Option::<AchievementNotice>::None);
            }
            service.queue.lock().unwrap_or_else(|e| e.into_inner()).finish();
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}

fn position_overlay(app: &tauri::AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
    let monitors = app.available_monitors()?;
    #[cfg(windows)]
    let foreground_rect = unsafe {
        use windows_sys::Win32::{Graphics::Gdi::{MonitorFromWindow, GetMonitorInfoW, MONITORINFO, MONITOR_DEFAULTTONEAREST}, UI::WindowsAndMessaging::GetForegroundWindow};
        let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed(); info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) != 0 { Some((info.rcMonitor.left, info.rcMonitor.top)) } else { None }
    };
    #[cfg(not(windows))] let foreground_rect: Option<(i32, i32)> = None;
    let monitor = monitors.iter().find(|m| foreground_rect == Some((m.position().x, m.position().y))).or_else(|| monitors.first());
    if let Some(monitor) = monitor {
        let scale = monitor.scale_factor();
        let width = (420.0 * scale).round() as u32; let height = (150.0 * scale).round() as u32;
        let margin = (22.0 * scale).round() as i32;
        window.set_size(tauri::PhysicalSize::new(width, height))?;
        window.set_position(tauri::PhysicalPosition::new(monitor.position().x + monitor.size().width as i32 - width as i32 - margin,
            monitor.position().y + monitor.size().height as i32 - height as i32 - margin))?;
    }
    window.set_ignore_cursor_events(true)?; window.set_focusable(false)?; window.set_always_on_top(true)
}
fn keep_on_top(window: &WebviewWindow) {
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() { unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_NOACTIVATE};
        SetWindowPos(hwnd.0 as _, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    } }
}
#[tauri::command]
pub fn overlay_ready(window: WebviewWindow, service: State<'_, NotificationService>) -> Result<Option<AchievementNotice>, String> {
    if window.label() != LABEL { return Err("仅通知窗口可以注册".into()); }
    *service.ready.lock().unwrap_or_else(|e| e.into_inner()) = true;
    Ok(service.queue.lock().unwrap_or_else(|e| e.into_inner()).current.clone())
}
#[tauri::command]
pub fn overlay_presented(window: WebviewWindow, service: State<'_, NotificationService>, id: String) {
    if window.label() != LABEL { return; }
    let mut queue = service.queue.lock().unwrap_or_else(|e| e.into_inner());
    if queue.current.as_ref().is_some_and(|notice| notice.id == id) { queue.acknowledged = true; service.changed.notify_all(); }
}
#[tauri::command]
pub fn test_achievement_notifications(app: tauri::AppHandle) -> Result<(), String> {
    if !settings(&app).0 { return Err("请先开启成就通知".into()); }
    for i in 1..=3 { enqueue(&app, "notification-test", i, &format!("测试成就 {i} / 3"), "这是通知排队测试，不会修改游戏或解锁记录。", None); }
    diagnostics::info("notification.test", "Three test notifications enqueued; no achievements modified"); Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn notice(id: i64) -> AchievementNotice { AchievementNotice { id:id.to_string(), game_id:"test".into(), achievement_id:id,
        game_title:"test".into(), name:"test".into(), description:String::new(), icon_url:None, duration_ms:DISPLAY_MS } }
    #[test] fn fifo_keeps_a_large_burst() {
        let mut queue = NoticeQueue::default(); for i in 0..100 { assert!(queue.push(notice(i))); }
        for i in 0..100 { assert_eq!(queue.next().unwrap().achievement_id, i); queue.finish(); }
        assert!(queue.pending.is_empty()); assert!(queue.seen.is_empty());
    }
    #[test] fn deduplicates_pending_and_current_then_releases() {
        let mut queue = NoticeQueue::default(); assert!(queue.push(notice(1))); assert!(!queue.push(notice(1)));
        queue.next(); assert!(!queue.push(notice(1))); queue.finish(); assert!(queue.push(notice(1)));
    }
}
