use crate::config::AppConfig;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
const EPERM: i32 = 1;

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn setsid() -> i32;
    fn getuid() -> u32;
    fn geteuid() -> u32;
    fn getgid() -> u32;
    fn chown(pathname: *const i8, owner: u32, group: u32) -> i32;
}

pub fn pid_file_path(cfg: &AppConfig) -> PathBuf {
    cfg.state_root.join("monitor.pid")
}

pub fn session_file_path(cfg: &AppConfig) -> PathBuf {
    cfg.state_root.join("current_session")
}

pub fn read_trimmed(path: &Path) -> io::Result<Option<String>> {
    reject_symlink(path)?;
    if !path.exists() {
        return Ok(None);
    }
    let mut raw = String::new();
    OpenOptions::new()
        .read(true)
        .open(path)?
        .read_to_string(&mut raw)?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed))
    }
}

pub fn write_atomic(path: &Path, content: &str) -> io::Result<()> {
    ensure_parent_secure(path)?;
    reject_symlink(path)?;
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp"),
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)?;
    f.write_all(content.as_bytes())?;
    f.sync_all()?;
    reject_symlink(path)?;
    fs::rename(tmp_path, path)
}

pub fn is_pid_running(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: `kill` is called with signal 0 for existence/permission check only.
    let rc = unsafe { kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(EPERM) => true,
        _ => false,
    }
}

pub fn send_sigterm(pid: i32) -> io::Result<()> {
    send_signal(pid, SIGTERM)
}

pub fn send_sigkill(pid: i32) -> io::Result<()> {
    send_signal(pid, SIGKILL)
}

fn send_signal(pid: i32, sig: i32) -> io::Result<()> {
    // SAFETY: POSIX kill call with caller-provided pid and fixed signal.
    let rc = unsafe { kill(pid, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn session_id_now() -> String {
    let output = Command::new("date").arg("+%Y%m%d-%H%M%S").output();
    if let Ok(out) = output {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("session-{}", secs)
}

pub fn iso8601_now() -> String {
    let output = Command::new("date").arg("--iso-8601=seconds").output();
    if let Ok(out) = output {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    secs.to_string()
}

pub fn detach_session() -> io::Result<()> {
    // SAFETY: Calling POSIX setsid in child pre-exec context.
    let rc = unsafe { setsid() };
    if rc == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn current_uid_gid() -> (u32, u32) {
    // SAFETY: getuid/getgid are thread-safe libc accessors.
    let uid = unsafe { getuid() };
    // SAFETY: getuid/getgid are thread-safe libc accessors.
    let gid = unsafe { getgid() };
    (uid, gid)
}

pub fn effective_uid() -> u32 {
    // SAFETY: geteuid is a thread-safe libc accessor.
    unsafe { geteuid() }
}

pub fn is_effective_root() -> bool {
    effective_uid() == 0
}

pub fn chown_path(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let Some(path_str) = path.to_str() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not valid UTF-8",
        ));
    };
    let c_path = CString::new(path_str).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains interior null byte",
        )
    })?;
    // SAFETY: `c_path` is a valid, null-terminated C string and uid/gid are plain values.
    let rc = unsafe { chown(c_path.as_ptr(), uid, gid) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn reject_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing symlink path {}", path.display()),
                ))
            } else {
                Ok(())
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn ensure_parent_secure(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path has no parent: {}", path.display()),
        ));
    };
    let meta = fs::symlink_metadata(parent)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing symlink parent {}", parent.display()),
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("parent is not directory {}", parent.display()),
        ));
    }
    Ok(())
}

pub fn pid_matches_monitor_collector(pid: i32, expected_session: Option<&str>) -> io::Result<bool> {
    if pid <= 0 {
        return Ok(false);
    }

    let cmdline_path = PathBuf::from(format!("/proc/{}/cmdline", pid));
    let raw = fs::read(&cmdline_path)?;
    if raw.is_empty() {
        return Ok(false);
    }

    let args: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect();
    Ok(cmdline_matches_monitor_collector(&args, expected_session))
}

fn cmdline_matches_monitor_collector(args: &[String], expected_session: Option<&str>) -> bool {
    if args.is_empty() {
        return false;
    }

    let exe = &args[0];
    let exe_name = Path::new(exe)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if exe_name != "llm-monitor" {
        return false;
    }

    if !args.iter().any(|a| a == "collect") {
        return false;
    }

    if let Some(session) = expected_session {
        if session.is_empty() {
            return true;
        }
        return args.iter().any(|a| a == session);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn temp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "llm-monitor-lifecycle-test-{}-{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn write_atomic_rejects_symlink_target() {
        let dir = temp_dir();
        let real = dir.join("real.txt");
        let link = dir.join("link.txt");
        fs::write(&real, "x").expect("write real");
        symlink(&real, &link).expect("create symlink");

        let err = write_atomic(&link, "abc\n").expect_err("must reject symlink");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn read_trimmed_rejects_symlink_target() {
        let dir = temp_dir();
        let real = dir.join("real.txt");
        let link = dir.join("link.txt");
        fs::write(&real, "hello\n").expect("write real");
        symlink(&real, &link).expect("create symlink");

        let err = read_trimmed(&link).expect_err("must reject symlink");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cmdline_identity_match_requires_collect_and_session() {
        let args = vec![
            "/tmp/llm-monitor".to_string(),
            "collect".to_string(),
            "/tmp/session-1".to_string(),
            "1".to_string(),
            "2".to_string(),
        ];
        assert!(cmdline_matches_monitor_collector(
            &args,
            Some("/tmp/session-1")
        ));
        assert!(!cmdline_matches_monitor_collector(
            &args,
            Some("/tmp/other")
        ));
    }

    #[test]
    fn cmdline_identity_rejects_non_monitor_binary() {
        let args = vec!["/usr/bin/bash".to_string(), "collect".to_string()];
        assert!(!cmdline_matches_monitor_collector(&args, None));
    }
}
