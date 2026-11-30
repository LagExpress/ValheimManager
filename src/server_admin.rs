use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::sftp::{is_strictly_inside, RemoteClient, RemoteEntry};
use crate::sync::{LogLevel, Progress, SyncConfig, SyncLog};

const MAX_LIST_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteWorldEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_backup: bool,
    pub file_count: usize,
    pub total_bytes: u64,
    pub modified_epoch: Option<u64>,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccessLists {
    pub admins: String,
    pub banned: String,
    pub permitted: String,
}

impl AccessLists {
    pub fn parse_entries(text: &str) -> Vec<(String, Option<String>)> {
        let mut out = Vec::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
                continue;
            }
            if let Some((id, note)) = trimmed.split_once("//") {
                let id = id.trim();
                if !id.is_empty() {
                    let note = note.trim();
                    out.push((id.to_string(), (!note.is_empty()).then(|| note.to_string())));
                }
            } else {
                out.push((trimmed.to_string(), None));
            }
        }
        out
    }

    pub fn add_entry(text: &str, id: &str, note: Option<&str>) -> Result<String, String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("Player ID cannot be empty.".into());
        }
        if id.contains('\n') || id.contains('\r') {
            return Err("Player ID cannot contain newlines.".into());
        }
        if Self::parse_entries(text)
            .iter()
            .any(|(existing, _)| existing == id)
        {
            return Err(format!("ID {} is already in the list.", id));
        }

        let line = match note.map(str::trim).filter(|n| !n.is_empty()) {
            Some(note) => format!("{} // {}", id, note.replace(['\r', '\n'], " ")),
            None => id.to_string(),
        };

        let mut lines: Vec<String> = text.lines().map(|l| l.trim_end().to_string()).collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.push(line);
        Ok(format!("{}\n", lines.join("\n")))
    }

    pub fn remove_entry(text: &str, id: &str) -> String {
        let target = id.trim();
        let mut lines = Vec::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            let entry_id = trimmed
                .split_once("//")
                .map(|(lhs, _)| lhs.trim())
                .unwrap_or(trimmed);
            if !trimmed.is_empty()
                && !trimmed.starts_with("//")
                && !trimmed.starts_with('#')
                && entry_id == target
            {
                continue;
            }
            lines.push(raw.trim_end());
        }
        if lines.is_empty() {
            String::new()
        } else {
            format!("{}\n", lines.join("\n"))
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ServerAdminSnapshot {
    #[allow(dead_code)]
    pub save_dir: String,
    pub worlds: Vec<RemoteWorldEntry>,
    pub lists: AccessLists,
}

#[derive(Debug, Clone)]
pub enum ServerAdminAction {
    Refresh,
    SaveAccessLists(AccessLists),
    DownloadWorld {
        world: RemoteWorldEntry,
        dest_zip: PathBuf,
    },
    UploadWorld {
        local_path: PathBuf,
        world_name: String,
        existing_world: Option<RemoteWorldEntry>,
        backup_dir: Option<PathBuf>,
    },
    DeleteWorld {
        world: RemoteWorldEntry,
        backup_dir: Option<PathBuf>,
    },
}

pub struct ServerAdminRequest {
    pub config: SyncConfig,
    pub action: ServerAdminAction,
    pub cancel: Arc<AtomicBool>,
}

pub enum ServerAdminEvent {
    Progress(Progress),
    Log(SyncLog),
    Snapshot(ServerAdminSnapshot),
    Completed(Result<String, String>),
}

pub type AdminEventSink = dyn Fn(ServerAdminEvent) + Send + Sync;

fn log(sink: &AdminEventSink, level: LogLevel, message: impl Into<String>) {
    sink(
        SyncLog {
            level,
            message: message.into(),
        }
        .into(),
    );
}

impl From<SyncLog> for ServerAdminEvent {
    fn from(log: SyncLog) -> Self {
        Self::Log(log)
    }
}

pub fn utc_timestamp_compact() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", y, m, d, hour, min, sec)
}

