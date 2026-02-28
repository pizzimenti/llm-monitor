# llm-monitor Rust Rebuild Spec

## Objectives
- Replace the legacy shell monitor with a standalone Rust binary.
- Preserve current behavior and output format first.
- Make privilege requirements explicit and safe.
- Support degraded collection when low-level metrics are blocked.

## Scope (V1)
- Linux-only, parity with current shell script:
  - `start`, `stop`, `status`, `collect`
  - `metrics.csv`, `top.log`, `session_info.txt`
  - `state/monitor.pid`, `state/current_session`
- Add new commands/options for privilege-aware operation:
  - `probe`
  - `--mode user|auto|privileged`
  - `--require-metrics core|gpu|full`

## CLI Contract
All existing shell-compatible text outputs remain default unless `--json` is requested.

```text
llm-monitor start [--interval-sec N] [--top-every N]
                  [--mode user|auto|privileged]
                  [--require-metrics core|gpu|full]
                  [--escalate none|sudo|systemd]
                  [--json]

llm-monitor stop [--json]

llm-monitor status [--json]

llm-monitor probe [--mode user|auto|privileged]
                  [--require-metrics core|gpu|full]
                  [--json]

llm-monitor collect --session-dir PATH
                    --interval-sec N
                    --top-every N
                    --mode user|auto|privileged
                    --require-metrics core|gpu|full
                    [--owner-uid UID --owner-gid GID]
```

## Privilege Model
### Modes
- `user`: never escalate; collect only readable metrics.
- `auto`: run probe; escalate only if required metrics are blocked.
- `privileged`: fail if elevated access is unavailable.

### Escalation Backends
- `none`: no escalation.
- `sudo`: spawn privileged `collect`.
- `systemd`: spawn collector as transient service (`systemd-run`) when available.

### Required Metric Sets
- `core`: CPU, memory, swap, zram, PSI, vmstat, process groups, top snapshots.
- `gpu`: DRM GPU metrics (`mem_info_*`, `gpu_busy_percent`, `vcn_busy_percent`).
- `full`: `core + gpu` plus future privileged collectors (perf/eBPF/hwmon plugins).

If a required set cannot be satisfied:
- `start` exits non-zero with actionable message.
- `probe` reports blocked metrics and why.

## Access Matrix (Current Script Parity)
- `/proc/uptime`, `/proc/loadavg`, `/proc/meminfo`, `/proc/stat`: usually user-readable.
- `/proc/swaps`, `/proc/vmstat`, `/proc/pressure/memory`: usually user-readable.
- `/sys/block/zram0/mm_stat`: may be absent; readable on many distros.
- `/sys/class/drm/card*/device/mem_info_*`, `gpu_busy_percent`, `vcn_busy_percent`:
  - may require `video`/`render` group or root, depending on distro/driver policy.
- `/proc/*` process details for grouping/top:
  - can be restricted by `hidepid` mount options, container policy, or LSM.

## Repository Layout
```text
Cargo.toml
src/
  main.rs
  cli.rs
  config.rs
  controller.rs
  lifecycle.rs
  probe.rs
  output.rs
  collect/
    mod.rs
    loop.rs
    sample.rs
    csv_schema.rs
    procfs.rs
    sysfs_gpu.rs
    process_groups.rs
    top_snapshot.rs
  fs/
    atomic.rs
    safe_open.rs
  os/
    process.rs
    signal.rs
```

## Module Responsibilities
- `main.rs`: command dispatch and exit codes.
- `cli.rs`: clap definitions and validation.
- `config.rs`: env defaults (`PROJECT_ROOT`, `LOG_ROOT`, `STATE_ROOT`, intervals).
- `controller.rs`: start/stop/status/probe orchestration.
- `lifecycle.rs`: PID/session files, stale PID detection, detached spawn.
- `probe.rs`: source readability checks + requirement evaluation.
- `output.rs`: key=value and JSON output formats.
- `collect/*`: metric sampling and file writes.
- `fs/safe_open.rs`: anti-symlink open options, file mode handling.
- `os/*`: signal handling and process metadata access.

