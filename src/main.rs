mod collector;
mod config;
mod correlate;
mod lifecycle;
mod modes;
mod probe;
mod server_bench;
mod tui;

use std::env;
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use collector::{CollectMetadata, run_collect_loop};
use config::AppConfig;
use correlate::{CorrelateOptions, run_correlate};
use lifecycle::{
    current_uid_gid, detach_session, is_effective_root, is_pid_running, pid_file_path,
    pid_matches_monitor_collector, read_trimmed, send_sigkill, send_sigterm, session_file_path,
    write_atomic,
};
use modes::{EscalationBackend, RequireMetrics, RunMode};
use probe::{AccessState, ProbeItem, ProbeReport, run_probe};
use server_bench::{ServerBenchOptions, run_server_bench};
use tui::{TuiOptions, run_tui};

type AppResult<T> = Result<T, Box<dyn Error>>;

const ENV_MODE: &str = "LLM_MONITOR_MODE";
const ENV_REQUIRE_METRICS: &str = "LLM_MONITOR_REQUIRE_METRICS";
const ENV_ESCALATION: &str = "LLM_MONITOR_ESCALATION";
const ENV_PROBE_SUMMARY: &str = "LLM_MONITOR_PROBE_SUMMARY";
const ENV_OWNER_UID: &str = "LLM_MONITOR_OWNER_UID";
const ENV_OWNER_GID: &str = "LLM_MONITOR_OWNER_GID";
const ENV_PID_FILE: &str = "LLM_MONITOR_PID_FILE";
const ENV_BENCHMARK_LABEL: &str = "LLM_MONITOR_BENCHMARK_LABEL";
const ENV_BENCHMARK_MODEL: &str = "LLM_MONITOR_BENCHMARK_MODEL";
const ENV_BENCHMARK_VARIANT: &str = "LLM_MONITOR_BENCHMARK_VARIANT";
const ENV_BENCHMARK_TARGET_CONTEXT: &str = "LLM_MONITOR_BENCHMARK_TARGET_CONTEXT";
const ENV_BENCHMARK_PROMPT_SET: &str = "LLM_MONITOR_BENCHMARK_PROMPT_SET";
const ENV_BENCHMARK_LM_LOG: &str = "LLM_MONITOR_BENCHMARK_LM_LOG";
const ENV_BENCHMARK_NOTES: &str = "LLM_MONITOR_BENCHMARK_NOTES";

#[derive(Clone, Debug)]
struct StartOptions {
    interval: f64,
    top_every: u64,
    mode: RunMode,
    require_metrics: RequireMetrics,
    escalation: EscalationBackend,
    benchmark_label: String,
    benchmark_model: String,
    benchmark_variant: String,
    benchmark_target_context: String,
    benchmark_prompt_set: String,
    benchmark_lm_log: String,
    benchmark_notes: String,
}

#[derive(Clone, Copy, Debug)]
struct ProbeOptions {
    mode: RunMode,
    require_metrics: RequireMetrics,
}

#[derive(Clone, Debug)]
struct CorrelateCliOptions {
    session_dir: PathBuf,
    lm_log: PathBuf,
    window_sec: i64,
    limit: usize,
}

#[derive(Clone, Debug)]
struct TuiCliOptions {
    session_dir: Option<PathBuf>,
    lm_log: Option<PathBuf>,
    refresh_ms: u64,
    top_n: usize,
    once: bool,
}

#[derive(Clone, Debug)]
struct NoteCliOptions {
    session_dir: Option<PathBuf>,
    current: bool,
    kind: String,
    message: String,
}

#[derive(Clone, Debug)]
struct BenchServerCliOptions {
    session_dir: Option<PathBuf>,
    current: bool,
    base_url: String,
    endpoint: String,
    model: String,
    prompt: String,
    prompt_file: Option<PathBuf>,
    system_prompt: String,
    system_prompt_file: Option<PathBuf>,
    label: String,
    temperature: f64,
    max_tokens: Option<u64>,
    timeout_sec: u64,
}

fn usage() {
    eprintln!(
        "Usage:
  llm-monitor start [interval_seconds] [top_every_samples]
                    [--mode user|auto|privileged]
                    [--require-metrics core|gpu|full]
                    [--escalate none|sudo|systemd]
  llm-monitor stop
  llm-monitor status
  llm-monitor probe [--mode user|auto|privileged]
                    [--require-metrics core|gpu|full]
  llm-monitor correlate --session-dir <path> --lm-log <path>
                        [--window-sec <seconds>] [--limit <rows>]
  llm-monitor note (--session-dir <path> | --current)
                   --kind <quality|bug|latency|memory|other>
                   --message <text>
  llm-monitor bench-server [--session-dir <path> | --current]
                           [--base-url <url>] [--endpoint <path>]
                           [--model <name>]
                           (--prompt <text> | --prompt-file <path>)
                           [--system-prompt <text> | --system-prompt-file <path>]
                           [--label <name>]
                           [--temperature <value>] [--max-tokens <count>]
                           [--timeout-sec <seconds>]
  llm-monitor tui [--session-dir <path>] [--lm-log <path>]
                  [--refresh-ms <ms>] [--top-n <rows>] [--once]

Defaults:
  start mode=auto require_metrics=full escalate=sudo (unless running as root)
  probe mode=auto require_metrics=full
  bench-server base_url=http://127.0.0.1:1234/v1 endpoint=/chat/completions temperature=0 timeout_sec=60

Environment:
  PROJECT_ROOT        Project base directory (default: current dir or parent of bin dir)
  LOG_ROOT            Directory for monitor sessions (default: <project>/logs/sessions)
  STATE_ROOT          Directory for pid/session pointers (default: <project>/state)
  INTERVAL_DEFAULT    Default sampling interval seconds (default: 1)
  TOP_EVERY_DEFAULT   Write top-process snapshot every N samples (default: 5)"
    );
}

