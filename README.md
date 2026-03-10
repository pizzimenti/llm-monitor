# llm-monitor

## Abstract

`llm-monitor` is a Linux-first hardware and process monitor for local LLM sessions (including LM Studio workflows).  
It collects low-level system signals to help diagnose slowdowns, instability, and resource bottlenecks during inference or tuning.
The preferred workflow is script-first: start capture, exercise the model, stop capture, then inspect the raw logs with your own tools or another LLM.

The project is authored and copyrighted by Bradley Pizzimenti and was built with assistance from Codex-5.3.

## Instructions

### Requirements

- Linux
- Rust toolchain (`cargo`)
- `sudo` (recommended for default full-metrics auto escalation)

### Build

```bash
cargo build
```

### Run

```bash
./target/debug/llm-monitor start
./target/debug/llm-monitor status
./target/debug/llm-monitor stop
./target/debug/llm-monitor probe
./target/debug/llm-monitor note --current --kind latency --message "first token felt slow"
```

### Correlate LM Studio logs with hardware metrics

```bash
./target/debug/llm-monitor correlate \
  --session-dir logs/sessions/<session-id> \
  --lm-log /path/to/lmstudio.log \
  [--window-sec 3] \
  [--limit 200]
```

### Session notes

Append timestamped observations while a run is in progress:

```bash
./target/debug/llm-monitor note --current --kind quality --message "hallucinated file path"
./target/debug/llm-monitor note --current --kind memory --message "desktop became sluggish during long output"
```

Notes are written to `logs/sessions/<timestamp>/notes.log`.

### Start options

```bash
./target/debug/llm-monitor start <interval_seconds> <top_every_samples> \
  --mode user|auto|privileged \
  --require-metrics core|gpu|full \
  --escalate none|sudo|systemd \
  [--label <name>] \
  [--model <name>] \
  [--variant <name>] \
  [--target-context <tokens>] \
  [--prompt-set <name>] \
  [--lm-log <path>] \
  [--notes <text>]
```

The extra benchmark fields are copied into `session_info.txt` so the run stays self-describing.

### Qwen benchmark workflow

For a first Qwen 3.5 9B 4k pass:

```bash
LM_LOG=$(ls -t ~/.lmstudio/server-logs/*/*.log | head -1)

./target/debug/llm-monitor start 1 5 \
  --mode auto \
  --require-metrics full \
  --label qwen-3.5-9b-4k \
  --model qwen3.5-9b \
  --variant 4k \
  --target-context 4096 \
  --prompt-set baseline \
  --lm-log "$LM_LOG"
```

Then:
- Load the model in LM Studio.
- Run the prompts you care about.
- Add notes with `llm-monitor note --current ...` when something looks wrong or impressive.
- Stop capture with `./target/debug/llm-monitor stop`.
- Correlate with LM Studio logs using `llm-monitor correlate`.

Keep offload, threads, cache, and related LM Studio settings fixed between the 4k and 6k passes unless you are explicitly testing those knobs.

### Optional TUI

The TUI still exists, but it is optional and not the primary workflow.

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

Default `start` profile (no flags):
- `interval_seconds=1`
- `top_every_samples=5`
- `mode=auto`
- `require_metrics=full`
- `escalate=sudo` (unless already running as root)

### Environment variables

- `PROJECT_ROOT` (default: current project)
- `LOG_ROOT` (default: `<project>/logs/sessions`)
- `STATE_ROOT` (default: `<project>/state`)
- `INTERVAL_DEFAULT` (default: `1`)
- `TOP_EVERY_DEFAULT` (default: `5`)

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
