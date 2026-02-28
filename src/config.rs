use std::env;
use std::io;
use std::path::{Path, PathBuf};

pub struct AppConfig {
    pub project_root: PathBuf,
    pub log_root: PathBuf,
    pub state_root: PathBuf,
    pub interval_default: u64,
    pub top_every_default: u64,
}

impl AppConfig {
    pub fn load() -> io::Result<Self> {
        let project_root = match env::var("PROJECT_ROOT") {
            Ok(v) => PathBuf::from(v),
            Err(_) => default_project_root()?,
        };

        let log_root = match env::var("LOG_ROOT") {
            Ok(v) => PathBuf::from(v),
            Err(_) => project_root.join("logs").join("sessions"),
        };

        let state_root = match env::var("STATE_ROOT") {
            Ok(v) => PathBuf::from(v),
            Err(_) => project_root.join("state"),
        };

        let interval_default = env::var("INTERVAL_DEFAULT")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(2);

        let top_every_default = env::var("TOP_EVERY_DEFAULT")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(15);

        validate_existing_root(&project_root, "PROJECT_ROOT")?;

        Ok(Self {
            project_root,
            log_root,
            state_root,
            interval_default,
            top_every_default,
        })
    }

    pub fn ensure_dirs(&self) -> io::Result<()> {
        std::fs::create_dir_all(&self.log_root)?;
        std::fs::create_dir_all(&self.state_root)
            .and_then(|_| validate_configured_root(&self.log_root, "LOG_ROOT"))
            .and_then(|_| validate_configured_root(&self.state_root, "STATE_ROOT"))
    }
}

fn default_project_root() -> io::Result<PathBuf> {
    let current_exe = env::current_exe()?;
    if let Some(bin_dir) = current_exe.parent() {
        let is_bin_dir = bin_dir.file_name().map(|n| n == "bin").unwrap_or(false);
        if is_bin_dir {
            if let Some(parent) = bin_dir.parent() {
                return Ok(parent.to_path_buf());
            }
        }
    }
    env::current_dir()
}

fn validate_existing_root(path: &Path, label: &str) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} must not be a symlink: {}", label, path.display()),
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} must be a directory: {}", label, path.display()),
        ));
    }
    let _ = std::fs::canonicalize(path)?;
    Ok(())
}

fn validate_configured_root(path: &Path, label: &str) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} must not be a symlink: {}", label, path.display()),
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} must be a directory: {}", label, path.display()),
        ));
    }
    let _ = std::fs::canonicalize(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "llm-monitor-config-test-{}-{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn ensure_dirs_rejects_symlink_log_root() {
        let root = temp_dir();
        let real_log = root.join("real-logs");
        std::fs::create_dir_all(&real_log).expect("create real log dir");
        let link_log = root.join("logs-link");
        symlink(&real_log, &link_log).expect("create log symlink");

        let cfg = AppConfig {
            project_root: root.clone(),
            log_root: link_log,
            state_root: root.join("state"),
            interval_default: 2,
            top_every_default: 15,
        };

        let err = cfg
            .ensure_dirs()
            .expect_err("ensure_dirs must reject symlink log root");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ensure_dirs_rejects_symlink_state_root() {
        let root = temp_dir();
        let real_state = root.join("real-state");
        std::fs::create_dir_all(&real_state).expect("create real state dir");
        let link_state = root.join("state-link");
        symlink(&real_state, &link_state).expect("create state symlink");

        let cfg = AppConfig {
            project_root: root.clone(),
            log_root: root.join("logs"),
            state_root: link_state,
            interval_default: 2,
            top_every_default: 15,
        };

        let err = cfg
            .ensure_dirs()
            .expect_err("ensure_dirs must reject symlink state root");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        let _ = std::fs::remove_dir_all(root);
    }
}