fn parse_u64(name: &str, value: &str) -> AppResult<u64> {
    value
        .parse::<u64>()
        .map_err(|e| format!("invalid {} '{}': {}", name, value, e).into())
}

fn parse_f64(name: &str, value: &str) -> AppResult<f64> {
    let parsed = value
        .parse::<f64>()
        .map_err(|e| format!("invalid {} '{}': {}", name, value, e))?;
    if parsed <= 0.0 {
        return Err(format!("{} must be > 0, got {}", name, value).into());
    }
    Ok(parsed)
}

fn parse_nonnegative_f64(name: &str, value: &str) -> AppResult<f64> {
    let parsed = value
        .parse::<f64>()
        .map_err(|e| format!("invalid {} '{}': {}", name, value, e))?;
    if parsed < 0.0 {
        return Err(format!("{} must be >= 0, got {}", name, value).into());
    }
    Ok(parsed)
}

fn parse_i64(name: &str, value: &str) -> AppResult<i64> {
    value
        .parse::<i64>()
        .map_err(|e| format!("invalid {} '{}': {}", name, value, e).into())
}

fn parse_usize(name: &str, value: &str) -> AppResult<usize> {
    value
        .parse::<usize>()
        .map_err(|e| format!("invalid {} '{}': {}", name, value, e).into())
}

fn parse_start_options(args: &[String], cfg: &AppConfig) -> AppResult<StartOptions> {
    let mut interval: Option<f64> = None;
    let mut top_every: Option<u64> = None;
    let mut mode = RunMode::Auto;
    let mut require_metrics = RequireMetrics::Full;
    let mut escalation = if is_effective_root() {
        EscalationBackend::None
    } else {
        EscalationBackend::Sudo
    };
    let mut benchmark_label = String::new();
    let mut benchmark_model = String::new();
    let mut benchmark_variant = String::new();
    let mut benchmark_target_context = String::new();
    let mut benchmark_prompt_set = String::new();
    let mut benchmark_lm_log = String::new();
    let mut benchmark_notes = String::new();

    let mut idx = 2;
    while idx < args.len() {
        let token = &args[idx];
        match token.as_str() {
            "--mode" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --mode".into());
                };
                mode =
                    RunMode::parse(v).ok_or_else(|| format!("invalid --mode '{}'", v.as_str()))?;
            }
            "--require-metrics" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --require-metrics".into());
                };
                require_metrics = RequireMetrics::parse(v)
                    .ok_or_else(|| format!("invalid --require-metrics '{}'", v.as_str()))?;
            }
            "--escalate" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --escalate".into());
                };
                escalation = EscalationBackend::parse(v)
                    .ok_or_else(|| format!("invalid --escalate '{}'", v.as_str()))?;
            }
            "--label" => {
                idx += 1;
                benchmark_label = args
                    .get(idx)
                    .ok_or("missing value for --label")?
                    .to_string();
            }
            "--model" => {
                idx += 1;
                benchmark_model = args
                    .get(idx)
                    .ok_or("missing value for --model")?
                    .to_string();
            }
            "--variant" => {
                idx += 1;
                benchmark_variant = args
                    .get(idx)
                    .ok_or("missing value for --variant")?
                    .to_string();
            }
            "--target-context" => {
                idx += 1;
                benchmark_target_context = args
                    .get(idx)
                    .ok_or("missing value for --target-context")?
                    .to_string();
            }
            "--prompt-set" => {
                idx += 1;
                benchmark_prompt_set = args
                    .get(idx)
                    .ok_or("missing value for --prompt-set")?
                    .to_string();
            }
            "--lm-log" => {
                idx += 1;
                benchmark_lm_log = args
                    .get(idx)
                    .ok_or("missing value for --lm-log")?
                    .to_string();
            }
            "--notes" => {
                idx += 1;
                benchmark_notes = args
                    .get(idx)
                    .ok_or("missing value for --notes")?
                    .to_string();
            }
            _ if token.starts_with("--") => {
                return Err(format!("unknown option '{}'", token).into());
            }
            _ => {
                if interval.is_none() {
                    interval = Some(parse_f64("interval_seconds", token)?);
                } else if top_every.is_none() {
                    top_every = Some(parse_u64("top_every_samples", token)?);
                } else {
                    return Err(format!("unexpected positional argument '{}'", token).into());
                }
            }
        }
        idx += 1;
    }

    let interval = interval.unwrap_or(cfg.interval_default as f64);
    let top_every = top_every.unwrap_or(cfg.top_every_default);
    if top_every == 0 {
        return Err("top_every_samples must be > 0".into());
    }

    Ok(StartOptions {
        interval,
        top_every,
        mode,
        require_metrics,
        escalation,
        benchmark_label,
        benchmark_model,
        benchmark_variant,
        benchmark_target_context,
        benchmark_prompt_set,
        benchmark_lm_log,
        benchmark_notes,
    })
}