pub fn sanitize_filename_component(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['_', '.']);
    if trimmed.is_empty() {
        "server".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn is_safe_world_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains('\0')
        && !trimmed.contains("..")
}

pub fn normalize_save_dir(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        crate::sync::DEFAULT_VALHEIM_SAVE_DIR.to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    }
}

pub fn group_world_entries(
    worlds_root: &str,
    dir_entries: &[RemoteEntry],
    dir_children: &BTreeMap<String, Vec<RemoteEntry>>,
) -> Vec<RemoteWorldEntry> {
    let root = worlds_root.trim_end_matches('/');
    let mut worlds = Vec::new();
    let mut flat_groups: BTreeMap<String, Vec<&RemoteEntry>> = BTreeMap::new();

    for entry in dir_entries {
        if entry.is_symlink || !is_safe_world_name(&entry.name) {
            continue;
        }
        if entry.is_dir {
            let children = dir_children.get(&entry.name);
            let mut files = Vec::new();
            let mut total_bytes = 0u64;
            let mut latest_mtime = entry.mtime;
            if let Some(children) = children {
                for child in children {
                    if !child.is_dir && !child.is_symlink {
                        files.push(format!("{}/{}/{}", root, entry.name, child.name));
                        total_bytes += child.size;
                        latest_mtime = match (latest_mtime, child.mtime) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (a, b) => a.or(b),
                        };
                    }
                }
            }
            files.sort();
            let is_backup = entry.name.contains("_backup_");
            worlds.push(RemoteWorldEntry {
                name: entry.name.clone(),
                is_dir: true,
                is_backup,
                file_count: files.len(),
                total_bytes,
                modified_epoch: latest_mtime,
                files,
            });
        } else {
            let base = entry
                .name
                .strip_suffix(".db.old")
                .or_else(|| entry.name.strip_suffix(".fwl.old"))
                .or_else(|| entry.name.strip_suffix(".db"))
                .or_else(|| entry.name.strip_suffix(".fwl"));
            if let Some(base) = base {
                flat_groups.entry(base.to_string()).or_default().push(entry);
            }
        }
    }

    for (name, entries) in flat_groups {
        let mut files: Vec<String> = entries
            .iter()
            .map(|e| format!("{}/{}", root, e.name))
            .collect();
        files.sort();
        let total_bytes: u64 = entries.iter().map(|e| e.size).sum();
        let modified_epoch = entries.iter().filter_map(|e| e.mtime).max();
        worlds.push(RemoteWorldEntry {
            is_backup: name.contains("_backup_"),
            name,
            is_dir: false,
            file_count: files.len(),
            total_bytes,
            modified_epoch,
            files,
        });
    }

    worlds.sort_by(|a, b| {
        a.is_backup
            .cmp(&b.is_backup)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    worlds
}

pub fn spawn_admin_worker(
    request: ServerAdminRequest,
    sink: Arc<AdminEventSink>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let result = run_admin_action(request, sink.as_ref());
        sink(ServerAdminEvent::Completed(result));
    })
}

