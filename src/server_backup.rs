use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Instant, UNIX_EPOCH};

use serde::Serialize;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::server_admin::{normalize_save_dir, sanitize_filename_component, utc_timestamp_compact};
use crate::sftp::{RemoteClient, REMOTE_ROOT};
use crate::sync::{LogLevel, Progress, SyncConfig, SyncLog};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSelection {
    pub backup_everything: bool,
    pub exclude_game_binaries: bool,
    pub worlds: bool,
    pub include_world_auto_backups: bool,
    pub access_lists: bool,
    pub mods_plugins: bool,
    pub mods_config: bool,
    pub mods_cache: bool,
    pub bepinex_core: bool,
}

impl Default for BackupSelection {
    fn default() -> Self {
        Self {
            backup_everything: false,
            exclude_game_binaries: true,
            worlds: true,
            include_world_auto_backups: false,
            access_lists: true,
            mods_plugins: true,
            mods_config: true,
            mods_cache: true,
            bepinex_core: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalBackupEntry {
    #[allow(dead_code)]
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub modified_epoch: Option<u64>,
}

pub struct ServerBackupRequest {
    pub config: SyncConfig,
    pub selection: BackupSelection,
    pub output_dir: PathBuf,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Debug, Clone)]
pub struct ServerBackupSummary {
    pub archive_path: PathBuf,
    pub file_count: usize,
    pub total_bytes: u64,
    #[allow(dead_code)]
    pub skipped_count: usize,
    pub elapsed_secs: f32,
}

pub enum ServerBackupEvent {
    Progress(Progress),
    Log(SyncLog),
    Finished(Result<ServerBackupSummary, String>),
}

pub type BackupEventSink = dyn Fn(ServerBackupEvent) + Send + Sync;

#[derive(Serialize)]
struct BackupManifest {
    server_name: String,
    host: String,
    created_utc: String,
    scope: String,
    file_count: usize,
    total_bytes: u64,
    skipped_count: usize,
}

fn log(sink: &BackupEventSink, level: LogLevel, message: impl Into<String>) {
    sink(ServerBackupEvent::Log(SyncLog {
        level,
        message: message.into(),
    }));
}

pub fn is_game_binary_path(rel_from_root: &str) -> bool {
    let norm = rel_from_root.trim_matches('/');
    let top = norm.split('/').next().unwrap_or("");
    matches!(
        top,
        "Steam"
            | "steamcmd"
            | "steamapps"
            | "linux64"
            | "UnityPlayer.so"
            | "steamclient.so"
            | "libsteamwebrtc.so"
            | "valheim_server.x86_64.bin"
            | "valheim_server_Data"
            | "valheim_server.x86_64_Data"
            | "libdecor-0.so.0"
            | "libdecor-cairo.so"
    )
}

pub fn is_bepinex_cache_or_state(rel_under_bepinex: &str) -> bool {
    let norm = rel_under_bepinex.trim_matches('/');
    norm == "LogOutput.log"
        || norm == "cache"
        || norm.starts_with("cache/")
        || norm == "config/PUPSafeGraustenCombiner"
        || norm.starts_with("config/PUPSafeGraustenCombiner/")
        || norm == "config/PUP_FPS"
        || norm.starts_with("config/PUP_FPS/")
        || norm.ends_with(".state.json")
}

pub fn selection_scope_tag(sel: &BackupSelection) -> String {
    if sel.backup_everything {
        return if sel.exclude_game_binaries {
            "full".to_string()
        } else {
            "full-raw".to_string()
        };
    }
    let mut parts = Vec::new();
    if sel.worlds {
        parts.push("worlds");
    }
    if sel.access_lists {
        parts.push("lists");
    }
    if sel.mods_plugins || sel.mods_config || sel.mods_cache {
        parts.push("mods");
    }
    if sel.bepinex_core {
        parts.push("core");
    }
    if parts.is_empty() {
        "custom".to_string()
    } else {
        parts.join("-")
    }
}

pub fn list_local_backups(dir: &Path) -> Vec<LocalBackupEntry> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_zip = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
        if !is_zip {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified_epoch = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        out.push(LocalBackupEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            path,
            size_bytes: meta.len(),
            modified_epoch,
        });
    }
    out.sort_by(|a, b| {
        b.modified_epoch
            .cmp(&a.modified_epoch)
            .then_with(|| b.name.cmp(&a.name))
    });
    out
}

pub fn spawn_backup_worker(
    request: ServerBackupRequest,
    sink: Arc<BackupEventSink>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let res = run_backup(request, sink.as_ref());
        sink(ServerBackupEvent::Finished(res));
    })
}

