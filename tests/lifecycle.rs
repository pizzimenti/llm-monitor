use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_llm-monitor")
}

fn test_root() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("llm-monitor-test-{}-{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).expect("create test root");
    dir
}

fn run_cmd(root: &Path, args: &[&str]) -> Output {
    let log_root = root.join("logs").join("sessions");
    let state_root = root.join("state");
    fs::create_dir_all(&log_root).expect("create log root");
    fs::create_dir_all(&state_root).expect("create state root");

    Command::new(bin_path())
        .args(args)
        .env("PROJECT_ROOT", root)
        .env("LOG_ROOT", &log_root)
        .env("STATE_ROOT", &state_root)
        .output()
        .expect("run llm-monitor command")
}

fn out_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn lifecycle_start_status_stop() {
    let root = test_root();

    let status_before = run_cmd(&root, &["status"]);
    assert!(
        status_before.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&status_before.stderr)
    );
    assert!(out_text(&status_before).contains("status=stopped"));

    let start = run_cmd(
        &root,
        &[
            "start",
            "0.2",
            "2",
            "--mode",
            "auto",
            "--require-metrics",
            "core",
            "--escalate",
            "none",
        ],
    );
    assert!(
        start.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );
    assert!(out_text(&start).contains("started pid="));

    thread::sleep(Duration::from_millis(350));

    let status_running = run_cmd(&root, &["status"]);
    assert!(
        status_running.status.success(),
        "status running failed: {}",
        String::from_utf8_lossy(&status_running.stderr)
    );
    assert!(out_text(&status_running).contains("status=running"));

    let stop = run_cmd(&root, &["stop"]);
    assert!(
        stop.status.success(),
        "stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    let stop_text = out_text(&stop);
    assert!(
        stop_text.contains("stopped pid=") || stop_text.contains("monitor was not running"),
        "unexpected stop output: {}",
        stop_text
    );

    let status_after = run_cmd(&root, &["status"]);
    assert!(
        status_after.status.success(),
        "status after failed: {}",
        String::from_utf8_lossy(&status_after.stderr)
    );
    assert!(out_text(&status_after).contains("status=stopped"));

    let _ = fs::remove_dir_all(root);
}