fn run_admin_action(request: ServerAdminRequest, sink: &AdminEventSink) -> Result<String, String> {
    if request.config.host.trim().is_empty() || request.config.username.trim().is_empty() {
        return Err("Host and username are required.".into());
    }
    let save_dir = normalize_save_dir(&request.config.valheim_save_dir);
    let worlds_root = format!("{}/worlds_local", save_dir);

    log(
        sink,
        LogLevel::Info,
        format!(
            "Connecting to {}:{} as {}...",
            request.config.host, request.config.port, request.config.username
        ),
    );
    let (client, fingerprint) = RemoteClient::connect(
        &request.config.host,
        request.config.port,
        &request.config.username,
        &request.config.password,
        &request.config.host_key_sha256,
    )?;
    if let Some(fp) = fingerprint {
        log(sink, LogLevel::Info, format!("Host key SHA256: {}", fp));
    }
    log(sink, LogLevel::Success, "Connected.");

    match request.action {
        ServerAdminAction::Refresh => {
            let snapshot = fetch_snapshot(&client, &save_dir, &worlds_root, sink)?;
            let count = snapshot.worlds.len();
            sink(ServerAdminEvent::Snapshot(snapshot));
            Ok(format!("Loaded {} world/backup entries.", count))
        }
        ServerAdminAction::SaveAccessLists(lists) => {
            log(sink, LogLevel::Info, "Saving access lists to server...");
            client.write_text_file(&format!("{}/adminlist.txt", save_dir), &lists.admins)?;
            client.write_text_file(&format!("{}/bannedlist.txt", save_dir), &lists.banned)?;
            client.write_text_file(&format!("{}/permittedlist.txt", save_dir), &lists.permitted)?;
            let snapshot = fetch_snapshot(&client, &save_dir, &worlds_root, sink)?;
            sink(ServerAdminEvent::Snapshot(snapshot));
            Ok("Access lists saved to server.".into())
        }
        ServerAdminAction::DownloadWorld { world, dest_zip } => {
            backup_world_to_zip(&client, &world, &dest_zip, &request.cancel, sink)?;
            Ok(format!("World saved to {}", dest_zip.display()))
        }
        ServerAdminAction::DeleteWorld { world, backup_dir } => {
            if let Some(dir) = backup_dir {
                let zip_name = format!(
                    "{}-world-{}-{}.zip",
                    sanitize_filename_component(&request.config.server_name),
                    sanitize_filename_component(&world.name),
                    utc_timestamp_compact()
                );
                let dest_zip = dir.join(zip_name);
                log(
                    sink,
                    LogLevel::Info,
                    format!("Backing up '{}' before deletion...", world.name),
                );
                backup_world_to_zip(&client, &world, &dest_zip, &request.cancel, sink)?;
                log(
                    sink,
                    LogLevel::Success,
                    format!("Backup saved to {}", dest_zip.display()),
                );
            }

            if request.cancel.load(Ordering::Relaxed) {
                return Err("Cancelled before deleting world.".into());
            }

            delete_remote_world(&client, &worlds_root, &world, sink)?;
            let snapshot = fetch_snapshot(&client, &save_dir, &worlds_root, sink)?;
            sink(ServerAdminEvent::Snapshot(snapshot));
            Ok(format!("Deleted world '{}'.", world.name))
        }
        ServerAdminAction::UploadWorld {
            local_path,
            world_name,
            existing_world,
            backup_dir,
        } => {
            if !is_safe_world_name(&world_name) {
                return Err(format!("Unsafe world name: {}", world_name));
            }
            if let (Some(existing), Some(dir)) = (existing_world.as_ref(), backup_dir.as_ref()) {
                let zip_name = format!(
                    "{}-world-{}-{}.zip",
                    sanitize_filename_component(&request.config.server_name),
                    sanitize_filename_component(&existing.name),
                    utc_timestamp_compact()
                );
                let dest_zip = dir.join(zip_name);
                log(
                    sink,
                    LogLevel::Info,
                    format!(
                        "Backing up existing '{}' before overwrite...",
                        existing.name
                    ),
                );
                backup_world_to_zip(&client, existing, &dest_zip, &request.cancel, sink)?;
                log(
                    sink,
                    LogLevel::Success,
                    format!("Backup saved to {}", dest_zip.display()),
                );
            }

            if request.cancel.load(Ordering::Relaxed) {
                return Err("Cancelled before uploading world.".into());
            }

            let uploaded = upload_local_world(
                &client,
                &local_path,
                &worlds_root,
                &world_name,
                &request.cancel,
                sink,
            )?;
            let snapshot = fetch_snapshot(&client, &save_dir, &worlds_root, sink)?;
            sink(ServerAdminEvent::Snapshot(snapshot));
            Ok(format!(
                "Uploaded {} file(s) for world '{}'.",
                uploaded, world_name
            ))
        }
    }
}