fn parse_probe_options(args: &[String]) -> AppResult<ProbeOptions> {
    let mut mode = RunMode::Auto;
    let mut require_metrics = RequireMetrics::Full;

    let mut idx = 2;
    while idx < args.len() {
        let token = &args[idx];
        match token.as_str() {
            "--mode" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --mode".into());
                };
                mode =
                    RunMode::parse(v).ok_or_else(|| format!("invalid --mode '{}'", v.as_str()))?;
            }
            "--require-metrics" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --require-metrics".into());
                };
                require_metrics = RequireMetrics::parse(v)
                    .ok_or_else(|| format!("invalid --require-metrics '{}'", v.as_str()))?;
            }
            _ if token.starts_with("--") => {
                return Err(format!("unknown option '{}'", token).into());
            }
            _ => {
                return Err(format!("unexpected argument '{}'", token).into());
            }
        }
        idx += 1;
    }

    Ok(ProbeOptions {
        mode,
        require_metrics,
    })
}

fn parse_correlate_options(args: &[String]) -> AppResult<CorrelateCliOptions> {
    let mut session_dir: Option<PathBuf> = None;
    let mut lm_log: Option<PathBuf> = None;
    let mut window_sec: i64 = 3;
    let mut limit: usize = 200;

    let mut idx = 2;
    while idx < args.len() {
        let token = &args[idx];
        match token.as_str() {
            "--session-dir" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --session-dir".into());
                };
                session_dir = Some(PathBuf::from(v));
            }
            "--lm-log" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --lm-log".into());
                };
                lm_log = Some(PathBuf::from(v));
            }
            "--window-sec" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --window-sec".into());
                };
                window_sec = parse_i64("window-sec", v)?;
                if window_sec < 0 {
                    return Err("--window-sec must be >= 0".into());
                }
            }
            "--limit" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --limit".into());
                };
                limit = parse_usize("limit", v)?;
                if limit == 0 {
                    return Err("--limit must be > 0".into());
                }
            }
            _ if token.starts_with("--") => {
                return Err(format!("unknown option '{}'", token).into());
            }
            _ => {
                return Err(format!("unexpected argument '{}'", token).into());
            }
        }
        idx += 1;
    }

    let Some(session_dir) = session_dir else {
        return Err("missing required option --session-dir".into());
    };
    let Some(lm_log) = lm_log else {
        return Err("missing required option --lm-log".into());
    };

    Ok(CorrelateCliOptions {
        session_dir,
        lm_log,
        window_sec,
        limit,
    })
}

fn parse_tui_options(args: &[String]) -> AppResult<TuiCliOptions> {
    let mut session_dir: Option<PathBuf> = None;
    let mut lm_log: Option<PathBuf> = None;
    let mut refresh_ms: u64 = 1000;
    let mut top_n: usize = 10;
    let mut once = false;

    let mut idx = 2;
    while idx < args.len() {
        let token = &args[idx];
        match token.as_str() {
            "--session-dir" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --session-dir".into());
                };
                session_dir = Some(PathBuf::from(v));
            }
            "--lm-log" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --lm-log".into());
                };
                lm_log = Some(PathBuf::from(v));
            }
            "--refresh-ms" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --refresh-ms".into());
                };
                refresh_ms = parse_u64("refresh-ms", v)?;
                if refresh_ms == 0 {
                    return Err("--refresh-ms must be > 0".into());
                }
            }
            "--top-n" => {
                idx += 1;
                let Some(v) = args.get(idx) else {
                    return Err("missing value for --top-n".into());
                };
                top_n = parse_usize("top-n", v)?;
                if top_n == 0 {
                    return Err("--top-n must be > 0".into());
                }
            }
            "--once" => {
                once = true;
            }
            _ if token.starts_with("--") => {
                return Err(format!("unknown option '{}'", token).into());
            }
            _ => {
                return Err(format!("unexpected argument '{}'", token).into());
            }
        }
        idx += 1;
    }

    Ok(TuiCliOptions {
        session_dir,
        lm_log,
        refresh_ms,
        top_n,
        once,
    })
}

fn parse_note_options(args: &[String]) -> AppResult<NoteCliOptions> {
    let mut session_dir = None;
    let mut current = false;
    let mut kind = String::new();
    let mut message = String::new();

    let mut idx = 2;
    while idx < args.len() {
        let token = &args[idx];
        match token.as_str() {
            "--session-dir" => {
                idx += 1;
                session_dir = Some(PathBuf::from(
                    args.get(idx).ok_or("missing value for --session-dir")?,
                ));
            }
            "--current" => current = true,
            "--kind" => {
                idx += 1;
                kind = args.get(idx).ok_or("missing value for --kind")?.to_string();
            }
            "--message" => {
                idx += 1;
                message = args
                    .get(idx)
                    .ok_or("missing value for --message")?
                    .to_string();
            }
            _ if token.starts_with("--") => {
                return Err(format!("unknown option '{}'", token).into());
            }
            _ => return Err(format!("unexpected argument '{}'", token).into()),
        }
        idx += 1;
    }

    Ok(NoteCliOptions {
        session_dir,
        current,
        kind,
        message,
    })
}