## Core Types (API Draft)
```rust
pub enum RunMode {
    User,
    Auto,
    Privileged,
}

pub enum RequireMetrics {
    Core,
    Gpu,
    Full,
}

pub enum EscalationBackend {
    None,
    Sudo,
    Systemd,
}

pub enum AccessState {
    Available,
    PermissionDenied,
    NotSupported,
    Error(String),
}

pub struct PathsConfig {
    pub project_root: std::path::PathBuf,
    pub log_root: std::path::PathBuf,
    pub state_root: std::path::PathBuf,
}

pub struct StartConfig {
    pub interval_sec: u64,
    pub top_every: u64,
    pub mode: RunMode,
    pub require_metrics: RequireMetrics,
    pub escalation: EscalationBackend,
}

pub struct CollectorConfig {
    pub session_dir: std::path::PathBuf,
    pub interval_sec: u64,
    pub top_every: u64,
    pub mode: RunMode,
    pub require_metrics: RequireMetrics,
    pub owner_uid: Option<u32>,
    pub owner_gid: Option<u32>,
}

pub struct ProbeItem {
    pub metric: &'static str,
    pub source: &'static str,
    pub state: AccessState,
    pub details: Option<String>,
}

pub struct ProbeReport {
    pub items: Vec<ProbeItem>,
    pub satisfies_requirements: bool,
}

pub struct MetricSample {
    pub timestamp: chrono::DateTime<chrono::FixedOffset>,
    pub uptime_seconds: f64,
    pub load1: f32,
    pub load5: f32,
    pub load15: f32,
    pub cpu_util_pct: f32,
    // Remaining fields exactly match CSV columns from shell script.
}
```

## Public Function Contracts
```rust
pub fn start_monitor(paths: &PathsConfig, cfg: &StartConfig) -> anyhow::Result<StartResult>;
pub fn stop_monitor(paths: &PathsConfig) -> anyhow::Result<StopResult>;
pub fn status_monitor(paths: &PathsConfig) -> anyhow::Result<StatusResult>;
pub fn run_probe(paths: &PathsConfig, mode: RunMode, req: RequireMetrics) -> anyhow::Result<ProbeReport>;
pub fn run_collector(cfg: CollectorConfig) -> anyhow::Result<()>;
```

## Process and Ownership Rules
- `start` creates session dir and writes `state/current_session`.
- Collector PID stored in `state/monitor.pid`.
- If collector is privileged, pass `--owner-uid/--owner-gid` so written artifacts remain user-owned.
- `stop` sends SIGTERM, waits briefly, then SIGKILL fallback.
- `status` reports `running/stopped` and stale PID state exactly like script.

## Output Compatibility Rules
- Keep same CSV header and column order as current `metrics.csv`.
- Keep `session_info.txt` key names and add new optional keys:
  - `mode=...`
  - `require_metrics=...`
  - `escalation=...`
  - `probe_summary=...`
- Keep `top.log` snapshot format close enough for existing consumers.

## Failure and Degraded Behavior
- Missing optional source (e.g., no zram, no GPU): record `0` values or `none` metadata exactly like current behavior.
- Permission denied:
  - if metric is not required: continue, mark in probe/session info.
  - if metric is required: fail fast in `start`.
- Parse errors on one sample should not crash monitor; write diagnostic and continue where possible.

## Security Constraints
- Do not shell out for metric collection (`ps` replacement should be procfs-based in V2; V1 may keep `ps` fallback if needed for parity).
- Use canonicalized paths under configured roots.
- Use atomic writes for PID/session pointer files.
- Open files with no-follow semantics where supported.

## Milestones
1. `M1` parity skeleton
- Build CLI and lifecycle behavior.
- Spawn detached `collect`; write `collector.out`.

2. `M2` metric parity
- Implement all current CSV fields from proc/sysfs.
- Preserve top snapshots and process grouping logic.

3. `M3` privilege-aware operation
- Implement probe + mode/require/escalation logic.
- Add ownership handling for privileged collector output.

4. `M4` hardening + tests
- Unit tests for parsers and schema formatting.
- Integration tests for start/status/stop and degraded permissions.

## Acceptance Criteria
- Running old script vs new binary for same interval produces:
  - same file set (`metrics.csv`, `top.log`, `session_info.txt`, `collector.out`)
  - same CSV header and numeric field count.
- `start/stop/status` default text output remains script-compatible.
- `probe` clearly identifies permission-gated metrics before runtime.
- Required metric policy (`core/gpu/full`) is enforced deterministically.