fn fetch_snapshot(
    client: &RemoteClient,
    save_dir: &str,
    worlds_root: &str,
    sink: &AdminEventSink,
) -> Result<ServerAdminSnapshot, String> {
    log(
        sink,
        LogLevel::Info,
        format!("Listing worlds in {}...", worlds_root),
    );
    let dir_entries = client.list_dir_entries(worlds_root)?;
    let mut dir_children = BTreeMap::new();
    for entry in &dir_entries {
        if entry.is_dir && !entry.is_symlink && is_safe_world_name(&entry.name) {
            let child_dir = format!("{}/{}", worlds_root, entry.name);
            let children = client.list_dir_entries(&child_dir)?;
            dir_children.insert(entry.name.clone(), children);
        }
    }
    let worlds = group_world_entries(worlds_root, &dir_entries, &dir_children);

    log(sink, LogLevel::Info, "Reading access lists...");
    let admins = client
        .read_text_file(&format!("{}/adminlist.txt", save_dir), MAX_LIST_BYTES)?
        .unwrap_or_default();
    let banned = client
        .read_text_file(&format!("{}/bannedlist.txt", save_dir), MAX_LIST_BYTES)?
        .unwrap_or_default();
    let permitted = client
        .read_text_file(&format!("{}/permittedlist.txt", save_dir), MAX_LIST_BYTES)?
        .unwrap_or_default();

    Ok(ServerAdminSnapshot {
        save_dir: save_dir.to_string(),
        worlds,
        lists: AccessLists {
            admins,
            banned,
            permitted,
        },
    })
}

fn backup_world_to_zip(
    client: &RemoteClient,
    world: &RemoteWorldEntry,
    dest_zip: &Path,
    cancel: &AtomicBool,
    sink: &AdminEventSink,
) -> Result<(), String> {
    if world.files.is_empty() {
        return Err(format!(
            "World '{}' contains no files to back up.",
            world.name
        ));
    }
    if let Some(parent) = dest_zip.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {}", parent.display(), e))?;
    }
    let tmp_zip = dest_zip.with_extension("zip.tmp");
    let file = File::create(&tmp_zip)
        .map_err(|e| format!("Could not create {}: {}", tmp_zip.display(), e))?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let total = world.files.len();
    for (idx, remote_path) in world.files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            drop(writer);
            let _ = fs::remove_file(&tmp_zip);
            return Err("World backup cancelled.".into());
        }
        let file_name = remote_path
            .rsplit('/')
            .next()
            .unwrap_or("world_file")
            .to_string();
        let entry_name = format!("{}/{}", world.name, file_name);
        sink(ServerAdminEvent::Progress(Progress {
            current: idx + 1,
            total,
            label: format!("Downloading {}", entry_name),
        }));
        writer
            .start_file(&entry_name, options)
            .map_err(|e| format!("ZIP error: {}", e))?;
        if let Err(err) = client.download_file_to_writer(remote_path, &mut writer) {
            drop(writer);
            let _ = fs::remove_file(&tmp_zip);
            return Err(err);
        }
    }

    writer.finish().map_err(|e| {
        let _ = fs::remove_file(&tmp_zip);
        format!("Could not finalize ZIP: {}", e)
    })?;
    fs::rename(&tmp_zip, dest_zip).map_err(|e| {
        let _ = fs::remove_file(&tmp_zip);
        format!("Could not save {}: {}", dest_zip.display(), e)
    })?;
    Ok(())
}