fn parse_bench_server_options(args: &[String]) -> AppResult<BenchServerCliOptions> {
    let mut session_dir = None;
    let mut current = false;
    let mut base_url = "http://127.0.0.1:1234/v1".to_string();
    let mut endpoint = "/chat/completions".to_string();
    let mut model = String::new();
    let mut prompt = String::new();
    let mut prompt_file = None;
    let mut system_prompt = String::new();
    let mut system_prompt_file = None;
    let mut label = String::new();
    let mut temperature = 0.0;
    let mut max_tokens = None;
    let mut timeout_sec = 60;

    let mut idx = 2;
    while idx < args.len() {
        let token = &args[idx];
        match token.as_str() {
            "--session-dir" => {
                idx += 1;
                session_dir = Some(PathBuf::from(
                    args.get(idx).ok_or("missing value for --session-dir")?,
                ));
            }
            "--current" => current = true,
            "--base-url" => {
                idx += 1;
                base_url = args
                    .get(idx)
                    .ok_or("missing value for --base-url")?
                    .to_string();
            }
            "--endpoint" => {
                idx += 1;
                endpoint = args
                    .get(idx)
                    .ok_or("missing value for --endpoint")?
                    .to_string();
            }
            "--model" => {
                idx += 1;
                model = args
                    .get(idx)
                    .ok_or("missing value for --model")?
                    .to_string();
            }
            "--prompt" => {
                idx += 1;
                prompt = args
                    .get(idx)
                    .ok_or("missing value for --prompt")?
                    .to_string();
            }
            "--prompt-file" => {
                idx += 1;
                prompt_file = Some(PathBuf::from(
                    args.get(idx).ok_or("missing value for --prompt-file")?,
                ));
            }
            "--system-prompt" => {
                idx += 1;
                system_prompt = args
                    .get(idx)
                    .ok_or("missing value for --system-prompt")?
                    .to_string();
            }
            "--system-prompt-file" => {
                idx += 1;
                system_prompt_file = Some(PathBuf::from(
                    args.get(idx)
                        .ok_or("missing value for --system-prompt-file")?,
                ));
            }
            "--label" => {
                idx += 1;
                label = args
                    .get(idx)
                    .ok_or("missing value for --label")?
                    .to_string();
            }
            "--temperature" => {
                idx += 1;
                temperature = parse_nonnegative_f64(
                    "temperature",
                    args.get(idx).ok_or("missing value for --temperature")?,
                )?;
            }
            "--max-tokens" => {
                idx += 1;
                max_tokens = Some(parse_u64(
                    "max-tokens",
                    args.get(idx).ok_or("missing value for --max-tokens")?,
                )?);
            }
            "--timeout-sec" => {
                idx += 1;
                timeout_sec = parse_u64(
                    "timeout-sec",
                    args.get(idx).ok_or("missing value for --timeout-sec")?,
                )?;
                if timeout_sec == 0 {
                    return Err("--timeout-sec must be > 0".into());
                }
            }
            _ if token.starts_with("--") => {
                return Err(format!("unknown option '{}'", token).into());
            }
            _ => return Err(format!("unexpected argument '{}'", token).into()),
        }
        idx += 1;
    }

    Ok(BenchServerCliOptions {
        session_dir,
        current,
        base_url,
        endpoint,
        model,
        prompt,
        prompt_file,
        system_prompt,
        system_prompt_file,
        label,
        temperature,
        max_tokens,
        timeout_sec,
    })
}

fn required_blocked_items(report: &ProbeReport) -> Vec<&ProbeItem> {
    report
        .items
        .iter()
        .filter(|item| item.required && item.state != AccessState::Available)
        .collect()
}

fn required_has_error_state(report: &ProbeReport) -> bool {
    required_blocked_items(report)
        .iter()
        .any(|item| item.state == AccessState::Error)
}

fn format_probe_blockers(report: &ProbeReport) -> String {
    let parts: Vec<String> = required_blocked_items(report)
        .iter()
        .map(|item| {
            if let Some(details) = &item.details {
                format!(
                    "{}:{}:{}:{}",
                    item.metric,
                    item.state.as_str(),
                    item.source,
                    details
                )
            } else {
                format!("{}:{}:{}", item.metric, item.state.as_str(), item.source)
            }
        })
        .collect();
    parts.join(" | ")
}

