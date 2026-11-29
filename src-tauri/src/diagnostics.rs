//! Bounded, local-only JSONL diagnostics. Never record credentials, launch arguments or DB contents.
use std::{collections::HashMap, fs::{self, OpenOptions}, io::Write, path::{Path, PathBuf}, sync::{Mutex, OnceLock}, time::{Duration, Instant}};
use chrono::Utc;
use serde::Serialize;
use tauri::{Manager, State};
use crate::state::AppState;

const MAX_BYTES: u64 = 1024 * 1024;
const ARCHIVES: usize = 3;
struct LogState { directory: PathBuf, last: HashMap<String, Instant> }
static LOG: OnceLock<Mutex<LogState>> = OnceLock::new();

pub fn init(data_dir: &Path) {
    let directory = data_dir.join("logs");
    if fs::create_dir_all(&directory).is_ok() {
        let _ = LOG.set(Mutex::new(LogState { directory, last: HashMap::new() }));
    }
    info("app.start", &format!("StarBox {} / {} / {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH));
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        error("app.panic", &panic.to_string());
        previous(panic);
    }));
}

fn replace_ascii_case(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() { return text.into(); }
    let lower = text.to_ascii_lowercase();
    let target = needle.to_ascii_lowercase();
    let mut result = String::new();
    let mut cursor = 0;
    while let Some(offset) = lower[cursor..].find(&target) {
        let index = cursor + offset;
        result.push_str(&text[cursor..index]); result.push_str(replacement);
        cursor = index + needle.len();
    }
    result.push_str(&text[cursor..]); result
}

pub fn sanitize(message: &str) -> String {
    let mut text: String = message.chars().take(4000).collect();
    for variable in ["USERPROFILE", "APPDATA", "LOCALAPPDATA", "PUBLIC"] {
        if let Ok(value) = std::env::var(variable) {
            if !value.is_empty() {
                text = replace_ascii_case(&text, &value, "<personal-dir>");
                text = replace_ascii_case(&text, &value.replace('\\', "/"), "<personal-dir>");
            }
        }
    }
    // Remove query-string credentials even if a network library embeds its URL in an error.
    for key in ["key=", "api_key=", "apikey=", "access_token=", "token=", "password=", "secret=", "steamid="] {
        let mut offset = 0;
        loop {
            let lower = text.to_ascii_lowercase();
            let Some(found) = lower[offset..].find(key) else { break };
            let start = offset + found + key.len();
            let mut value_start = start;
            while value_start < text.len() && matches!(text.as_bytes()[value_start], b' ' | b'"' | b'\'') { value_start += 1; }
            let end = text[value_start..].find(['&', ' ', '\r', '\n', '"', '\'', ')', '}']).map(|n| value_start + n).unwrap_or(text.len());
            text.replace_range(start..end, "<redacted>");
            offset = start + "<redacted>".len();
        }
    }
    // Keys and SteamID64 may also appear without a parameter name.
    let mut safe = String::new();
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        if (token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit())) ||
           (token.len() == 17 && token.bytes().all(|b| b.is_ascii_digit())) {
            out.push_str("<redacted>");
        } else { out.push_str(token); }
        token.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() { token.push(c); }
        else { flush(&mut token, &mut safe); safe.push(c); }
    }
    flush(&mut token, &mut safe);
    // Redact absolute Windows paths, including game paths on non-system drives.
    let bytes = safe.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let drive = i + 2 < bytes.len() && bytes[i].is_ascii_alphabetic() && bytes[i+1] == b':' &&
            matches!(bytes[i+2], b'\\' | b'/') && (i == 0 || !bytes[i-1].is_ascii_alphanumeric());
        let unc = i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i+1] == b'\\';
        if drive || unc {
            output.extend_from_slice(b"<path>");
            while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r' | b'"' | b'\'' | b'|' | b',' | b';') { i += 1; }
        } else { output.push(bytes[i]); i += 1; }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn sanitize_export(raw: &str) -> String {
    // Sanitize each record separately: do not truncate an entire diagnostic file to one message's limit.
    let mut output = String::new();
    for line in raw.lines() {
        if let Ok(mut entry) = serde_json::from_str::<serde_json::Value>(line) {
            if let Some(message) = entry.get("message").and_then(|m| m.as_str()) {
                let safe = sanitize(message); entry["message"] = serde_json::Value::String(safe);
            }
            output.push_str(&entry.to_string());
        } else { output.push_str(&sanitize(line)); }
        output.push('\n');
    }
    output
}