fn run_backup(
    request: ServerBackupRequest,
    sink: &BackupEventSink,
) -> Result<ServerBackupSummary, String> {
    let started = Instant::now();
    if request.config.host.trim().is_empty() || request.config.username.trim().is_empty() {
        return Err("Host and username are required.".into());
    }
    let sel = &request.selection;
    if !sel.backup_everything
        && !sel.worlds
        && !sel.access_lists
        && !sel.mods_plugins
        && !sel.mods_config
        && !sel.mods_cache
        && !sel.bepinex_core
    {
        return Err("Select at least one backup category.".into());
    }

    fs::create_dir_all(&request.output_dir).map_err(|e| {
        format!(
            "Could not create backup folder {}: {}",
            request.output_dir.display(),
            e
        )
    })?;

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

    let save_dir = normalize_save_dir(&request.config.valheim_save_dir);
    let mut targets: BTreeSet<String> = BTreeSet::new();
    let mut skipped = 0usize;

    log(sink, LogLevel::Info, "Scanning selected server files...");
    if sel.backup_everything {
        collect_remote_tree(
            &client,
            "/",
            sel.exclude_game_binaries,
            &request.cancel,
            &mut targets,
            &mut skipped,
        )?;
    } else {
        if sel.worlds {
            let worlds_dir = format!("{}/worlds_local", save_dir);
            let entries = client.list_dir_entries(&worlds_dir)?;
            for entry in entries {
                if entry.is_symlink {
                    skipped += 1;
                    continue;
                }
                if !sel.include_world_auto_backups && entry.name.contains("_backup_") {
                    continue;
                }
                let full = format!("{}/{}", worlds_dir, entry.name);
                if entry.is_dir {
                    collect_remote_tree(
                        &client,
                        &full,
                        false,
                        &request.cancel,
                        &mut targets,
                        &mut skipped,
                    )?;
                } else {
                    targets.insert(full);
                }
            }
        }
        if sel.access_lists {
            for name in [
                "adminlist.txt",
                "bannedlist.txt",
                "permittedlist.txt",
                "prefs",
            ] {
                let path = format!("{}/{}", save_dir, name);
                if client.read_text_file(&path, 1024 * 1024)?.is_some() {
                    targets.insert(path);
                }
            }
        }
        if sel.mods_plugins {
            collect_remote_tree(
                &client,
                &format!("{}/plugins", REMOTE_ROOT),
                false,
                &request.cancel,
                &mut targets,
                &mut skipped,
            )?;
        }
        if sel.mods_config || sel.mods_cache {
            let mut config_files = BTreeSet::new();
            collect_remote_tree(
                &client,
                &format!("{}/config", REMOTE_ROOT),
                false,
                &request.cancel,
                &mut config_files,
                &mut skipped,
            )?;
            for path in config_files {
                let rel = path
                    .strip_prefix(&format!("{}/", REMOTE_ROOT))
                    .unwrap_or(path.trim_start_matches('/'));
                let is_cache = is_bepinex_cache_or_state(rel);
                if (sel.mods_cache && is_cache) || (sel.mods_config && !is_cache) {
                    targets.insert(path);
                }
            }
        }
        if sel.mods_cache {
            collect_remote_tree(
                &client,
                &format!("{}/cache", REMOTE_ROOT),
                false,
                &request.cancel,
                &mut targets,
                &mut skipped,
            )?;
            let log_path = format!("{}/LogOutput.log", REMOTE_ROOT);
            if client
                .read_text_file(&log_path, 16 * 1024 * 1024)?
                .is_some()
            {
                targets.insert(log_path);
            }
        }
        if sel.bepinex_core {
            for dir in [
                format!("{}/core", REMOTE_ROOT),
                format!("{}/patchers", REMOTE_ROOT),
                "/doorstop_libs".to_string(),
            ] {
                collect_remote_tree(
                    &client,
                    &dir,
                    false,
                    &request.cancel,
                    &mut targets,
                    &mut skipped,
                )?;
            }
            if client
                .read_text_file("/valheim_server.x86_64", 256 * 1024)
                .ok()
                .flatten()
                .is_some()
            {
                targets.insert("/valheim_server.x86_64".to_string());
            }
        }
    }

    if targets.is_empty() {
        return Err("No matching files were found on the server.".into());
    }

    let created_utc = utc_timestamp_compact();
    let scope = selection_scope_tag(sel);
    let archive_name = format!(
        "{}-backup-{}-{}.zip",
        sanitize_filename_component(&request.config.server_name),
        scope,
        created_utc
    );
    let dest_zip = request.output_dir.join(archive_name);
    let tmp_zip = dest_zip.with_extension("zip.tmp");

    log(
        sink,
        LogLevel::Info,
        format!(
            "Downloading {} file(s) into {}...",
            targets.len(),
            dest_zip.display()
        ),
    );

    let file = File::create(&tmp_zip)
        .map_err(|e| format!("Could not create {}: {}", tmp_zip.display(), e))?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let total = targets.len();
    let mut total_bytes = 0u64;
    for (idx, remote_path) in targets.iter().enumerate() {
        if request.cancel.load(Ordering::Relaxed) {
            drop(writer);
            let _ = fs::remove_file(&tmp_zip);
            return Err("Server backup cancelled.".into());
        }
        let zip_entry = remote_path.trim_start_matches('/');
        sink(ServerBackupEvent::Progress(Progress {
            current: idx + 1,
            total,
            label: format!("{} ({:.1} MB)", zip_entry, total_bytes as f64 / 1_048_576.0),
        }));
        writer
            .start_file(zip_entry, options)
            .map_err(|e| format!("ZIP error: {}", e))?;
        match client.download_file_to_writer(remote_path, &mut writer) {
            Ok(bytes) => total_bytes += bytes,
            Err(err) => {
                drop(writer);
                let _ = fs::remove_file(&tmp_zip);
                return Err(err);
            }
        }
    }

    let manifest = BackupManifest {
        server_name: request.config.server_name.clone(),
        host: request.config.host.clone(),
        created_utc,
        scope,
        file_count: total,
        total_bytes,
        skipped_count: skipped,
    };
    if let Ok(json) = serde_json::to_string_pretty(&manifest) {
        writer
            .start_file("backup-manifest.json", options)
            .map_err(|e| format!("ZIP error: {}", e))?;
        writer
            .write_all(json.as_bytes())
            .map_err(|e| format!("ZIP error: {}", e))?;
    }

    writer.finish().map_err(|e| {
        let _ = fs::remove_file(&tmp_zip);
        format!("Could not finalize ZIP: {}", e)
    })?;
    fs::rename(&tmp_zip, &dest_zip).map_err(|e| {
        let _ = fs::remove_file(&tmp_zip);
        format!("Could not save {}: {}", dest_zip.display(), e)
    })?;

    log(
        sink,
        LogLevel::Success,
        format!(
            "Backup complete: {} files ({:.2} MB) saved to {}",
            total,
            total_bytes as f64 / 1_048_576.0,
            dest_zip.display()
        ),
    );

    Ok(ServerBackupSummary {
        archive_path: dest_zip,
        file_count: total,
        total_bytes,
        skipped_count: skipped,
        elapsed_secs: started.elapsed().as_secs_f32(),
    })
}