fn start_monitor(cfg: &AppConfig, opts: StartOptions) -> AppResult<()> {
    cfg.ensure_dirs()?;

    let pidf = pid_file_path(cfg);
    let sessf = session_file_path(cfg);

    if pidf.exists() {
        if let Some(existing) = read_trimmed(&pidf)? {
            if let Ok(pid) = existing.parse::<i32>() {
                if is_pid_running(pid) {
                    println!("monitor already running (pid={})", pid);
                    if let Some(session) = read_trimmed(&sessf)? {
                        println!("session={}", session);
                    }
                    return Ok(());
                }
            }
        }
    }

    let report = run_probe(opts.require_metrics);
    let mut effective_escalation = EscalationBackend::None;
    match opts.mode {
        RunMode::User => {
            if !report.satisfies_requirements {
                return Err(format!(
                    "required metrics unavailable in user mode: {}",
                    format_probe_blockers(&report)
                )
                .into());
            }
        }
        RunMode::Auto => {
            if !report.satisfies_requirements {
                if report.has_required_not_supported() || required_has_error_state(&report) {
                    return Err(format!(
                        "required metrics unavailable and cannot be fixed by escalation: {}",
                        format_probe_blockers(&report)
                    )
                    .into());
                }
                if opts.escalation == EscalationBackend::None {
                    return Err(format!(
                        "required metrics blocked; choose --escalate sudo|systemd or relax --require-metrics: {}",
                        format_probe_blockers(&report)
                    )
                    .into());
                }
                effective_escalation = opts.escalation;
            }
        }
        RunMode::Privileged => {
            if report.has_required_not_supported() || required_has_error_state(&report) {
                return Err(format!(
                    "required metrics unavailable on this system: {}",
                    format_probe_blockers(&report)
                )
                .into());
            }

            if is_effective_root() {
                if !report.satisfies_requirements {
                    return Err(format!(
                        "required metrics still blocked while already root: {}",
                        format_probe_blockers(&report)
                    )
                    .into());
                }
            } else {
                if opts.escalation == EscalationBackend::None {
                    return Err(
                        "privileged mode requires --escalate sudo|systemd when not running as root"
                            .into(),
                    );
                }
                effective_escalation = opts.escalation;
            }
        }
    }

    let session = lifecycle::session_id_now();
    let session_dir = cfg.log_root.join(&session);
    fs::create_dir_all(&session_dir)?;

    let collector_out = session_dir.join("collector.out");
    let collector_log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&collector_out)?;
    let collector_log_err = collector_log.try_clone()?;

    let owner = if effective_escalation == EscalationBackend::None {
        None
    } else {
        Some(current_uid_gid())
    };
    let probe_summary = report.summary();
    let pid = spawn_collector(
        cfg,
        &session_dir,
        opts,
        effective_escalation,
        &probe_summary,
        owner,
        &collector_log,
        &collector_log_err,
        &session,
        &pidf,
    )?;
    if !wait_for_path_exists(&session_dir.join("session_info.txt"), 2_000) {
        return Err(format!(
            "collector failed to initialize session files; see {}",
            collector_out.display()
        )
        .into());
    }

    let mut final_pid = pid;
    if let Some(existing) = read_trimmed(&pidf)? {
        if let Ok(parsed) = existing.parse::<u32>() {
            if is_pid_running(parsed as i32) {
                final_pid = parsed;
            }
        }
    }

    write_atomic(&pidf, &format!("{}\n", final_pid))?;
    write_atomic(&sessf, &format!("{}\n", session_dir.display()))?;

    println!("started pid={}", final_pid);
    println!("session_dir={}", session_dir.display());
    println!("metrics_csv={}", session_dir.join("metrics.csv").display());
    println!("top_log={}", session_dir.join("top.log").display());

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn spawn_collector(
    cfg: &AppConfig,
    session_dir: &Path,
    opts: StartOptions,
    effective_escalation: EscalationBackend,
    probe_summary: &str,
    owner: Option<(u32, u32)>,
    collector_log: &std::fs::File,
    collector_log_err: &std::fs::File,
    session_id: &str,
    pidf: &Path,
) -> AppResult<u32> {
    let exe = env::current_exe()?;
    let collect_args = [
        "collect".to_string(),
        session_dir.display().to_string(),
        opts.interval.to_string(),
        opts.top_every.to_string(),
    ];

    match effective_escalation {
        EscalationBackend::None => {
            let mut cmd = Command::new(&exe);
            cmd.args(&collect_args);
            apply_collect_env(
                &mut cmd,
                cfg,
                opts.mode,
                opts.require_metrics,
                EscalationBackend::None,
                probe_summary,
                &opts.benchmark_label,
                &opts.benchmark_model,
                &opts.benchmark_variant,
                &opts.benchmark_target_context,
                &opts.benchmark_prompt_set,
                &opts.benchmark_lm_log,
                &opts.benchmark_notes,
                owner,
                pidf,
            );
            cmd.stdin(Stdio::null())
                .stdout(Stdio::from(collector_log.try_clone()?))
                .stderr(Stdio::from(collector_log_err.try_clone()?));
            // SAFETY: pre_exec runs in child process before exec.
            unsafe {
                cmd.pre_exec(detach_session);
            }
            let child = cmd.spawn()?;
            let pid = child.id();
            if !wait_for_pid_running(pid, 300) {
                return Err("collector process exited immediately".into());
            }
            Ok(pid)
        }
        EscalationBackend::Sudo => {
            let preserve = format!(
                "--preserve-env=PROJECT_ROOT,LOG_ROOT,STATE_ROOT,{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                ENV_MODE,
                ENV_REQUIRE_METRICS,
                ENV_ESCALATION,
                ENV_PROBE_SUMMARY,
                ENV_OWNER_UID,
                ENV_OWNER_GID,
                ENV_PID_FILE,
                ENV_BENCHMARK_LABEL,
                ENV_BENCHMARK_MODEL,
                ENV_BENCHMARK_VARIANT,
                ENV_BENCHMARK_TARGET_CONTEXT,
                ENV_BENCHMARK_PROMPT_SET,
                ENV_BENCHMARK_LM_LOG,
                ENV_BENCHMARK_NOTES
            );

            let mut cmd = Command::new("sudo");
            cmd.arg("-n")
                .arg(preserve)
                .arg("--")
                .arg(exe)
                .args(&collect_args);
            apply_collect_env(
                &mut cmd,
                cfg,
                opts.mode,
                opts.require_metrics,
                EscalationBackend::Sudo,
                probe_summary,
                &opts.benchmark_label,
                &opts.benchmark_model,
                &opts.benchmark_variant,
                &opts.benchmark_target_context,
                &opts.benchmark_prompt_set,
                &opts.benchmark_lm_log,
                &opts.benchmark_notes,
                owner,
                pidf,
            );
            cmd.stdin(Stdio::null())
                .stdout(Stdio::from(collector_log.try_clone()?))
                .stderr(Stdio::from(collector_log_err.try_clone()?));
            // SAFETY: pre_exec runs in child process before exec.
            unsafe {
                cmd.pre_exec(detach_session);
            }
            let child = cmd.spawn()?;
            let pid = child.id();
            if !wait_for_pid_running(pid, 400) {
                return Err(
                    "sudo escalation failed to keep collector running; run `sudo -v` and retry"
                        .into(),
                );
            }
            Ok(pid)
        }
        EscalationBackend::Systemd => {
            let unit = format!("llm-monitor-{}", session_id);
            let mut systemd_args = vec![
                "--quiet".to_string(),
                "--unit".to_string(),
                unit.clone(),
                "--same-dir".to_string(),
                "--collect".to_string(),
                "--setenv".to_string(),
                format!("PROJECT_ROOT={}", cfg.project_root.display()),
                "--setenv".to_string(),
                format!("LOG_ROOT={}", cfg.log_root.display()),
                "--setenv".to_string(),
                format!("STATE_ROOT={}", cfg.state_root.display()),
                "--setenv".to_string(),
                format!("{}={}", ENV_MODE, opts.mode.as_str()),
                "--setenv".to_string(),
                format!("{}={}", ENV_REQUIRE_METRICS, opts.require_metrics.as_str()),
                "--setenv".to_string(),
                format!("{}={}", ENV_ESCALATION, EscalationBackend::Systemd.as_str()),
                "--setenv".to_string(),
                format!("{}={}", ENV_PROBE_SUMMARY, probe_summary),
                "--setenv".to_string(),
                format!("{}={}", ENV_PID_FILE, pidf.display()),
                "--setenv".to_string(),
                format!("{}={}", ENV_BENCHMARK_LABEL, opts.benchmark_label),
                "--setenv".to_string(),
                format!("{}={}", ENV_BENCHMARK_MODEL, opts.benchmark_model),
                "--setenv".to_string(),
                format!("{}={}", ENV_BENCHMARK_VARIANT, opts.benchmark_variant),
                "--setenv".to_string(),
                format!(
                    "{}={}",
                    ENV_BENCHMARK_TARGET_CONTEXT, opts.benchmark_target_context
                ),
                "--setenv".to_string(),
                format!("{}={}", ENV_BENCHMARK_PROMPT_SET, opts.benchmark_prompt_set),
                "--setenv".to_string(),
                format!("{}={}", ENV_BENCHMARK_LM_LOG, opts.benchmark_lm_log),
                "--setenv".to_string(),
                format!("{}={}", ENV_BENCHMARK_NOTES, opts.benchmark_notes),
            ];
            if let Some((uid, gid)) = owner {
                systemd_args.extend_from_slice(&[
                    "--setenv".to_string(),
                    format!("{}={}", ENV_OWNER_UID, uid),
                    "--setenv".to_string(),
                    format!("{}={}", ENV_OWNER_GID, gid),
                ]);
            }
            systemd_args.push(exe.display().to_string());
            systemd_args.extend_from_slice(&collect_args);

            let use_sudo = !is_effective_root();
            let mut cmd = if use_sudo {
                let mut c = Command::new("sudo");
                c.arg("-n").arg("systemd-run");
                c
            } else {
                Command::new("systemd-run")
            };
            cmd.args(&systemd_args)
                .stdin(Stdio::null())
                .stdout(Stdio::from(collector_log.try_clone()?))
                .stderr(Stdio::from(collector_log_err.try_clone()?));
            let status = cmd.status()?;
            if !status.success() {
                return Err(format!("failed to start systemd service (status {})", status).into());
            }

            let pid = query_systemd_main_pid(&unit, use_sudo)?
                .ok_or_else(|| format!("systemd unit '{}' started but MainPID not found", unit))?;
            Ok(pid)
        }
    }
}

