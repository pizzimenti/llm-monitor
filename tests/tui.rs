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
        "llm-monitor-tui-test-{}-{}",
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
fn tui_once_renders_metrics_and_logs() {
    let root = test_root();
    let session_dir = root.join("logs").join("sessions").join("session-a");
    fs::create_dir_all(&session_dir).expect("create session dir");

    let metrics = session_dir.join("metrics.csv");
    fs::write(
        &metrics,
        [
            "timestamp,uptime_seconds,load1,load5,load15,cpu_util_pct,mem_total_mb,mem_available_mb,mem_used_mb,swap_total_mb,swap_free_mb,swap_used_mb,zram_size_mb,zram_used_mb,zram_orig_data_mb,zram_compr_data_mb,zram_mem_used_mb,psi_some_avg10,psi_full_avg10,pswpin,pswpout,pgscan_kswapd,pgscan_direct,pgsteal_kswapd,pgsteal_direct,allocstall_normal,allocstall_movable,oom_kill,gpu_vram_total_mb,gpu_vram_used_mb,gpu_gtt_total_mb,gpu_gtt_used_mb,gpu_busy_pct,vcn_busy_pct,chrome_rss_mb,chrome_count,lmstudio_rss_mb,lmstudio_count,llm_related_rss_mb,llm_related_count,studio_rss_mb,studio_count,emulator_rss_mb,emulator_count,gradle_rss_mb,gradle_count,java_rss_mb,java_count",
            "2026-02-27T20:00:00-07:00,123,0.11,0.22,0.33,7.0,15282.6,7000,8282.6,15282.0,9000,6282.0,15282.0,6282.0,5600,1500,1600,0.10,0.10,1,2,3,4,5,6,7,8,9,512,300,7641.3,1400,12,0,1800,40,1500,1,1200,2,0,0,0,0,0,0,0,0",
        ]
        .join("\n"),
    )
    .expect("write metrics");

    let lm_log = root.join("lmstudio.log");
    fs::write(
        &lm_log,
        [
            "2026-02-27T20:00:00-07:00 request started",
            "2026-02-27T20:00:01-07:00 token latency spike",
        ]
        .join("\n"),
    )
    .expect("write lm log");

    let out = run_cmd(
        &root,
        &[
            "tui",
            "--session-dir",
            session_dir.to_str().expect("session dir utf8"),
            "--lm-log",
            lm_log.to_str().expect("lm log utf8"),
            "--once",
            "--refresh-ms",
            "100",
            "--top-n",
            "3",
        ],
    );
    assert!(out.status.success(), "tui failed: {}", err_text(&out));
    let stdout = out_text(&out);
    assert!(stdout.contains("llm-monitor"), "{stdout}");
    assert!(stdout.contains("CPU:"), "{stdout}");
    assert!(stdout.contains("7.0%"), "{stdout}");
    assert!(stdout.contains("Swap"), "{stdout}");
    assert!(stdout.contains("6282.0"), "{stdout}");
    assert!(stdout.contains("LM Studio Logs"), "{stdout}");
    assert!(stdout.contains("token"), "{stdout}");
    assert!(stdout.contains("latency"), "{stdout}");
    assert!(stdout.contains("spike"), "{stdout}");

    let _ = fs::remove_dir_all(root);
}
