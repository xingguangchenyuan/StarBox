use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use rusqlite::{backup::Backup, params, Connection};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tauri::State;
use uuid::Uuid;

use crate::state::AppState;

const FORMAT_VERSION: u32 = 1;
const ASSET_DIRS: [&str; 2] = ["covers", "achievement_icons"];

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupManifest {
    format_version: u32,
    exported_at: String,
    source_data_dir: String,
    source_version: String,
}

fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    let source_type = match std::fs::symlink_metadata(source) {
        Ok(metadata) => metadata.file_type(),
        // 缓存目录是按需创建的；没有缓存时仍应能导出数据库备份。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("读取目录失败：{}", source.display()))
        }
    };
    if source_type.is_symlink() || !source_type.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(destination)
        .with_context(|| format!("创建目录失败：{}", destination.display()))?;
    for item in std::fs::read_dir(source)
        .with_context(|| format!("读取目录失败：{}", source.display()))?
    {
        let item = item?;
        let kind = item.file_type()?;
        let target = destination.join(item.file_name());
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            copy_directory(&item.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(item.path(), &target)
                .with_context(|| format!("复制文件失败：{}", item.path().display()))?;
        }
    }
    Ok(())
}

fn copy_database(source: &Connection, destination: &mut Connection) -> rusqlite::Result<()> {
    let backup = Backup::new(source, destination)?;
    backup.run_to_completion(128, Duration::from_millis(20), Some(|_| {}))
}

fn integrity_check(conn: &Connection) -> Result<()> {
    let result: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if result != "ok" {
        return Err(anyhow!("数据库完整性检查失败：{result}"));
    }
    let violations: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_foreign_key_check",
        [],
        |row| row.get(0),
    )?;
    if violations != 0 {
        return Err(anyhow!("备份中有 {violations} 条外键不一致记录"));
    }
    Ok(())
}

#[tauri::command(async)]
pub fn export_backup(state: State<'_, AppState>, parent_dir: String) -> Result<String, String> {
    export_backup_inner(&state, &parent_dir).map_err(|error| error.to_string())
}

fn export_backup_inner(state: &AppState, parent_dir: &str) -> Result<String> {
    let parent = PathBuf::from(parent_dir.trim())
        .canonicalize()
        .context("备份目标文件夹不存在或无法访问")?;
    if !parent.is_dir() {
        return Err(anyhow!("请选择一个已存在的文件夹"));
    }
    let data_root = state.data_dir.canonicalize().unwrap_or_else(|_| state.data_dir.clone());
    if parent.starts_with(&data_root) {
        return Err(anyhow!("备份目标不能放在星匣数据目录内，请选择其他文件夹"));
    }

    let nonce = Uuid::new_v4().simple().to_string();
    let folder_name = format!(
        "StarBox-Backup-{}-{}",
        Utc::now().format("%Y%m%d-%H%M%S"),
        &nonce[..8]
    );
    let backup_dir = parent.join(folder_name);
    std::fs::create_dir(&backup_dir).context("创建备份文件夹失败")?;

    let result = (|| -> Result<()> {
        let database_path = backup_dir.join("starbox.db");
        {
            let conn = state.db();
            conn.execute("VACUUM INTO ?1", params![database_path.to_string_lossy()])
                .context("创建数据库快照失败")?;
        }
        // 跨设备恢复时绝不接管来源机器上的 PID。
        {
            let snapshot = Connection::open(&database_path)?;
            crate::db::recover_open_sessions(&snapshot, &[])?;
            snapshot.execute("DELETE FROM running_sessions", [])?;
        }
        for name in ASSET_DIRS {
            copy_directory(&state.data_dir.join(name), &backup_dir.join(name))?;
        }
        let manifest = BackupManifest {
            format_version: FORMAT_VERSION,
            exported_at: Utc::now().to_rfc3339(),
            source_data_dir: state.data_dir.display().to_string(),
            source_version: env!("CARGO_PKG_VERSION").to_string(),
        };
        let manifest_path = backup_dir.join("manifest.json");
        std::fs::write(manifest_path, serde_json::to_vec_pretty(&manifest)?)
            .context("写入备份说明失败")?;
        Ok(())
    })();

    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&backup_dir);
        return Err(error);
    }
    Ok(backup_dir.display().to_string())
}

#[tauri::command(async)]
pub fn restore_backup(state: State<'_, AppState>, backup_dir: String) -> Result<String, String> {
    restore_backup_inner(&state, &backup_dir).map_err(|error| error.to_string())
}

