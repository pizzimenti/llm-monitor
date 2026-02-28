use std::fs;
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
        "llm-monitor-correlate-test-{}-{}",
        std::process::id(),
        nanos
    ));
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

fn err_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn correlate_matches_lm_events_to_hw_samples() {
    let root = test_root();
    let session_dir = root.join("logs").join("sessions").join("session-a");
    fs::create_dir_all(&session_dir).expect("create session dir");

    let metrics = session_dir.join("metrics.csv");
    fs::write(
        &metrics,
        [
            "timestamp,cpu_util_pct,mem_used_mb,psi_some_avg10,gpu_busy_pct,lmstudio_rss_mb,llm_related_rss_mb",
            "2026-02-27T13:12:00+00:00,12.5,4096,0.10,7,1200,900",
            "2026-02-27T13:12:05+00:00,42.0,4500,0.50,70,1800,1400",
        ]
        .join("\n"),
    )
    .expect("write metrics");

    let lm_log = root.join("lmstudio.log");
    fs::write(
        &lm_log,
        [
            "2026-02-27T13:12:01+00:00 request started model=foo",
            "2026-02-27T13:12:06+00:00 token latency spike warning",
        ]
        .join("\n"),
    )
    .expect("write lm log");

    let out = run_cmd(
        &root,
        &[
            "correlate",
            "--session-dir",
            session_dir.to_str().expect("session dir utf8"),
            "--lm-log",
            lm_log.to_str().expect("lm log utf8"),
            "--window-sec",
            "2",
            "--limit",
            "10",
        ],
    );
    assert!(out.status.success(), "correlate failed: {}", err_text(&out));
    let stdout = out_text(&out);
    assert!(
        stdout.contains("timestamp | lmstudio | hardware"),
        "{stdout}"
    );
    assert!(stdout.contains("request started model=foo"), "{stdout}");
    assert!(stdout.contains("token latency spike warning"), "{stdout}");
    assert!(stdout.contains("cpu=12.5%"), "{stdout}");
    assert!(stdout.contains("cpu=42.0%"), "{stdout}");

    let _ = fs::remove_dir_all(root);
}
