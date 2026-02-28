# llm-monitor

Low-level Linux system monitor for local LLM tuning sessions (originally for LM Studio), migrated from a shell script to a standalone Rust binary.

Current state:
- `M1` complete: lifecycle parity (`start`, `stop`, `status`, detached collector).
- `M2` complete: metric collection parity for the existing CSV schema.
- `M3` complete: probe-driven privilege policy and escalation wiring.
- `M4` in progress: initial hardening and test coverage landed.

Reference spec:
- [`docs/rust-rebuild-spec.md`](docs/rust-rebuild-spec.md)

## Quick Start

Build:

```bash
cargo build
```

Run:

```bash
./target/debug/llm-monitor start
./target/debug/llm-monitor status
./target/debug/llm-monitor stop
./target/debug/llm-monitor probe --mode auto --require-metrics full
```

Optional args:

```bash
./target/debug/llm-monitor start <interval_seconds> <top_every_samples> \
  --mode user|auto|privileged \
  --require-metrics core|gpu|full \
  --escalate none|sudo|systemd
```

Examples:
- `./target/debug/llm-monitor start 2 15`
- `./target/debug/llm-monitor start 1 3`

## Environment Variables

- `PROJECT_ROOT`: project base directory.
- `LOG_ROOT`: monitor session root (default: `<project>/logs/sessions`).
- `STATE_ROOT`: state file root (default: `<project>/state`).
- `INTERVAL_DEFAULT`: sample interval seconds (default: `2`).
- `TOP_EVERY_DEFAULT`: top snapshot cadence in samples (default: `15`).

## Session Artifacts

Each run writes to `logs/sessions/<timestamp>/`:
- `metrics.csv`: time-series metrics with fixed column schema.
- `top.log`: periodic top-process snapshots by RSS.
- `session_info.txt`: run metadata.
- `collector.out`: collector stdout/stderr.

State files:
- `state/monitor.pid`
- `state/current_session`

## Privilege Notes (Current Behavior)

- `probe` evaluates metric source access before launch and reports blockers.
- `start` enforces required metric policy:
  - `--mode user`: never escalates.
  - `--mode auto`: escalates only when required metrics are permission-blocked.
  - `--mode privileged`: requires elevated collector when not root.
- `--escalate sudo|systemd` backends are implemented.
- Required metric blockers that are `not_supported` or `error` fail fast.
- When running escalated collector paths, ownership hints are passed so session files are reassigned to the invoking user when possible.

## Milestones

### M1: Lifecycle Parity (Complete)

- Rust binary scaffolded with `start`, `stop`, `status`, `collect`.
- Detached collector process (`setsid`) with PID/session state files.
- Session directory creation and artifact file wiring.
- `SIGTERM` then `SIGKILL` fallback on stop.
- Script-compatible status output format.

### M2: Metrics Parity (Complete)

- Ported existing shell metrics pipeline into Rust:
  - `/proc/uptime`, `/proc/loadavg`, `/proc/stat`
  - `/proc/meminfo`, `/proc/swaps`, `/proc/vmstat`, `/proc/pressure/memory`
  - `/sys/block/zram0/mm_stat`
  - `/sys/class/drm/card*/device/*` (when readable)
  - Process grouping and top snapshots via `ps`
- Kept CSV header and column order aligned with prior shell output.
- Recreated `session_info.txt` keys including GPU card detection.

### M3: Privilege-Aware Operation (Complete)

- Added `probe` command for preflight access checks.
- Added explicit modes: `user`, `auto`, `privileged`.
- Added requirement levels: `core`, `gpu`, `full`.
- Added escalation backends: `none`, `sudo`, `systemd`.
- Enforced fail-fast behavior when required metrics are blocked.
- Added `mode`, `require_metrics`, `escalation`, and `probe_summary` to `session_info.txt`.
- Added ownership hints for escalated collector paths.

### M4: Hardening + Test Coverage (In Progress)

Done:
- Unit tests for parser logic in collector (`/proc` and `/sys` parsing helpers).
- Fixture-file based parser tests under `tests/fixtures`.
- Integration test for `start -> status -> stop -> status` lifecycle flow.
- Policy integration tests for `user/auto/privileged` mode decisions.
- State file hardening:
  - symlink target rejection on reads/writes
  - stricter atomic write path using `create_new` + `0600` + `sync_all`
- Configured root hardening:
  - symlink rejection for `PROJECT_ROOT`, `LOG_ROOT`, and `STATE_ROOT`
  - canonicalization checks for configured roots

Remaining:
- Expand permission matrix on real restricted environments:
  - `video`/`render` group variations
  - restricted `hidepid`
  - privileged collector on host with working sudo/systemd escalation
- Improve resilience around transient read/parse errors during long runs.

### M5: Extensibility + Reporting (Proposed)

- Internal plugin/back-end model for optional collectors (`perf`, `eBPF`, `hwmon`).
- Built-in report generation in `reports/` (session summary and anomaly markers).
- Optional export sinks (Prometheus/OpenTelemetry/JSON stream).
- Long-run operations:
  - retention and pruning policies
  - disk usage guardrails
  - session indexing/search
- Optional TUI/live dashboard for real-time tuning sessions.

## Project Layout

- `src/main.rs`: command dispatch and lifecycle control.
- `src/config.rs`: env/default path resolution.
- `src/lifecycle.rs`: PID/session state helpers and signaling.
- `src/collector.rs`: sampling loop and output writers.
- `bin/llm-monitor.legacy.sh`: original shell implementation (legacy reference).