fn restore_backup_inner(state: &AppState, backup_dir: &str) -> Result<String> {
    // 与启动、移除共用门闩：校验“无运行中游戏”后，不能再并发启动或移除。
    let _operation = state.operation_lock.lock().unwrap_or_else(|error| error.into_inner());
    if !state.procs.lock().unwrap_or_else(|error| error.into_inner()).is_empty()
        || !state.recovered.lock().unwrap_or_else(|error| error.into_inner()).is_empty()
    {
        return Err(anyhow!("恢复前请先退出所有正在运行的游戏"));
    }

    let backup_dir = PathBuf::from(backup_dir.trim())
        .canonicalize()
        .context("备份文件夹不存在或无法访问")?;
    let manifest: BackupManifest = serde_json::from_slice(
        &std::fs::read(backup_dir.join("manifest.json")).context("找不到 manifest.json，无法识别备份")?,
    )
    .context("备份说明文件无效")?;
    if manifest.format_version != FORMAT_VERSION {
        return Err(anyhow!("不支持此备份格式版本：{}", manifest.format_version));
    }
    if manifest.exported_at.trim().is_empty() || manifest.source_version.trim().is_empty() {
        return Err(anyhow!("备份说明缺少必要信息"));
    }
    let source_data_dir = PathBuf::from(&manifest.source_data_dir);
    if !source_data_dir.is_absolute() {
        return Err(anyhow!("备份中的来源数据目录无效"));
    }
    let source_db = backup_dir.join("starbox.db");
    if !source_db.is_file() {
        return Err(anyhow!("备份中缺少 starbox.db"));
    }

    let nonce = Uuid::new_v4().simple().to_string();
    let work_dir = state.data_dir.join(format!(".restore-{}", nonce));
    let restored_assets = work_dir.join("assets");
    let restored_asset_folder = format!("restored-{}", nonce);
    let mut published_assets = Vec::new();
    std::fs::create_dir(&work_dir).context("创建恢复暂存目录失败")?;

    let result = (|| -> Result<String> {
        let staged_db_path = work_dir.join("starbox.db");
        std::fs::copy(&source_db, &staged_db_path).context("复制备份数据库失败")?;
        let staged_db = Connection::open(&staged_db_path).context("打开备份数据库失败")?;
        // 允许从旧版 StarBox 备份恢复，并在暂存副本上执行现有数据库迁移。
        crate::db::init(&staged_db, &staged_db_path).context("备份数据库迁移失败")?;
        staged_db.execute("DELETE FROM running_sessions", [])?;
        integrity_check(&staged_db)?;

        std::fs::create_dir(&restored_assets).context("创建图片暂存目录失败")?;
        for name in ASSET_DIRS {
            let staged_dir = restored_assets.join(name);
            copy_directory(&backup_dir.join(name), &staged_dir)?;
            if staged_dir.is_dir() {
                let final_dir = state.data_dir.join(name).join(&restored_asset_folder);
                // 先登记，复制中断时也能清理不完整的目录。
                published_assets.push(final_dir.clone());
                copy_directory(&staged_dir, &final_dir)?;
            }
        }
        rebase_asset_paths(
            &staged_db,
            &source_data_dir,
            &state.data_dir,
            &restored_asset_folder,
        )?;
        integrity_check(&staged_db)?;

        let rollback_path = state.data_dir.join(format!(
            "starbox-before-restore-{}-{}.db",
            Utc::now().format("%Y%m%d-%H%M%S"),
            &nonce[..8]
        ));
        {
            let mut active = state.db();
            let mut rollback = Connection::open(&rollback_path)
                .context("创建恢复前数据库快照失败")?;
            copy_database(&active, &mut rollback).context("保存恢复前数据库失败")?;
            crate::db::recover_open_sessions(&rollback, &[])?;
            rollback.execute("DELETE FROM running_sessions", [])?;
            drop(rollback);

            let restore_result = copy_database(&staged_db, &mut active);
            if let Err(restore_error) = restore_result {
                let rollback = Connection::open(&rollback_path)
                    .context("恢复失败，且无法打开恢复前数据库")?;
                if let Err(rollback_error) = copy_database(&rollback, &mut active) {
                    return Err(anyhow!(
                        "恢复失败：{restore_error}；自动回滚也失败：{rollback_error}。恢复前数据库保存在 {}",
                        rollback_path.display()
                    ));
                }
                return Err(anyhow!(
                    "恢复失败：{restore_error}。原数据已自动恢复，快照保存在 {}",
                    rollback_path.display()
                ));
            }
        }
        Ok(format!(
            "备份已恢复；恢复前的数据快照保存在 {}",
            rollback_path.display()
        ))
    })();

    state.local_achievements.clear();
    let _ = std::fs::remove_dir_all(&work_dir);
    if result.is_err() {
        for path in published_assets {
            let _ = std::fs::remove_dir_all(path);
        }
    }
    result
}

