use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ssh2::{FileStat, FileType, HashType, Session, Sftp};
use walkdir::WalkDir;

use crate::sync::IgnoreMatcher;

pub const REMOTE_ROOT: &str = "/BepInEx";
pub const WRAPPER_PATH: &str = "/valheim_server.x86_64";
pub const WRAPPER_BIN_PATH: &str = "/valheim_server.x86_64.bin";
pub const DATA_LINK_PATH: &str = "/valheim_server.x86_64_Data";
pub const DATA_TARGET: &str = "valheim_server_Data";
pub const DOORSTOP_LIBS_PATH: &str = "/doorstop_libs";
pub const DOORSTOP_LIB_FILE_PATH: &str = "/doorstop_libs/libdoorstop_x64.so";
pub const BEPINEX_PRELOADER_PATH: &str = "/BepInEx/core/BepInEx.Preloader.dll";
pub const WRAPPER_SCRIPT: &str = include_str!("assets/valheim_server_wrapper.sh");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WrapperStatus {
    Skipped,
    Intact,
    ElfNeedsRename,
    Missing,
    #[default]
    Unknown,
}

impl WrapperStatus {
    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        match self {
            WrapperStatus::Skipped => "custom launcher checks disabled",
            WrapperStatus::Intact => "wrapper intact",
            WrapperStatus::ElfNeedsRename => "game binary needs rename",
            WrapperStatus::Missing => "wrapper missing",
            WrapperStatus::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct WrapperReport {
    pub status: WrapperStatus,
    pub installed: bool,
    pub renamed_elf: bool,
    pub symlink_created: bool,
    pub symlink_present: bool,
    pub doorstop_libs_created: bool,
    pub doorstop_libs_present: bool,
    pub doorstop_lib_uploaded: bool,
    pub bepinex_core_uploaded: bool,
    pub warnings: Vec<String>,
}

/// The disabled path must not evaluate the closure: it may access or replace
/// hosting-provider-owned executables and data links outside BepInEx.
fn with_launcher_management(
    enabled: bool,
    operation: impl FnOnce() -> Result<WrapperReport, String>,
) -> Result<WrapperReport, String> {
    if enabled {
        operation()
    } else {
        Ok(WrapperReport {
            status: WrapperStatus::Skipped,
            ..Default::default()
        })
    }
}

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub mtime: Option<u64>,
}

pub fn is_strictly_inside(path: &str, allowed_root: &str) -> bool {
    let norm_root = format!("/{}", allowed_root.trim_matches('/'));
    let norm_path = format!("/{}", path.trim_matches('/'));
    if norm_root == "/" || norm_path == "/" {
        return false;
    }
    if norm_path.split('/').any(|part| part == ".." || part == ".") {
        return false;
    }
    norm_path
        .strip_prefix(&norm_root)
        .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
}

pub struct RemoteClient {
    sftp: Sftp,
    _session: Session,
}

impl RemoteClient {
    pub fn connect(
        host: &str,
        port: u16,
        username: &str,
        password: &str,
        expected_fingerprint: &str,
    ) -> Result<(Self, Option<String>), String> {
        let host = host.trim();
        let username = username.trim();
        let addrs = (host, port)
            .to_socket_addrs()
            .map_err(|e| format!("Could not resolve {}:{}: {}", host, port, e))?;

        let mut stream = None;
        let mut last_error = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(15)) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last_error = Some(e),
            }
        }

        let stream = stream.ok_or_else(|| {
            format!(
                "Could not connect to {}:{}: {}",
                host,
                port,
                last_error
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "no addresses resolved".to_string())
            )
        })?;

        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

        let mut session =
            Session::new().map_err(|e| format!("Could not create SSH session: {}", e))?;
        session.set_tcp_stream(stream);
        session.set_timeout(15000);
        session
            .handshake()
            .map_err(|e| format!("SSH handshake failed: {}", e))?;

        let fingerprint = session.host_key_hash(HashType::Sha256).map(hex_bytes);
        let expected = expected_fingerprint
            .trim()
            .strip_prefix("SHA256:")
            .unwrap_or(expected_fingerprint.trim());
        if expected.is_empty() {
            let actual = fingerprint.as_deref().ok_or_else(|| {
                "SSH server did not provide a SHA-256 host key fingerprint".to_string()
            })?;
            return Err(format!(
                "SSH server key is not trusted yet. Verify fingerprint SHA256:{} out of band, then enter its 64-character hex value in the server key field and reconnect.",
                actual
            ));
        }
        if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(
                "Trusted server key must be a 64-character SHA-256 hex fingerprint.".to_string(),
            );
        }
        if fingerprint
            .as_deref()
            .is_none_or(|actual| !actual.eq_ignore_ascii_case(expected))
        {
            return Err(format!(
                "SSH server host key mismatch. Expected SHA256:{}, received SHA256:{}.",
                expected,
                fingerprint.as_deref().unwrap_or("unavailable")
            ));
        }

        session
            .userauth_password(username, password)
            .map_err(|e| format!("Password authentication failed: {}", e))?;

        if !session.authenticated() {
            return Err("Password authentication failed".to_string());
        }

        let sftp = session
            .sftp()
            .map_err(|e| format!("Could not open SFTP subsystem: {}", e))?;

        Ok((
            Self {
                sftp,
                _session: session,
            },
            fingerprint,
        ))
    }

    fn chmod(&self, path: &str, mode: u32) -> Result<(), String> {
        let stat = FileStat {
            size: None,
            uid: None,
            gid: None,
            perm: Some(mode),
            atime: None,
            mtime: None,
        };
        self.sftp
            .setstat(Path::new(path), stat)
            .map_err(|e| format!("Could not set permissions on {}: {}", path, e))
    }

    pub fn list_dir_names(&self, dir: &str) -> Result<Vec<String>, String> {
        let entries = self
            .sftp
            .readdir(Path::new(dir))
            .map_err(|e| format!("Could not list {}: {}", dir, e))?;

        Ok(entries
            .into_iter()
            .filter_map(|(path, _)| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| *name != "." && *name != "..")
                    .map(|name| name.to_string())
            })
            .collect())
    }

    pub fn list_dir_entries(&self, dir: &str) -> Result<Vec<RemoteEntry>, String> {
        match self.sftp.lstat(Path::new(dir)) {
            Ok(stat) if stat.is_dir() => {}
            Ok(stat) if stat.file_type() == FileType::Symlink => {
                return Err(format!("Refusing to list symlinked directory: {}", dir));
            }
            Ok(_) => return Err(format!("Remote path is not a directory: {}", dir)),
            Err(error) => {
                let error = std::io::Error::from(error);
                if error.kind() == std::io::ErrorKind::NotFound {
                    return Ok(Vec::new());
                }
                return Err(format!(
                    "Could not inspect remote folder {}: {}",
                    dir, error
                ));
            }
        }

        let entries = self
            .sftp
            .readdir(Path::new(dir))
            .map_err(|e| format!("Could not list {}: {}", dir, e))?;

        let mut out = Vec::new();
        for (path, stat) in entries {
            let Some(name) = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| *name != "." && *name != "..")
            else {
                continue;
            };
            out.push(RemoteEntry {
                name: name.to_string(),
                is_dir: stat.is_dir(),
                is_symlink: stat.file_type() == FileType::Symlink,
                size: stat.size.unwrap_or(0),
                mtime: stat.mtime,
            });
        }
        Ok(out)
    }

    pub fn read_text_file(&self, remote: &str, max_bytes: usize) -> Result<Option<String>, String> {
        match self.sftp.lstat(Path::new(remote)) {
            Ok(stat) if stat.file_type() == FileType::Symlink => {
                return Err(format!("Refusing to read remote symlink: {}", remote));
            }
            Ok(stat) if !stat.is_file() => {
                return Err(format!("Remote path is not a regular file: {}", remote));
            }
            Ok(_) => {}
            Err(error) => {
                let error = std::io::Error::from(error);
                if error.kind() == std::io::ErrorKind::NotFound {
                    return Ok(None);
                }
                return Err(format!("Could not inspect {}: {}", remote, error));
            }
        }

        let mut file = self
            .sftp
            .open(Path::new(remote))
            .map_err(|e| format!("Could not open {}: {}", remote, e))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = file
                .read(&mut chunk)
                .map_err(|e| format!("Could not read {}: {}", remote, e))?;
            if read == 0 {
                break;
            }
            if buf.len() + read > max_bytes {
                return Err(format!(
                    "Remote text file {} exceeds {} bytes",
                    remote, max_bytes
                ));
            }
            buf.extend_from_slice(&chunk[..read]);
        }
        String::from_utf8(buf)
            .map(Some)
            .map_err(|e| format!("Remote file {} is not valid UTF-8: {}", remote, e))
    }

    pub fn write_text_file(&self, remote: &str, content: &str) -> Result<(), String> {
        if let Some((parent, _)) = remote.rsplit_once('/') {
            if !parent.is_empty() {
                self.ensure_dir(parent)?;
            }
        }
        let mut target = self
            .sftp
            .create(Path::new(remote))
            .map_err(|e| format!("Could not create {}: {}", remote, e))?;
        target
            .write_all(content.as_bytes())
            .map_err(|e| format!("Could not write {}: {}", remote, e))?;
        drop(target);
        self.chmod(remote, 0o644)
    }

    pub fn download_file_to_writer(
        &self,
        remote: &str,
        writer: &mut impl Write,
    ) -> Result<u64, String> {
        let stat = self
            .sftp
            .lstat(Path::new(remote))
            .map_err(|e| format!("Could not inspect {}: {}", remote, e))?;
        if stat.file_type() == FileType::Symlink {
            return Err(format!("Refusing to download remote symlink: {}", remote));
        }
        if !stat.is_file() {
            return Err(format!("Remote path is not a regular file: {}", remote));
        }
        let mut source = self
            .sftp
            .open(Path::new(remote))
            .map_err(|e| format!("Could not open {}: {}", remote, e))?;
        let mut buf = [0u8; 65536];
        let mut total = 0u64;
        loop {
            let read = source
                .read(&mut buf)
                .map_err(|e| format!("Could not read {}: {}", remote, e))?;
            if read == 0 {
                break;
            }
            writer
                .write_all(&buf[..read])
                .map_err(|e| format!("Could not write local output for {}: {}", remote, e))?;
            total += read as u64;
        }
        Ok(total)
    }

    pub fn remove_dir_recursive(&self, dir: &str, allowed_root: &str) -> Result<usize, String> {
        if !is_strictly_inside(dir, allowed_root) {
            return Err(format!(
                "Refusing to delete {} outside allowed root {}",
                dir, allowed_root
            ));
        }
        let stat = self
            .sftp
            .lstat(Path::new(dir))
            .map_err(|e| format!("Could not inspect {}: {}", dir, e))?;
        if stat.file_type() == FileType::Symlink {
            return Err(format!("Refusing to delete symlinked directory: {}", dir));
        }
        if !stat.is_dir() {
            return Err(format!("Remote path is not a directory: {}", dir));
        }

        let mut removed = 0usize;
        for entry in self.list_dir_entries(dir)? {
            let child = format!("{}/{}", dir.trim_end_matches('/'), entry.name);
            if entry.is_symlink {
                return Err(format!("Refusing to delete symlink: {}", child));
            } else if entry.is_dir {
                removed += self.remove_dir_recursive(&child, allowed_root)?;
            } else {
                self.remove_file(&child)?;
                removed += 1;
            }
        }
        self.sftp
            .rmdir(Path::new(dir))
            .map_err(|e| format!("Could not remove directory {}: {}", dir, e))?;
        Ok(removed + 1)
    }

    fn root_names(&self) -> Result<Vec<String>, String> {
        self.list_dir_names("/")
    }

    fn read_header(&self, path: &str) -> Result<Vec<u8>, String> {
        let mut file = self
            .sftp
            .open(Path::new(path))
            .map_err(|e| format!("Could not open {}: {}", path, e))?;
        let mut buffer = [0u8; 16];
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("Could not read {}: {}", path, e))?;
        Ok(buffer[..read].to_vec())
    }

    fn remote_directory_exists(&self, path: &str) -> Result<bool, String> {
        match self.sftp.lstat(Path::new(path)) {
            Ok(stat) if stat.is_dir() => Ok(true),
            Ok(stat) if stat.file_type() == FileType::Symlink => Err(format!(
                "Refusing to use remote symlink as a directory: {}",
                path
            )),
            Ok(_) => Err(format!("Remote path is not a directory: {}", path)),
            Err(error) => {
                let error = std::io::Error::from(error);
                if error.kind() == std::io::ErrorKind::NotFound {
                    Ok(false)
                } else {
                    Err(format!(
                        "Could not inspect remote folder {}: {}",
                        path, error
                    ))
                }
            }
        }
    }

    fn remote_file_exists(&self, path: &str) -> Result<bool, String> {
        match self.sftp.lstat(Path::new(path)) {
            Ok(stat) if stat.is_file() => Ok(true),
            Ok(stat) if stat.file_type() == FileType::Symlink => Err(format!(
                "Refusing to use remote symlink as a file: {}",
                path
            )),
            Ok(_) => Err(format!("Remote path is not a file: {}", path)),
            Err(error) => {
                let error = std::io::Error::from(error);
                if error.kind() == std::io::ErrorKind::NotFound {
                    Ok(false)
                } else {
                    Err(format!("Could not inspect remote file {}: {}", path, error))
                }
            }
        }
    }

    fn check_bepinex_runtime_files(&self, report: &mut WrapperReport) {
        if report.doorstop_libs_present {
            match self.remote_file_exists(DOORSTOP_LIB_FILE_PATH) {
                Ok(true) => {}
                Ok(false) => report.warnings.push(format!(
                    "Doorstop library is missing: {}. Upload BepInExPack_Valheim so mods can load.",
                    DOORSTOP_LIB_FILE_PATH
                )),
                Err(error) => report.warnings.push(error),
            }
        }

        match self.remote_file_exists(BEPINEX_PRELOADER_PATH) {
            Ok(true) => {}
            Ok(false) => report.warnings.push(format!(
                "BepInEx preloader is missing: {}. Upload BepInEx/core from BepInExPack_Valheim so mods can load.",
                BEPINEX_PRELOADER_PATH
            )),
            Err(error) => report.warnings.push(error),
        }
    }

    fn write_wrapper(&self) -> Result<(), String> {
        let mut file = self
            .sftp
            .create(Path::new(WRAPPER_PATH))
            .map_err(|e| format!("Could not create {}: {}", WRAPPER_PATH, e))?;
        file.write_all(WRAPPER_SCRIPT.as_bytes())
            .map_err(|e| format!("Could not write {}: {}", WRAPPER_PATH, e))?;
        drop(file);
        self.chmod(WRAPPER_PATH, 0o755)
    }

    pub fn ensure_dir(&self, dir: &str) -> Result<(), String> {
        let mut current = String::new();
        for part in dir.trim_matches('/').split('/') {
            if part.is_empty() {
                continue;
            }
            current.push('/');
            current.push_str(part);

            match self.sftp.lstat(Path::new(&current)) {
                Ok(stat) if stat.is_dir() => {}
                Ok(stat) if stat.file_type() == FileType::Symlink => {
                    return Err(format!(
                        "Refusing to use remote symlink as a directory: {}",
                        current
                    ));
                }
                Ok(_) => {
                    return Err(format!("Remote path is not a directory: {}", current));
                }
                Err(error) => {
                    let error = std::io::Error::from(error);
                    if error.kind() != std::io::ErrorKind::NotFound {
                        return Err(format!(
                            "Could not inspect remote folder {}: {}",
                            current, error
                        ));
                    }
                    self.sftp.mkdir(Path::new(&current), 0o755).map_err(|e| {
                        format!("Could not create remote folder {}: {}", current, e)
                    })?;
                    let created = self.sftp.lstat(Path::new(&current)).map_err(|e| {
                        format!("Could not verify remote folder {}: {}", current, e)
                    })?;
                    if !created.is_dir() {
                        return Err(format!(
                            "Remote path is not a directory after creation: {}",
                            current
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn list_files(
        &self,
        dir: &str,
        base_rel: &str,
        patterns: &IgnoreMatcher,
    ) -> Result<Vec<(String, Option<u64>)>, String> {
        if matches!(base_rel, "config" | "plugins") {
            match self.sftp.lstat(Path::new(REMOTE_ROOT)) {
                Ok(stat) if stat.is_dir() => {}
                Ok(stat) if stat.file_type() == FileType::Symlink => {
                    return Err(format!("Remote tree root is a symlink: {}", REMOTE_ROOT));
                }
                Ok(_) => {
                    return Err(format!(
                        "Remote tree root is not a directory: {}",
                        REMOTE_ROOT
                    ))
                }
                Err(error) => {
                    let error = std::io::Error::from(error);
                    if error.kind() == std::io::ErrorKind::NotFound {
                        return Ok(Vec::new());
                    }
                    return Err(format!("Could not inspect remote tree root: {}", error));
                }
            }
        }

        match self.sftp.lstat(Path::new(dir)) {
            Ok(stat) if stat.is_dir() => {}
            Ok(stat) if stat.file_type() == FileType::Symlink => {
                return Err(format!("Remote tree contains a symlink: {}", dir));
            }
            Ok(_) => return Err(format!("Remote path is not a directory: {}", dir)),
            Err(error) => {
                let error = std::io::Error::from(error);
                if error.kind() == std::io::ErrorKind::NotFound {
                    return Ok(Vec::new());
                }
                return Err(format!(
                    "Could not inspect remote folder {}: {}",
                    dir, error
                ));
            }
        }

        let entries = self
            .sftp
            .readdir(Path::new(dir))
            .map_err(|e| format!("Could not list remote folder {}: {}", dir, e))?;

        let mut files = Vec::new();
        for (path, stat) in entries {
            let name = match path.file_name().and_then(|name| name.to_str()) {
                Some(name) if name != "." && name != ".." => name.to_string(),
                _ => continue,
            };
            let rel = if base_rel.is_empty() {
                name.clone()
            } else {
                format!("{}/{}", base_rel, name)
            };

            if patterns.is_ignored(&rel) {
                continue;
            }

            if stat.file_type() == FileType::Symlink {
                return Err(format!("Remote tree contains a symlink: {}", rel));
            } else if stat.is_dir() {
                let child = format!("{}/{}", dir.trim_end_matches('/'), name);
                files.extend(self.list_files(&child, &rel, patterns)?);
            } else if stat.is_file() {
                files.push((rel, stat.size));
            } else {
                return Err(format!(
                    "Remote tree contains an unsupported file type: {}",
                    rel
                ));
            }
        }

        Ok(files)
    }

    pub fn upload(&self, local: &Path, remote: &str) -> Result<(), String> {
        let mut source = File::open(local)
            .map_err(|e| format!("Could not open local file {}: {}", local.display(), e))?;
        let mut target = self
            .sftp
            .create(Path::new(remote))
            .map_err(|e| format!("Could not create remote file {}: {}", remote, e))?;

        std::io::copy(&mut source, &mut target)
            .map_err(|e| format!("Could not upload {}: {}", remote, e))?;
        drop(target);
        self.chmod(remote, 0o644)
    }

    pub fn remove_file(&self, remote: &str) -> Result<(), String> {
        self.sftp
            .unlink(Path::new(remote))
            .map_err(|e| format!("Could not delete {}: {}", remote, e))
    }

    pub fn clean_empty_dirs(
        &self,
        start_dir: &str,
        patterns: &IgnoreMatcher,
    ) -> Result<(), String> {
        let stop = REMOTE_ROOT;
        let mut current = start_dir.trim_end_matches('/').to_string();

        while current != stop && current.starts_with(&format!("{}/", stop)) {
            let rel = current[stop.len() + 1..].to_string();
            if patterns.is_ignored(&rel) {
                break;
            }

            let entries = match self.sftp.readdir(Path::new(&current)) {
                Ok(entries) => entries,
                Err(_) => break,
            };

            let empty = entries.iter().all(|(path, _)| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == "." || name == "..")
            });
            if !empty {
                break;
            }

            if self.sftp.rmdir(Path::new(&current)).is_err() {
                break;
            }

            current = match current.rsplit_once('/') {
                Some((parent, _)) if !parent.is_empty() => parent.to_string(),
                _ => break,
            };
        }

        Ok(())
    }

    pub fn inspect_wrapper(&self, enabled: bool) -> Result<WrapperReport, String> {
        with_launcher_management(enabled, || self.inspect_wrapper_enabled())
    }

    fn inspect_wrapper_enabled(&self) -> Result<WrapperReport, String> {
        let names = self.root_names()?;
        let mut report = WrapperReport {
            symlink_present: names
                .iter()
                .any(|name| name == "valheim_server.x86_64_Data"),
            ..Default::default()
        };

        match self.remote_directory_exists(DOORSTOP_LIBS_PATH) {
            Ok(true) => report.doorstop_libs_present = true,
            Ok(false) => report.warnings.push(format!(
                "Doorstop library folder is missing: {}. Run Check & Fix Wrapper to create it.",
                DOORSTOP_LIBS_PATH
            )),
            Err(error) => report.warnings.push(error),
        }

        if names.iter().any(|name| name == "valheim_server.x86_64") {
            match self.read_header(WRAPPER_PATH) {
                Ok(header) if header.starts_with(b"\x7fELF") => {
                    report.status = WrapperStatus::ElfNeedsRename;
                }
                Ok(header) if header.starts_with(b"#!") => {
                    report.status = WrapperStatus::Intact;
                }
                Ok(_) => {
                    report.status = WrapperStatus::Unknown;
                }
                Err(e) => {
                    report.status = WrapperStatus::Unknown;
                    report.warnings.push(e);
                }
            }
        } else {
            report.status = WrapperStatus::Missing;
        }

        self.check_bepinex_runtime_files(&mut report);
        Ok(report)
    }

    pub fn check_and_fix_wrapper(
        &self,
        enabled: bool,
        source_bepinex: Option<&Path>,
    ) -> Result<WrapperReport, String> {
        with_launcher_management(enabled, || {
            self.check_and_fix_wrapper_enabled(source_bepinex)
        })
    }

    fn check_and_fix_wrapper_enabled(
        &self,
        source_bepinex: Option<&Path>,
    ) -> Result<WrapperReport, String> {
        let names = self.root_names()?;
        let mut report = WrapperReport::default();
        let mut needs_install = false;

        if self.remote_directory_exists(DOORSTOP_LIBS_PATH)? {
            report.doorstop_libs_present = true;
        } else {
            self.ensure_dir(DOORSTOP_LIBS_PATH)?;
            report.doorstop_libs_created = true;
            report.doorstop_libs_present = true;
        }

        if names.iter().any(|name| name == "valheim_server.x86_64") {
            match self.read_header(WRAPPER_PATH) {
                Ok(header) if header.starts_with(b"\x7fELF") => {
                    report.status = WrapperStatus::ElfNeedsRename;
                    if self.sftp.stat(Path::new(WRAPPER_BIN_PATH)).is_ok() {
                        return Err(format!(
                            "Refusing to replace existing game binary backup {}. Move it aside before repairing the wrapper.",
                            WRAPPER_BIN_PATH
                        ));
                    }
                    self.sftp
                        .rename(Path::new(WRAPPER_PATH), Path::new(WRAPPER_BIN_PATH), None)
                        .map_err(|e| format!("Could not rename the game binary: {}", e))?;
                    self.chmod(WRAPPER_BIN_PATH, 0o755)?;
                    report.renamed_elf = true;
                    needs_install = true;
                }
                Ok(header) if header.starts_with(b"#!") => {
                    report.status = WrapperStatus::Intact;
                }
                Ok(_) => {
                    report.status = WrapperStatus::Unknown;
                    needs_install = true;
                }
                Err(e) => {
                    report.status = WrapperStatus::Unknown;
                    report.warnings.push(e);
                    needs_install = true;
                }
            }
        } else {
            report.status = WrapperStatus::Missing;
            needs_install = true;
        }

        if needs_install {
            self.write_wrapper()?;
            report.installed = true;
            report.status = WrapperStatus::Intact;
        }

        if names
            .iter()
            .any(|name| name == "valheim_server.x86_64_Data")
        {
            report.symlink_present = true;
        } else {
            match self
                .sftp
                .symlink(Path::new(DATA_TARGET), Path::new(DATA_LINK_PATH))
            {
                Ok(()) => {
                    report.symlink_created = true;
                    report.symlink_present = true;
                }
                Err(e) => report
                    .warnings
                    .push(format!("Could not create the data symlink: {}", e)),
            }
        }

        if report.doorstop_libs_present && !self.remote_file_exists(DOORSTOP_LIB_FILE_PATH)? {
            if let Some(local_lib) = source_bepinex.and_then(find_local_doorstop_lib) {
                self.upload(&local_lib, DOORSTOP_LIB_FILE_PATH)?;
                report.doorstop_lib_uploaded = true;
            }
        }

        if !self.remote_file_exists(BEPINEX_PRELOADER_PATH)? {
            if let Some(source) = source_bepinex {
                if let Ok(core_files) = collect_bepinex_core_files(source) {
                    let mut created_dirs = HashSet::new();
                    for (local_path, remote_path) in core_files {
                        if let Some((parent, _)) = remote_path.rsplit_once('/') {
                            if !parent.is_empty() && created_dirs.insert(parent.to_string()) {
                                self.ensure_dir(parent)?;
                            }
                        }
                        self.upload(&local_path, &remote_path)?;
                    }
                    report.bepinex_core_uploaded = true;
                }
            }
        }

        self.check_bepinex_runtime_files(&mut report);
        Ok(report)
    }
}

fn find_local_doorstop_lib(source_bepinex: &Path) -> Option<PathBuf> {
    let candidate = source_bepinex
        .parent()?
        .join("doorstop_libs")
        .join("libdoorstop_x64.so");
    let meta = std::fs::symlink_metadata(&candidate).ok()?;
    if meta.file_type().is_file() && !meta.file_type().is_symlink() {
        Some(candidate)
    } else {
        None
    }
}

fn collect_bepinex_core_files(source_bepinex: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    let core_dir = source_bepinex.join("core");
    let preloader = core_dir.join("BepInEx.Preloader.dll");
    let preloader_meta = std::fs::symlink_metadata(&preloader).map_err(|e| {
        format!(
            "Local BepInEx preloader not found at {}: {}",
            preloader.display(),
            e
        )
    })?;
    if !preloader_meta.file_type().is_file() || preloader_meta.file_type().is_symlink() {
        return Err(format!(
            "Local BepInEx preloader is not a regular file: {}",
            preloader.display()
        ));
    }

    let mut files = Vec::new();
    for entry in WalkDir::new(&core_dir).follow_links(false) {
        let entry = entry.map_err(|e| format!("Could not walk {}: {}", core_dir.display(), e))?;
        if entry.file_type().is_symlink() {
            return Err(format!(
                "Refusing to upload symlink from BepInEx/core: {}",
                entry.path().display()
            ));
        }
        if entry.file_type().is_file() {
            let rel = entry
                .path()
                .strip_prefix(&core_dir)
                .map_err(|e| format!("Could not compute relative path: {}", e))?;
            let rel_str = rel
                .iter()
                .map(|part| part.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            files.push((
                entry.path().to_path_buf(),
                format!("{}/core/{}", REMOTE_ROOT, rel_str),
            ));
        }
    }
    files.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(files)
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{:02x}", byte)).collect()
}

#[cfg(test)]
mod launcher_policy_tests {
    use super::*;

    #[test]
    fn disabled_launcher_management_never_evaluates_remote_operations() {
        let report = with_launcher_management(false, || {
            panic!("Disabled launcher management must not read or modify the remote executable")
        })
        .unwrap();
        assert_eq!(report.status, WrapperStatus::Skipped);
        assert!(!report.installed && !report.renamed_elf && !report.symlink_created);
        assert!(report.warnings.is_empty());
    }

    #[test]
    fn enabled_launcher_management_runs_the_operation_and_preserves_errors() {
        let mut called = false;
        let result = with_launcher_management(true, || {
            called = true;
            Ok(WrapperReport {
                status: WrapperStatus::Intact,
                ..Default::default()
            })
        })
        .unwrap();
        assert!(called);
        assert_eq!(result.status, WrapperStatus::Intact);
        assert_eq!(
            with_launcher_management(true, || Err("provider denied replacement".into()))
                .unwrap_err(),
            "provider denied replacement"
        );
    }

    #[test]
    fn wrapper_and_remote_path_use_the_same_doorstop_library_folder() {
        assert_eq!(DOORSTOP_LIBS_PATH, "/doorstop_libs");
        assert_eq!(DOORSTOP_LIB_FILE_PATH, "/doorstop_libs/libdoorstop_x64.so");
        assert_eq!(
            BEPINEX_PRELOADER_PATH,
            "/BepInEx/core/BepInEx.Preloader.dll"
        );
        assert!(WRAPPER_SCRIPT.contains("$BASEDIR/doorstop_libs"));
        assert!(WRAPPER_SCRIPT.contains("$BASEDIR/doorstop_libs/libdoorstop_x64.so"));
        assert!(WRAPPER_SCRIPT.contains("$BASEDIR/BepInEx/core/BepInEx.Preloader.dll"));
    }

    #[test]
    fn local_doorstop_and_bepinex_core_discovery() {
        let temp = tempfile::tempdir().unwrap();
        let bepinex = temp.path().join("BepInEx");
        std::fs::create_dir_all(bepinex.join("core").join("sub")).unwrap();
        assert!(find_local_doorstop_lib(&bepinex).is_none());
        assert!(collect_bepinex_core_files(&bepinex).is_err());

        std::fs::create_dir_all(temp.path().join("doorstop_libs")).unwrap();
        let doorstop = temp.path().join("doorstop_libs").join("libdoorstop_x64.so");
        std::fs::write(&doorstop, b"so").unwrap();
        assert_eq!(find_local_doorstop_lib(&bepinex), Some(doorstop));

        std::fs::write(bepinex.join("core").join("BepInEx.Preloader.dll"), b"dll").unwrap();
        std::fs::write(bepinex.join("core").join("sub").join("helper.dll"), b"sub").unwrap();
        let collected = collect_bepinex_core_files(&bepinex).unwrap();
        let remote_paths: Vec<&str> = collected.iter().map(|(_, r)| r.as_str()).collect();
        assert_eq!(
            remote_paths,
            vec![
                "/BepInEx/core/BepInEx.Preloader.dll",
                "/BepInEx/core/sub/helper.dll",
            ]
        );
    }

    #[test]
    fn strictly_inside_rejects_traversal_and_root() {
        assert!(is_strictly_inside(
            "/.config/unity3d/IronGate/Valheim/worlds_local/MyWorld",
            "/.config/unity3d/IronGate/Valheim/worlds_local"
        ));
        assert!(!is_strictly_inside(
            "/.config/unity3d/IronGate/Valheim/worlds_local",
            "/.config/unity3d/IronGate/Valheim/worlds_local"
        ));
        assert!(!is_strictly_inside(
            "/.config/unity3d/IronGate/Valheim/worlds_local_evil/MyWorld",
            "/.config/unity3d/IronGate/Valheim/worlds_local"
        ));
        assert!(!is_strictly_inside(
            "/.config/unity3d/IronGate/Valheim/worlds_local/../adminlist.txt",
            "/.config/unity3d/IronGate/Valheim/worlds_local"
        ));
    }
}
