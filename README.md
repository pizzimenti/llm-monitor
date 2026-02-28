# llm-monitor

## Abstract

`llm-monitor` is a Linux-first hardware and process monitor for local LLM sessions (including LM Studio workflows).  
It collects low-level system signals to help diagnose slowdowns, instability, and resource bottlenecks during inference or tuning.

The project is authored and copyrighted by Bradley Pizzimenti and was built with assistance from Codex-5.3.

## Instructions

### Requirements

- Linux
- Rust toolchain (`cargo`)
- Optional for privileged collection paths: `sudo` and/or `systemd-run`

### Build

```bash
cargo build
```

### Run

```bash
./target/debug/llm-monitor start
./target/debug/llm-monitor status
./target/debug/llm-monitor stop
./target/debug/llm-monitor probe --mode auto --require-metrics full
./target/debug/llm-monitor tui
```

### Correlate LM Studio logs with hardware metrics

```bash
./target/debug/llm-monitor correlate \
  --session-dir logs/sessions/<session-id> \
  --lm-log /path/to/lmstudio.log \
  [--window-sec 3] \
  [--limit 200]
```

### TUI dashboard

```bash
./target/debug/llm-monitor tui \
  [--session-dir logs/sessions/<session-id>] \
  [--lm-log /path/to/lmstudio.log] \
  [--refresh-ms 1000] \
  [--top-n 10]
```

Views and controls:
- `h`: home dashboard
- `l`: sessions browser (up/down + enter to select)
- `n`: start-capture form (up/down + left/right to edit; `enter` to start)
- `s`: start capture
- `x`: stop capture
- `p`: probe with current start-form mode/requirements
- `r`: refresh
- `q`/`Esc`/`Ctrl+C`: quit

For scripting/tests:

```bash
./target/debug/llm-monitor tui --session-dir logs/sessions/<session-id> --once
```

### Start options

```bash
./target/debug/llm-monitor start <interval_seconds> <top_every_samples> \
  --mode user|auto|privileged \
  --require-metrics core|gpu|full \
  --escalate none|sudo|systemd
```

### Environment variables

- `PROJECT_ROOT` (default: current project)
- `LOG_ROOT` (default: `<project>/logs/sessions`)
- `STATE_ROOT` (default: `<project>/state`)
- `INTERVAL_DEFAULT` (default: `2`)
- `TOP_EVERY_DEFAULT` (default: `15`)

### Output files

Each session writes:
- `logs/sessions/<timestamp>/metrics.csv`
- `logs/sessions/<timestamp>/top.log`
- `logs/sessions/<timestamp>/session_info.txt`
- `logs/sessions/<timestamp>/collector.out`

State pointers:
- `state/monitor.pid`
- `state/current_session`

## License

This project is licensed under the MIT License. See [LICENSE](./LICENSE).

Copyright (c) 2026 Bradley Pizzimenti.