fn wait_for_pid_running(pid: u32, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if is_pid_running(pid as i32) {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    false
}

fn wait_for_path_exists(path: &Path, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    false
}

fn query_systemd_main_pid(unit: &str, use_sudo: bool) -> AppResult<Option<u32>> {
    for _ in 0..20 {
        let mut cmd = if use_sudo {
            let mut c = Command::new("sudo");
            c.arg("-n")
                .arg("systemctl")
                .arg("show")
                .arg("--property")
                .arg("MainPID")
                .arg("--value")
                .arg(unit);
            c
        } else {
            let mut c = Command::new("systemctl");
            c.arg("show")
                .arg("--property")
                .arg("MainPID")
                .arg("--value")
                .arg(unit);
            c
        };
        let out = cmd.output()?;
        if out.status.success() {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if let Ok(pid) = raw.parse::<u32>() {
                if pid > 0 {
                    return Ok(Some(pid));
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(None)
}

fn apply_collect_env(
    cmd: &mut Command,
    cfg: &AppConfig,
    mode: RunMode,
    require_metrics: RequireMetrics,
    escalation: EscalationBackend,
    probe_summary: &str,
    benchmark_label: &str,
    benchmark_model: &str,
    benchmark_variant: &str,
    benchmark_target_context: &str,
    benchmark_prompt_set: &str,
    benchmark_lm_log: &str,
    benchmark_notes: &str,
    owner: Option<(u32, u32)>,
    pidf: &Path,
) {
    cmd.env("PROJECT_ROOT", &cfg.project_root)
        .env("LOG_ROOT", &cfg.log_root)
        .env("STATE_ROOT", &cfg.state_root)
        .env(ENV_MODE, mode.as_str())
        .env(ENV_REQUIRE_METRICS, require_metrics.as_str())
        .env(ENV_ESCALATION, escalation.as_str())
        .env(ENV_PROBE_SUMMARY, probe_summary)
        .env(ENV_BENCHMARK_LABEL, benchmark_label)
        .env(ENV_BENCHMARK_MODEL, benchmark_model)
        .env(ENV_BENCHMARK_VARIANT, benchmark_variant)
        .env(ENV_BENCHMARK_TARGET_CONTEXT, benchmark_target_context)
        .env(ENV_BENCHMARK_PROMPT_SET, benchmark_prompt_set)
        .env(ENV_BENCHMARK_LM_LOG, benchmark_lm_log)
        .env(ENV_BENCHMARK_NOTES, benchmark_notes)
        .env(ENV_PID_FILE, pidf);
    if let Some((uid, gid)) = owner {
        cmd.env(ENV_OWNER_UID, uid.to_string())
            .env(ENV_OWNER_GID, gid.to_string());
    }
}

fn stop_monitor(cfg: &AppConfig) -> AppResult<()> {
    cfg.ensure_dirs()?;
    let pidf = pid_file_path(cfg);
    let sessf = session_file_path(cfg);
    if !pidf.exists() {
        println!("monitor is not running");
        return Ok(());
    }

    let pid_str = read_trimmed(&pidf)?;
    let Some(pid_str) = pid_str else {
        fs::remove_file(&pidf)?;
        println!("monitor pid file was empty; cleaned up");
        return Ok(());
    };

    let pid = match pid_str.parse::<i32>() {
        Ok(v) => v,
        Err(_) => {
            fs::remove_file(&pidf)?;
            println!("monitor pid file was empty; cleaned up");
            return Ok(());
        }
    };

    if is_pid_running(pid) {
        let expected_session = read_trimmed(&sessf)?;
        match pid_matches_monitor_collector(pid, expected_session.as_deref()) {
            Ok(true) => {}
            Ok(false) => {
                return Err(format!(
                    "refusing to stop pid={} because identity check failed (not llm-monitor collect)",
                    pid
                )
                .into());
            }
            Err(e) => {
                return Err(format!(
                    "refusing to stop pid={} because identity check failed: {}",
                    pid, e
                )
                .into());
            }
        }

        let _ = send_sigterm(pid);
        thread::sleep(Duration::from_millis(200));
        if is_pid_running(pid) {
            let _ = send_sigkill(pid);
        }
        println!("stopped pid={}", pid);
    } else {
        println!("monitor was not running (stale pid={})", pid);
    }
    fs::remove_file(&pidf)?;
    Ok(())
}

fn status_monitor(cfg: &AppConfig) -> AppResult<()> {
    cfg.ensure_dirs()?;
    let pidf = pid_file_path(cfg);
    let sessf = session_file_path(cfg);

    if !pidf.exists() {
        println!("status=stopped");
        if let Some(session) = read_trimmed(&sessf)? {
            println!("last_session={}", session);
        }
        return Ok(());
    }

    let pid_str = read_trimmed(&pidf)?.unwrap_or_default();
    if let Ok(pid) = pid_str.parse::<i32>() {
        if is_pid_running(pid) {
            println!("status=running");
            println!("pid={}", pid);
            if let Some(session) = read_trimmed(&sessf)? {
                println!("session_dir={}", session);
            }
            return Ok(());
        }
        println!("status=stopped");
        println!("stale_pid={}", pid);
        if let Some(session) = read_trimmed(&sessf)? {
            println!("last_session={}", session);
        }
        return Ok(());
    }

    println!("status=stopped");
    if let Some(session) = read_trimmed(&sessf)? {
        println!("last_session={}", session);
    }
    Ok(())
}

fn probe_command(opts: ProbeOptions) {
    let report = run_probe(opts.require_metrics);
    println!("mode={}", opts.mode);
    println!("require_metrics={}", opts.require_metrics);
    println!("satisfies_requirements={}", report.satisfies_requirements);
    println!("blocked_required={}", report.blocked_required_count);
    println!("probe_summary={}", report.summary());
    for item in report.items {
        let details = item.details.unwrap_or_default();
        println!(
            "item={},required={},state={},source={},details={}",
            item.metric,
            item.required,
            item.state.as_str(),
            item.source,
            details
        );
    }
}

fn collect_command(args: &[String]) -> AppResult<()> {
    if args.len() < 5 {
        return Err("collect requires <session_dir> <interval_seconds> <top_every_samples>".into());
    }
    let session_dir = PathBuf::from(&args[2]);
    let interval = parse_f64("interval_seconds", &args[3])?;
    let top_every = parse_u64("top_every_samples", &args[4])?;
    if top_every == 0 {
        return Err("top_every_samples must be > 0".into());
    }

    if let Ok(pidf) = env::var(ENV_PID_FILE) {
        let _ = write_atomic(Path::new(&pidf), &format!("{}\n", std::process::id()));
    }

    let owner_uid = env::var(ENV_OWNER_UID)
        .ok()
        .and_then(|v| v.parse::<u32>().ok());
    let owner_gid = env::var(ENV_OWNER_GID)
        .ok()
        .and_then(|v| v.parse::<u32>().ok());
    let meta = CollectMetadata {
        mode: env::var(ENV_MODE).unwrap_or_default(),
        require_metrics: env::var(ENV_REQUIRE_METRICS).unwrap_or_default(),
        escalation: env::var(ENV_ESCALATION).unwrap_or_default(),
        probe_summary: env::var(ENV_PROBE_SUMMARY).unwrap_or_default(),
        benchmark_label: env::var(ENV_BENCHMARK_LABEL).unwrap_or_default(),
        benchmark_model: env::var(ENV_BENCHMARK_MODEL).unwrap_or_default(),
        benchmark_variant: env::var(ENV_BENCHMARK_VARIANT).unwrap_or_default(),
        benchmark_target_context: env::var(ENV_BENCHMARK_TARGET_CONTEXT).unwrap_or_default(),
        benchmark_prompt_set: env::var(ENV_BENCHMARK_PROMPT_SET).unwrap_or_default(),
        benchmark_lm_log: env::var(ENV_BENCHMARK_LM_LOG).unwrap_or_default(),
        benchmark_notes: env::var(ENV_BENCHMARK_NOTES).unwrap_or_default(),
        owner_uid,
        owner_gid,
    };

    run_collect_loop(&session_dir, interval, top_every, &meta)
}

fn correlate_command(opts: CorrelateCliOptions) -> AppResult<()> {
    run_correlate(&CorrelateOptions {
        session_dir: opts.session_dir,
        lm_log: opts.lm_log,
        window_sec: opts.window_sec,
        limit: opts.limit,
    })?;
    Ok(())
}

fn tui_command(cfg: &AppConfig, opts: TuiCliOptions) -> AppResult<()> {
    cfg.ensure_dirs()?;
    run_tui(&TuiOptions {
        project_root: cfg.project_root.clone(),
        log_root: cfg.log_root.clone(),
        state_root: cfg.state_root.clone(),
        initial_session_dir: opts.session_dir,
        lm_log: opts.lm_log,
        refresh_ms: opts.refresh_ms,
        top_n: opts.top_n,
        once: opts.once,
    })?;
    Ok(())
}

fn note_command(cfg: &AppConfig, opts: NoteCliOptions) -> AppResult<()> {
    cfg.ensure_dirs()?;
    let session_dir = match (opts.session_dir, opts.current) {
        (Some(path), false) => path,
        (None, true) => {
            let Some(raw) = read_trimmed(&session_file_path(cfg))? else {
                return Err("no current session is recorded".into());
            };
            PathBuf::from(raw)
        }
        (Some(_), true) => return Err("choose either --session-dir or --current, not both".into()),
        (None, false) => return Err("missing required option --session-dir or --current".into()),
    };

    if opts.kind.trim().is_empty() {
        return Err("--kind must not be empty".into());
    }
    if opts.message.trim().is_empty() {
        return Err("--message must not be empty".into());
    }

    let note_path = session_dir.join("notes.log");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&note_path)?;
    use std::io::Write;
    writeln!(
        file,
        "[{}] {} {}",
        lifecycle::iso8601_now(),
        opts.kind.trim(),
        opts.message.trim()
    )?;
    println!("note_path={}", note_path.display());
    println!("session_dir={}", session_dir.display());
    Ok(())
}

fn bench_server_command(cfg: &AppConfig, opts: BenchServerCliOptions) -> AppResult<()> {
    run_server_bench(
        cfg,
        ServerBenchOptions {
            session_dir: opts.session_dir,
            current: opts.current,
            base_url: opts.base_url,
            endpoint: opts.endpoint,
            model: opts.model,
            prompt: opts.prompt,
            prompt_file: opts.prompt_file,
            system_prompt: opts.system_prompt,
            system_prompt_file: opts.system_prompt_file,
            label: opts.label,
            temperature: opts.temperature,
            max_tokens: opts.max_tokens,
            timeout_sec: opts.timeout_sec,
        },
    )
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");

    let result = match cmd {
        "start" => {
            let cfg = match AppConfig::load() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            let opts = match parse_start_options(&args, &cfg) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            start_monitor(&cfg, opts)
        }
        "stop" => {
            let cfg = match AppConfig::load() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            stop_monitor(&cfg)
        }
        "status" => {
            let cfg = match AppConfig::load() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            status_monitor(&cfg)
        }
        "probe" => {
            let opts = match parse_probe_options(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            probe_command(opts);
            Ok(())
        }
        "collect" => collect_command(&args),
        "correlate" => {
            let opts = match parse_correlate_options(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            correlate_command(opts)
        }
        "tui" => {
            let cfg = match AppConfig::load() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            let opts = match parse_tui_options(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            tui_command(&cfg, opts)
        }
        "note" => {
            let cfg = match AppConfig::load() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            let opts = match parse_note_options(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            note_command(&cfg, opts)
        }
        "bench-server" => {
            let cfg = match AppConfig::load() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            let opts = match parse_bench_server_options(&args) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    std::process::exit(1);
                }
            };
            bench_server_command(&cfg, opts)
        }
        _ => {
            usage();
            Err("invalid command".into())
        }
    };

    if let Err(e) = result {
        eprintln!("{}", e);
        std::process::exit(1);
    }
}