fn delete_remote_world(
    client: &RemoteClient,
    worlds_root: &str,
    world: &RemoteWorldEntry,
    sink: &AdminEventSink,
) -> Result<(), String> {
    if !is_safe_world_name(&world.name) {
        return Err(format!("Refusing unsafe world name: {}", world.name));
    }
    if world.is_dir {
        let target = format!("{}/{}", worlds_root, world.name);
        log(sink, LogLevel::Info, format!("Removing {}...", target));
        client.remove_dir_recursive(&target, worlds_root)?;
    } else {
        for remote in &world.files {
            if !is_strictly_inside(remote, worlds_root) {
                return Err(format!(
                    "Refusing unsafe path outside worlds_local: {}",
                    remote
                ));
            }
            client.remove_file(remote)?;
        }
    }
    Ok(())
}

fn upload_local_world(
    client: &RemoteClient,
    local_path: &Path,
    worlds_root: &str,
    world_name: &str,
    cancel: &AtomicBool,
    sink: &AdminEventSink,
) -> Result<usize, String> {
    let target_dir = format!("{}/{}", worlds_root, world_name);
    client.ensure_dir(&target_dir)?;

    let ext = local_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if local_path.is_dir() {
        let mut files = Vec::new();
        for entry in WalkDir::new(local_path).follow_links(false).max_depth(2) {
            let entry =
                entry.map_err(|e| format!("Could not read {}: {}", local_path.display(), e))?;
            if entry.file_type().is_symlink() {
                return Err(format!(
                    "Refusing symlink in world folder: {}",
                    entry.path().display()
                ));
            }
            if entry.file_type().is_file() {
                files.push(entry.path().to_path_buf());
            }
        }
        let total = files.len();
        for (idx, path) in files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("World upload cancelled.".into());
            }
            let fname = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| "Invalid local file name".to_string())?;
            let remote = format!("{}/{}", target_dir, fname);
            sink(ServerAdminEvent::Progress(Progress {
                current: idx + 1,
                total,
                label: format!("Uploading {}", fname),
            }));
            client.upload(path, &remote)?;
        }
        return Ok(total);
    }

    if ext == "zip" {
        let file = File::open(local_path)
            .map_err(|e| format!("Could not open {}: {}", local_path.display(), e))?;
        let mut archive = ZipArchive::new(file)
            .map_err(|e| format!("Invalid ZIP {}: {}", local_path.display(), e))?;
        let temp_dir = std::env::temp_dir().join(format!(
            "valheim-world-upload-{}-{}",
            std::process::id(),
            utc_timestamp_compact()
        ));
        fs::create_dir_all(&temp_dir).map_err(|e| format!("Could not create temp dir: {}", e))?;
        let mut uploaded = 0usize;
        let total = archive.len();
        for idx in 0..total {
            if cancel.load(Ordering::Relaxed) {
                let _ = fs::remove_dir_all(&temp_dir);
                return Err("World upload cancelled.".into());
            }
            let mut entry = archive
                .by_index(idx)
                .map_err(|e| format!("ZIP error: {}", e))?;
            if entry.is_dir() {
                continue;
            }
            let Some(fname) = entry.enclosed_name().and_then(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
            }) else {
                continue;
            };
            let tmp_file = temp_dir.join(&fname);
            let mut out = File::create(&tmp_file).map_err(|e| format!("Temp file error: {}", e))?;
            io::copy(&mut entry, &mut out).map_err(|e| format!("Extract error: {}", e))?;
            drop(out);
            sink(ServerAdminEvent::Progress(Progress {
                current: idx + 1,
                total,
                label: format!("Uploading {}", fname),
            }));
            client.upload(&tmp_file, &format!("{}/{}", target_dir, fname))?;
            uploaded += 1;
        }
        let _ = fs::remove_dir_all(&temp_dir);
        return Ok(uploaded);
    }

    // Single .db or .fwl file (also upload matching sibling if present)
    let mut files = vec![local_path.to_path_buf()];
    if let Some(stem) = local_path.file_stem().and_then(|s| s.to_str()) {
        if let Some(parent) = local_path.parent() {
            let sibling_ext = if ext == "db" { "fwl" } else { "db" };
            let sibling = parent.join(format!("{}.{}", stem, sibling_ext));
            if sibling.is_file() {
                files.push(sibling);
            }
        }
    }
    let total = files.len();
    for (idx, path) in files.iter().enumerate() {
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "Invalid file name".to_string())?;
        sink(ServerAdminEvent::Progress(Progress {
            current: idx + 1,
            total,
            label: format!("Uploading {}", fname),
        }));
        client.upload(path, &format!("{}/{}", target_dir, fname))?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_timestamp_is_compact_15_chars() {
        let ts = utc_timestamp_compact();
        assert_eq!(ts.len(), 15);
        assert_eq!(ts.as_bytes()[8], b'-');
    }

    #[test]
    fn safe_world_name_rejects_traversal() {
        assert!(is_safe_world_name("VILLaTACHITO"));
        assert!(is_safe_world_name("My_World-1"));
        assert!(!is_safe_world_name(""));
        assert!(!is_safe_world_name(".."));
        assert!(!is_safe_world_name("a/b"));
        assert!(!is_safe_world_name("a\\b"));
    }

    #[test]
    fn group_world_entries_handles_dirs_backups_and_flat_files() {
        let dir_entries = vec![
            RemoteEntry {
                name: "VILLaTACHITO".into(),
                is_dir: true,
                is_symlink: false,
                size: 0,
                mtime: Some(100),
            },
            RemoteEntry {
                name: "VILLaTACHITO_backup_auto-20261130".into(),
                is_dir: true,
                is_symlink: false,
                size: 0,
                mtime: Some(90),
            },
            RemoteEntry {
                name: "LegacyWorld.db".into(),
                is_dir: false,
                is_symlink: false,
                size: 500,
                mtime: Some(80),
            },
            RemoteEntry {
                name: "LegacyWorld.fwl".into(),
                is_dir: false,
                is_symlink: false,
                size: 50,
                mtime: Some(81),
            },
        ];
        let mut children = BTreeMap::new();
        children.insert(
            "VILLaTACHITO".into(),
            vec![
                RemoteEntry {
                    name: "VILLaTACHITO.db".into(),
                    is_dir: false,
                    is_symlink: false,
                    size: 1000,
                    mtime: Some(105),
                },
                RemoteEntry {
                    name: "VILLaTACHITO.fwl".into(),
                    is_dir: false,
                    is_symlink: false,
                    size: 100,
                    mtime: Some(105),
                },
            ],
        );

        let grouped = group_world_entries(
            "/.config/unity3d/IronGate/Valheim/worlds_local",
            &dir_entries,
            &children,
        );
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[0].name, "LegacyWorld");
        assert!(!grouped[0].is_backup);
        assert_eq!(grouped[0].total_bytes, 550);
        assert_eq!(grouped[1].name, "VILLaTACHITO");
        assert!(!grouped[1].is_backup);
        assert_eq!(grouped[1].total_bytes, 1100);
        assert_eq!(grouped[2].name, "VILLaTACHITO_backup_auto-20261130");
        assert!(grouped[2].is_backup);
    }

    #[test]
    fn access_lists_add_remove_and_preserve_comments() {
        let initial = "// List admin players IDs\n76561198000000001 // Host\n";
        let added = AccessLists::add_entry(initial, "76561198000000002", Some("Mod")).unwrap();
        assert!(added.contains("// List admin players IDs"));
        assert!(added.contains("76561198000000002 // Mod"));
        assert!(AccessLists::add_entry(&added, "76561198000000001", None).is_err());

        let removed = AccessLists::remove_entry(&added, "76561198000000001");
        let parsed = AccessLists::parse_entries(&removed);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "76561198000000002");
        assert!(removed.contains("// List admin players IDs"));
    }
}