fn rotate(directory: &Path, incoming: u64, limit: u64) -> std::io::Result<()> {
    let current = directory.join("starbox.jsonl");
    if fs::metadata(&current).map(|m| m.len()).unwrap_or(0) + incoming <= limit { return Ok(()); }
    let oldest = directory.join(format!("starbox.{ARCHIVES}.jsonl"));
    if oldest.exists() { fs::remove_file(oldest)?; }
    for n in (1..ARCHIVES).rev() {
        let source = directory.join(format!("starbox.{n}.jsonl"));
        if source.exists() { fs::rename(source, directory.join(format!("starbox.{}.jsonl", n + 1)))?; }
    }
    if current.exists() { fs::rename(current, directory.join("starbox.1.jsonl"))?; }
    Ok(())
}

fn record(level: &str, category: &str, message: &str, throttle: Option<&str>) {
    let Some(log) = LOG.get() else { return };
    let Ok(mut state) = log.lock() else { return };
    if let Some(key) = throttle {
        if state.last.get(key).is_some_and(|last| last.elapsed() < Duration::from_secs(60)) { return; }
        if state.last.len() > 512 { state.last.clear(); }
        state.last.insert(key.into(), Instant::now());
    }
    let line = serde_json::json!({ "time": Utc::now().to_rfc3339(), "level": level,
        "category": category, "message": sanitize(message), "version": env!("CARGO_PKG_VERSION") }).to_string() + "\n";
    // The file is opened only for a single append, so rotation/export never holds a live file handle.
    let result = rotate(&state.directory, line.len() as u64, MAX_BYTES).and_then(|_| {
        let mut file = OpenOptions::new().create(true).append(true).open(state.directory.join("starbox.jsonl"))?;
        file.write_all(line.as_bytes())?; file.flush()
    });
    if result.is_err() { eprintln!("StarBox diagnostic log could not be written"); }
}
pub fn info(category: &str, message: &str) { record("info", category, message, None); }
pub fn error(category: &str, message: &str) { record("error", category, message, None); }
pub fn warn_once(key: &str, category: &str, message: &str) { record("warning", category, message, Some(key)); }

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticStatus {
    logs_dir: String, log_files: usize, log_bytes: u64, overlay_ready: bool, queued_notifications: usize,
    local_achievement_cache: crate::local_achievements::CacheStats,
}
#[tauri::command]
pub fn get_diagnostic_status(app: tauri::AppHandle, state: State<'_, AppState>) -> DiagnosticStatus {
    let directory = state.data_dir.join("logs");
    let entries = fs::read_dir(&directory).into_iter().flatten().flatten().filter_map(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("starbox") && name.ends_with(".jsonl") { entry.metadata().ok().map(|m| m.len()) } else { None }
    }).collect::<Vec<_>>();
    let service = app.state::<crate::notifications::NotificationService>();
    DiagnosticStatus { logs_dir: directory.display().to_string(), log_files: entries.len(), log_bytes: entries.iter().sum(),
        overlay_ready: service.is_ready(), queued_notifications: service.pending_count(),
        local_achievement_cache: state.local_achievements.stats() }
}
#[tauri::command]
pub fn report_client_diagnostic(level: String, message: String) {
    let level = if level == "warning" { "warning" } else { "error" };
    let safe = sanitize(&message);
    record(level, "frontend", &safe, Some(&format!("frontend:{safe}")));
}
#[tauri::command(async)]
pub fn open_diagnostic_dir(state: State<'_, AppState>) -> Result<(), String> {
    let directory = state.data_dir.join("logs");
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    std::process::Command::new("explorer").arg(directory).spawn().map(|_| ()).map_err(|e| e.to_string())
}
#[tauri::command(async)]
pub fn export_diagnostics(app: tauri::AppHandle, state: State<'_, AppState>, parent_dir: String) -> Result<String, String> {
    let parent = fs::canonicalize(&parent_dir).map_err(|_| "请选择一个可写的现有文件夹".to_string())?;
    if !parent.is_dir() { return Err("导出位置不是文件夹".into()); }
    let output = parent.join(format!("StarBox-diagnostics-{}-{}", Utc::now().format("%Y%m%d-%H%M%S"), &uuid::Uuid::new_v4().to_string()[..8]));
    fs::create_dir(&output).map_err(|e| e.to_string())?;
    let result = (|| -> anyhow::Result<()> {
        // Never copy the library database, settings, credentials, game saves or command-line arguments.
        if let Some(log) = LOG.get() {
            let guard = log.lock().map_err(|_| anyhow::anyhow!("日志繁忙"))?;
            for index in 0..=ARCHIVES {
                let name = if index == 0 { "starbox.jsonl".to_string() } else { format!("starbox.{index}.jsonl") };
                let source = guard.directory.join(&name);
                if source.is_file() {
                    let raw = fs::read_to_string(source)?;
                    fs::write(output.join(name), sanitize_export(&raw))?;
                }
            }
        }
        let counts = { let conn = state.db(); (
            conn.query_row("SELECT COUNT(*) FROM games", [], |r| r.get::<_, i64>(0)).unwrap_or(0),
            conn.query_row("SELECT COUNT(*) FROM achievements", [], |r| r.get::<_, i64>(0)).unwrap_or(0)) };
        let status = get_diagnostic_status(app.clone(), state.clone());
        let report = serde_json::json!({ "version": env!("CARGO_PKG_VERSION"), "exportedAt": Utc::now().to_rfc3339(),
            "os": std::env::consts::OS, "arch": std::env::consts::ARCH, "gameCount": counts.0, "achievementCount": counts.1,
            "overlayReady": status.overlay_ready, "queuedNotifications": status.queued_notifications,
            "localAchievementCache": status.local_achievement_cache,
            "overlayCompatibility": "Windowed/borderless fullscreen only; exclusive fullscreen is not guaranteed. No process injection.",
            "privacy": "No API keys, SteamID64, DB, saves or launch arguments. Personal/absolute paths and common credential tokens redacted." });
        fs::write(output.join("report.json"), serde_json::to_vec_pretty(&report)?)?;
        Ok(())
    })();
    match result {
        Ok(()) => { info("diagnostics.export", "Sanitized diagnostics exported"); Ok(output.display().to_string()) },
        Err(error) => { self::error("diagnostics.export", &error.to_string()); Err(format!("导出诊断信息失败：{error}；未完成文件夹：{}", output.display())) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn redacts_credentials_ids_and_paths() {
        let input = "https://example.test/?key=abcdef1234567890abcdef1234567890&steamid=76561198012345678 token=secret-value\nfailed: D:\\Games\\Private Game\\game.exe";
        let safe = sanitize(input);
        for secret in ["abcdef1234567890abcdef1234567890", "76561198012345678", "secret-value", "Private Game"] { assert!(!safe.contains(secret)); }
        assert!(safe.contains("<redacted>")); assert!(safe.contains("<path>"));
        assert!(sanitize("https://store.steampowered.com").contains("https://"));
    }
    #[test] fn export_preserves_long_logs_and_valid_json() {
        let raw = (0..200).map(|n| serde_json::json!({"time": n, "message": "key=quoted-secret test message"}).to_string() + "\n").collect::<String>();
        let exported = sanitize_export(&raw);
        assert_eq!(exported.lines().count(), 200);
        assert!(exported.len() > 4000); assert!(!exported.contains("quoted-secret"));
        for line in exported.lines() { serde_json::from_str::<serde_json::Value>(line).unwrap(); }
        assert!(!sanitize("token=\"quoted-secret\"").contains("quoted-secret"));
    }
    #[test] fn rotation_keeps_a_bounded_number_of_archives() {
        let dir = std::env::temp_dir().join(format!("starbox-log-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        for _ in 0..10 { rotate(&dir, 20, 25).unwrap(); fs::write(dir.join("starbox.jsonl"), [b'x'; 20]).unwrap(); }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), ARCHIVES + 1);
        fs::remove_dir_all(&dir).unwrap();
    }
}