fn collect_remote_tree(
    client: &RemoteClient,
    dir: &str,
    exclude_binaries: bool,
    cancel: &AtomicBool,
    out: &mut BTreeSet<String>,
    skipped: &mut usize,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Server backup cancelled.".into());
    }
    let entries = client.list_dir_entries(dir)?;
    let prefix = dir.trim_end_matches('/');
    for entry in entries {
        if entry.is_symlink {
            *skipped += 1;
            continue;
        }
        let full = if prefix.is_empty() {
            format!("/{}", entry.name)
        } else {
            format!("{}/{}", prefix, entry.name)
        };
        if exclude_binaries && is_game_binary_path(&full) {
            *skipped += 1;
            continue;
        }
        if entry.is_dir {
            collect_remote_tree(client, &full, exclude_binaries, cancel, out, skipped)?;
        } else {
            out.insert(full);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_binary_and_cache_classifiers_work() {
        assert!(is_game_binary_path("/steamcmd/steamcmd.sh"));
        assert!(is_game_binary_path("/UnityPlayer.so"));
        assert!(!is_game_binary_path("/BepInEx/plugins/PUP_FPS.dll"));
        assert!(!is_game_binary_path(
            "/.config/unity3d/IronGate/Valheim/worlds_local/W.db"
        ));

        assert!(is_bepinex_cache_or_state(
            "config/PUPSafeGraustenCombiner/SafeState.txt"
        ));
        assert!(is_bepinex_cache_or_state(
            "config/PUP_FPS/MultiplayerClientCache/a.records"
        ));
        assert!(is_bepinex_cache_or_state("cache/harmony.bin"));
        assert!(!is_bepinex_cache_or_state("config/PUP FPS.cfg"));
    }

    #[test]
    fn list_local_backups_filters_zips() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.zip"), b"zip").unwrap();
        fs::write(temp.path().join("notes.txt"), b"txt").unwrap();
        let listed = list_local_backups(temp.path());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "a.zip");
    }
}