fn rebase_one(
    value: &str,
    source_data_dir: &Path,
    destination_assets: &Path,
    restored_asset_folder: &str,
) -> Option<Option<String>> {
    if value.starts_with("https:")
        || value.starts_with("http:")
        || value.starts_with("data:")
        || value.starts_with("blob:")
    {
        return None;
    }
    for name in ASSET_DIRS {
        let Ok(relative) = Path::new(value).strip_prefix(source_data_dir.join(name)) else {
            continue;
        };
        if relative.components().any(|part| !matches!(part, Component::Normal(_))) {
            return Some(None);
        }
        let destination = destination_assets
            .join(name)
            .join(restored_asset_folder)
            .join(relative);
        return Some(destination.is_file().then(|| destination.to_string_lossy().to_string()));
    }
    None
}

fn rebase_asset_paths(
    conn: &Connection,
    source_data_dir: &Path,
    destination_assets: &Path,
    restored_asset_folder: &str,
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    let games: Vec<(String, Option<String>, Option<String>)> = {
        let mut stmt = tx.prepare("SELECT id, cover_path, banner_path FROM games")?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    for (id, cover, banner) in games {
        if let Some(value) = cover.as_deref().and_then(|path| rebase_one(path, source_data_dir, destination_assets, restored_asset_folder)) {
            tx.execute("UPDATE games SET cover_path = ?1 WHERE id = ?2", params![value, id])?;
        }
        if let Some(value) = banner.as_deref().and_then(|path| rebase_one(path, source_data_dir, destination_assets, restored_asset_folder)) {
            tx.execute("UPDATE games SET banner_path = ?1 WHERE id = ?2", params![value, id])?;
        }
    }
    let achievements: Vec<(i64, Option<String>, Option<String>)> = {
        let mut stmt = tx.prepare("SELECT id, icon_url, icon_gray_url FROM achievements")?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    for (id, icon, gray_icon) in achievements {
        if let Some(value) = icon.as_deref().and_then(|path| rebase_one(path, source_data_dir, destination_assets, restored_asset_folder)) {
            tx.execute("UPDATE achievements SET icon_url = ?1 WHERE id = ?2", params![value, id])?;
        }
        if let Some(value) = gray_icon.as_deref().and_then(|path| rebase_one(path, source_data_dir, destination_assets, restored_asset_folder)) {
            tx.execute("UPDATE achievements SET icon_gray_url = ?1 WHERE id = ?2", params![value, id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_optional_asset_directory_is_treated_as_empty() {
        let id = Uuid::new_v4().simple().to_string();
        let root = std::env::temp_dir().join(format!("starbox-backup-test-{id}"));
        let missing = root.join("not-created-yet");
        let destination = root.join("backup-assets");

        copy_directory(&missing, &destination).unwrap();
        assert!(!destination.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rebase_only_maps_assets_in_known_backup_folders() {
        let id = Uuid::new_v4().simple().to_string();
        let root = std::env::temp_dir().join(format!("starbox-backup-test-{id}"));
        let source = root.join("source");
        let destination = root.join("destination");
        let source_cover = source.join("covers").join("42.jpg");
        let destination_cover = destination.join("covers").join("restored-test").join("42.jpg");
        std::fs::create_dir_all(source_cover.parent().unwrap()).unwrap();
        std::fs::create_dir_all(destination_cover.parent().unwrap()).unwrap();
        std::fs::write(&source_cover, b"source").unwrap();
        std::fs::write(&destination_cover, b"restored").unwrap();

        let mapped = rebase_one(
            &source_cover.to_string_lossy(),
            &source,
            &destination,
            "restored-test",
        );
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(mapped, Some(Some(destination_cover.to_string_lossy().to_string())));
        assert_eq!(
            rebase_one(
                "https://example.invalid/42.jpg",
                &source,
                &destination,
                "restored-test",
            ),
            None
        );
        assert_eq!(
            rebase_one("outside.jpg", &source, &destination, "restored-test"),
            None
        );
    }
}
