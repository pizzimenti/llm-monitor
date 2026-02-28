use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_llm-monitor")
}

fn test_root() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "llm-monitor-policy-test-{}-{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).expect("create test root");
    dir
}

fn run_cmd_with_env(root: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let log_root = root.join("logs").join("sessions");
    let state_root = root.join("state");
    fs::create_dir_all(&log_root).expect("create log root");
    fs::create_dir_all(&state_root).expect("create state root");

    let mut cmd = Command::new(bin_path());
    cmd.args(args)
        .env("PROJECT_ROOT", root)
        .env("LOG_ROOT", &log_root)
        .env("STATE_ROOT", &state_root);

    if extra_env
        .iter()
        .any(|(k, _)| *k == "LLM_MONITOR_PROBE_OVERRIDE")
    {
        cmd.env("LLM_MONITOR_ENABLE_TEST_OVERRIDES", "1");
    }

    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("run llm-monitor command")
}

fn out_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn err_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn probe_override_marks_blocked_required() {
    let root = test_root();
    let out = run_cmd_with_env(
        &root,
        &["probe", "--mode", "user", "--require-metrics", "core"],
        &[(
            "LLM_MONITOR_PROBE_OVERRIDE",
            "proc_uptime:permission_denied",
        )],
    );
    assert!(out.status.success(), "probe failed: {}", err_text(&out));
    let stdout = out_text(&out);
    assert!(stdout.contains("satisfies_requirements=false"));
    assert!(stdout.contains("blocked_required=1"));
    assert!(stdout.contains("item=proc_uptime,required=true,state=permission_denied"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn probe_override_ignored_without_enable_flag() {
    let root = test_root();
    let out = Command::new(bin_path())
        .args(["probe", "--mode", "user", "--require-metrics", "core"])
        .env("PROJECT_ROOT", &root)
        .env("LOG_ROOT", root.join("logs").join("sessions"))
        .env("STATE_ROOT", root.join("state"))
        .env(
            "LLM_MONITOR_PROBE_OVERRIDE",
            "proc_uptime:permission_denied",
        )
        .output()
        .expect("run probe");
    assert!(out.status.success(), "probe failed: {}", err_text(&out));
    assert!(
        out_text(&out).contains("satisfies_requirements=true"),
        "stdout was: {}",
        out_text(&out)
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn start_user_mode_fails_when_required_metric_blocked() {
    let root = test_root();
    let out = run_cmd_with_env(
        &root,
        &[
            "start",
            "1",
            "2",
            "--mode",
            "user",
            "--require-metrics",
            "core",
            "--escalate",
            "none",
        ],
        &[(
            "LLM_MONITOR_PROBE_OVERRIDE",
            "proc_uptime:permission_denied",
        )],
    );
    assert!(!out.status.success(), "start unexpectedly succeeded");
    assert!(
        err_text(&out).contains("required metrics unavailable in user mode"),
        "stderr was: {}",
        err_text(&out)
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn start_auto_mode_requires_escalation_for_permission_blockers() {
    let root = test_root();
    let out = run_cmd_with_env(
        &root,
        &[
            "start",
            "1",
            "2",
            "--mode",
            "auto",
            "--require-metrics",
            "core",
            "--escalate",
            "none",
        ],
        &[(
            "LLM_MONITOR_PROBE_OVERRIDE",
            "proc_uptime:permission_denied",
        )],
    );
    assert!(!out.status.success(), "start unexpectedly succeeded");
    assert!(
        err_text(&out).contains("required metrics blocked; choose --escalate sudo|systemd"),
        "stderr was: {}",
        err_text(&out)
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn start_auto_mode_fails_when_not_supported_cannot_be_escalated() {
    let root = test_root();
    let out = run_cmd_with_env(
        &root,
        &[
            "start",
            "1",
            "2",
            "--mode",
            "auto",
            "--require-metrics",
            "full",
            "--escalate",
            "sudo",
        ],
        &[("LLM_MONITOR_PROBE_OVERRIDE", "gpu_card:not_supported")],
    );
    assert!(!out.status.success(), "start unexpectedly succeeded");
    assert!(
        err_text(&out).contains("cannot be fixed by escalation"),
        "stderr was: {}",
        err_text(&out)
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn start_privileged_mode_without_escalation_fails_when_not_root() {
    // Skip assertion if running as root.
    let uid_out = Command::new("id").arg("-u").output().expect("run id -u");
    let uid = String::from_utf8_lossy(&uid_out.stdout).trim().to_string();
    if uid == "0" {
        return;
    }

    let root = test_root();
    let out = run_cmd_with_env(
        &root,
        &[
            "start",
            "1",
            "2",
            "--mode",
            "privileged",
            "--require-metrics",
            "core",
            "--escalate",
            "none",
        ],
        &[],
    );
    assert!(!out.status.success(), "start unexpectedly succeeded");
    assert!(
        err_text(&out).contains("privileged mode requires --escalate sudo|systemd"),
        "stderr was: {}",
        err_text(&out)
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn status_rejects_symlink_log_root() {
    let root = test_root();
    let real_logs = root.join("real-logs");
    fs::create_dir_all(&real_logs).expect("create real logs");
    let link_logs = root.join("logs-link");
    symlink(&real_logs, &link_logs).expect("create log symlink");
    let state_root = root.join("state");
    fs::create_dir_all(&state_root).expect("create state");

    let out = Command::new(bin_path())
        .arg("status")
        .env("PROJECT_ROOT", &root)
        .env("LOG_ROOT", &link_logs)
        .env("STATE_ROOT", &state_root)
        .output()
        .expect("run status");
    assert!(!out.status.success(), "status unexpectedly succeeded");
    assert!(
        err_text(&out).contains("LOG_ROOT must not be a symlink"),
        "stderr was: {}",
        err_text(&out)
    );

    let _ = fs::remove_dir_all(root);
}
