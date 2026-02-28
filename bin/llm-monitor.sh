#!/usr/bin/env bash
set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]}"
if command -v readlink >/dev/null 2>&1; then
  SCRIPT_PATH="$(readlink -f -- "$SCRIPT_PATH" 2>/dev/null || echo "$SCRIPT_PATH")"
fi
SCRIPT_DIR="$(cd -- "$(dirname -- "$SCRIPT_PATH")" && pwd)"
PROJECT_ROOT="${PROJECT_ROOT:-$(cd -- "$SCRIPT_DIR/.." && pwd)}"
LOG_ROOT="${LOG_ROOT:-$PROJECT_ROOT/logs/sessions}"
STATE_ROOT="${STATE_ROOT:-$PROJECT_ROOT/state}"
INTERVAL_DEFAULT="${INTERVAL_DEFAULT:-2}"
TOP_EVERY_DEFAULT="${TOP_EVERY_DEFAULT:-15}"

usage() {
  cat <<'EOF'
Usage:
  llm-monitor.sh start [interval_seconds] [top_every_samples]
  llm-monitor.sh stop
  llm-monitor.sh status

Environment:
  PROJECT_ROOT        Project base directory (default: parent of script dir)
  LOG_ROOT            Directory for monitor sessions (default: <project>/logs/sessions)
  STATE_ROOT          Directory for pid/session pointers (default: <project>/state)
  INTERVAL_DEFAULT    Default sampling interval seconds (default: 2)
  TOP_EVERY_DEFAULT   Write top-process snapshot every N samples (default: 15)
EOF
}

ensure_log_root() {
  mkdir -p "$LOG_ROOT"
  mkdir -p "$STATE_ROOT"
}

pid_file() {
  echo "$STATE_ROOT/monitor.pid"
}

session_file() {
  echo "$STATE_ROOT/current_session"
}

is_running() {
  local pid="$1"
  kill -0 "$pid" 2>/dev/null
}

find_gpu_card() {
  local c
  for c in /sys/class/drm/card*; do
    if [[ -f "$c/device/mem_info_vram_total" ]]; then
      echo "$c"
      return 0
    fi
  done
  return 1
}

sample_proc_groups() {
  ps -eo comm=,rss=,args= | awk '
    {
      comm=$1
      rss=$2 + 0
      line=$0

      if (comm == "chrome") {chrome_rss += rss; chrome_cnt++}
      if (comm == "lm-studio") {lmstudio_rss += rss; lmstudio_cnt++}
      if (line ~ /(lmstudio|ollama|llama|vllm|text-generation|kobold)/) {llm_rss += rss; llm_cnt++}
      if (line ~ /(android-studio|studio\.sh)/) {studio_rss += rss; studio_cnt++}
      if (line ~ /(qemu-system|emulator)/) {emu_rss += rss; emu_cnt++}
      if (line ~ /(gradle|GradleDaemon)/) {gradle_rss += rss; gradle_cnt++}
      if (comm == "java") {java_rss += rss; java_cnt++}
    }
    END {
      printf "%.1f,%d,%.1f,%d,%.1f,%d,%.1f,%d,%.1f,%d,%.1f,%d,%.1f,%d\n",
        chrome_rss / 1024, chrome_cnt,
        lmstudio_rss / 1024, lmstudio_cnt,
        llm_rss / 1024, llm_cnt,
        studio_rss / 1024, studio_cnt,
        emu_rss / 1024, emu_cnt,
        gradle_rss / 1024, gradle_cnt,
        java_rss / 1024, java_cnt
    }'
}

collect_loop() {
  local session_dir="$1"
  local interval="$2"
  local top_every="$3"

  local metrics_csv="$session_dir/metrics.csv"
  local top_log="$session_dir/top.log"
  local info_txt="$session_dir/session_info.txt"
  local card=""

  card="$(find_gpu_card || true)"

  {
    echo "started_at=$(date --iso-8601=seconds)"
    echo "hostname=$(hostname)"
    echo "kernel=$(uname -r)"
    echo "interval_seconds=$interval"
    echo "top_every_samples=$top_every"
    if [[ -n "$card" ]]; then
      echo "gpu_card=$card"
    else
      echo "gpu_card=none"
    fi
  } >"$info_txt"

  cat >"$metrics_csv" <<'EOF'
timestamp,uptime_seconds,load1,load5,load15,cpu_util_pct,mem_total_mb,mem_available_mb,mem_used_mb,swap_total_mb,swap_free_mb,swap_used_mb,zram_size_mb,zram_used_mb,zram_orig_data_mb,zram_compr_data_mb,zram_mem_used_mb,psi_some_avg10,psi_full_avg10,pswpin,pswpout,pgscan_kswapd,pgscan_direct,pgsteal_kswapd,pgsteal_direct,allocstall_normal,allocstall_movable,oom_kill,gpu_vram_total_mb,gpu_vram_used_mb,gpu_gtt_total_mb,gpu_gtt_used_mb,gpu_busy_pct,vcn_busy_pct,chrome_rss_mb,chrome_count,lmstudio_rss_mb,lmstudio_count,llm_related_rss_mb,llm_related_count,studio_rss_mb,studio_count,emulator_rss_mb,emulator_count,gradle_rss_mb,gradle_count,java_rss_mb,java_count
EOF

  local prev_total=0
  local prev_idle=0
  local sample_n=0

  while true; do
    local ts uptime_s load1 load5 load15
    local mem_total_kb mem_available_kb swap_total_kb swap_free_kb
    local mem_used_kb swap_used_kb
    local zram_size_kb zram_used_kb
    local zram_orig zram_compr zram_mem_used
    local psi_some10 psi_full10
    local pswpin pswpout pgscan_kswapd pgscan_direct pgsteal_kswapd pgsteal_direct allocstall_normal allocstall_movable oom_kill
    local gpu_vram_total gpu_vram_used gpu_gtt_total gpu_gtt_used gpu_busy vcn_busy
    local proc_stats
    local cpu_line cpu_total cpu_idle dt di cpu_util

    ts="$(date --iso-8601=seconds)"
    read -r uptime_s _ </proc/uptime
    read -r load1 load5 load15 _ </proc/loadavg

    read -r mem_total_kb mem_available_kb swap_total_kb swap_free_kb < <(
      awk '
        /^MemTotal:/ {mt=$2}
        /^MemAvailable:/ {ma=$2}
        /^SwapTotal:/ {st=$2}
        /^SwapFree:/ {sf=$2}
        END {printf "%d %d %d %d\n", mt, ma, st, sf}
      ' /proc/meminfo
    )
    mem_used_kb=$((mem_total_kb - mem_available_kb))
    swap_used_kb=$((swap_total_kb - swap_free_kb))

    read -r zram_size_kb zram_used_kb < <(
      awk '$1=="/dev/zram0"{print $3, $4}' /proc/swaps
    )
    if [[ -z "${zram_size_kb:-}" ]]; then
      zram_size_kb=0
      zram_used_kb=0
    fi

    if [[ -r /sys/block/zram0/mm_stat ]]; then
      read -r zram_orig zram_compr zram_mem_used _ </sys/block/zram0/mm_stat || true
    else
      zram_orig=0
      zram_compr=0
      zram_mem_used=0
    fi
    zram_orig="${zram_orig:-0}"
    zram_compr="${zram_compr:-0}"
    zram_mem_used="${zram_mem_used:-0}"

    read -r psi_some10 psi_full10 < <(
      awk '
        /^some/ {
          for(i=1;i<=NF;i++) if ($i ~ /^avg10=/) {split($i,a,"="); some=a[2]}
        }
        /^full/ {
          for(i=1;i<=NF;i++) if ($i ~ /^avg10=/) {split($i,a,"="); full=a[2]}
        }
        END {printf "%s %s\n", some+0, full+0}
      ' /proc/pressure/memory
    )

    read -r pswpin pswpout pgscan_kswapd pgscan_direct pgsteal_kswapd pgsteal_direct allocstall_normal allocstall_movable oom_kill < <(
      awk '
        /^(pswpin|pswpout|pgscan_kswapd|pgscan_direct|pgsteal_kswapd|pgsteal_direct|allocstall_normal|allocstall_movable|oom_kill)$/ {
          a[$1]=$2
        }
        END {
          printf "%d %d %d %d %d %d %d %d %d\n",
            a["pswpin"]+0, a["pswpout"]+0, a["pgscan_kswapd"]+0, a["pgscan_direct"]+0,
            a["pgsteal_kswapd"]+0, a["pgsteal_direct"]+0, a["allocstall_normal"]+0,
            a["allocstall_movable"]+0, a["oom_kill"]+0
        }
      ' /proc/vmstat
    )

    read -r _ cpu_total cpu_idle < <(
      awk '
        /^cpu / {
          total = 0
          for (i=2; i<=9; i++) total += $i
          idle = $5 + $6
          printf "cpu %d %d\n", total, idle
          exit
        }
      ' /proc/stat
    )
    if (( prev_total > 0 )); then
      dt=$((cpu_total - prev_total))
      di=$((cpu_idle - prev_idle))
      cpu_util="$(awk -v dt="$dt" -v di="$di" 'BEGIN {if (dt <= 0) print "0.0"; else printf "%.1f", (100.0 * (dt - di)) / dt}')"
    else
      cpu_util="0.0"
    fi
    prev_total=$cpu_total
    prev_idle=$cpu_idle

    if [[ -n "$card" ]]; then
      gpu_vram_total="$(cat "$card/device/mem_info_vram_total" 2>/dev/null || echo 0)"
      gpu_vram_used="$(cat "$card/device/mem_info_vram_used" 2>/dev/null || echo 0)"
      gpu_gtt_total="$(cat "$card/device/mem_info_gtt_total" 2>/dev/null || echo 0)"
      gpu_gtt_used="$(cat "$card/device/mem_info_gtt_used" 2>/dev/null || echo 0)"
      gpu_busy="$(cat "$card/device/gpu_busy_percent" 2>/dev/null || echo 0)"
      vcn_busy="$(cat "$card/device/vcn_busy_percent" 2>/dev/null || echo 0)"
    else
      gpu_vram_total=0
      gpu_vram_used=0
      gpu_gtt_total=0
      gpu_gtt_used=0
      gpu_busy=0
      vcn_busy=0
    fi

    proc_stats="$(sample_proc_groups)"

    printf "%s,%.0f,%s,%s,%s,%s,%.1f,%.1f,%.1f,%.1f,%.1f,%.1f,%.1f,%.1f,%.1f,%.1f,%.1f,%s,%s,%d,%d,%d,%d,%d,%d,%d,%d,%d,%.1f,%.1f,%.1f,%.1f,%s,%s,%s\n" \
      "$ts" \
      "$uptime_s" \
      "$load1" "$load5" "$load15" \
      "$cpu_util" \
      "$(awk -v x="$mem_total_kb" 'BEGIN {printf "%.1f", x/1024}')" \
      "$(awk -v x="$mem_available_kb" 'BEGIN {printf "%.1f", x/1024}')" \
      "$(awk -v x="$mem_used_kb" 'BEGIN {printf "%.1f", x/1024}')" \
      "$(awk -v x="$swap_total_kb" 'BEGIN {printf "%.1f", x/1024}')" \
      "$(awk -v x="$swap_free_kb" 'BEGIN {printf "%.1f", x/1024}')" \
      "$(awk -v x="$swap_used_kb" 'BEGIN {printf "%.1f", x/1024}')" \
      "$(awk -v x="$zram_size_kb" 'BEGIN {printf "%.1f", x/1024}')" \
      "$(awk -v x="$zram_used_kb" 'BEGIN {printf "%.1f", x/1024}')" \
      "$(awk -v x="$zram_orig" 'BEGIN {printf "%.1f", x/1024/1024}')" \
      "$(awk -v x="$zram_compr" 'BEGIN {printf "%.1f", x/1024/1024}')" \
      "$(awk -v x="$zram_mem_used" 'BEGIN {printf "%.1f", x/1024/1024}')" \
      "$psi_some10" "$psi_full10" \
      "$pswpin" "$pswpout" "$pgscan_kswapd" "$pgscan_direct" "$pgsteal_kswapd" "$pgsteal_direct" "$allocstall_normal" "$allocstall_movable" "$oom_kill" \
      "$(awk -v x="$gpu_vram_total" 'BEGIN {printf "%.1f", x/1024/1024}')" \
      "$(awk -v x="$gpu_vram_used" 'BEGIN {printf "%.1f", x/1024/1024}')" \
      "$(awk -v x="$gpu_gtt_total" 'BEGIN {printf "%.1f", x/1024/1024}')" \
      "$(awk -v x="$gpu_gtt_used" 'BEGIN {printf "%.1f", x/1024/1024}')" \
      "$gpu_busy" "$vcn_busy" \
      "$proc_stats" \
      >>"$metrics_csv"

    if (( sample_n % top_every == 0 )); then
      {
        echo "[$ts] top processes by RSS (MiB)"
        ps -eo pid,comm,rss,%cpu,%mem,args --sort=-rss | head -n 25 | awk 'NR==1 {print; next} {printf "%s %s %.1f %s %s %s\n", $1, $2, $3/1024, $4, $5, substr($0, index($0,$6))}'
        echo
      } >>"$top_log"
    fi

    sample_n=$((sample_n + 1))
    sleep "$interval"
  done
}

start_monitor() {
  ensure_log_root

  local pidf sessf
  pidf="$(pid_file)"
  sessf="$(session_file)"

  if [[ -f "$pidf" ]]; then
    local existing_pid
    existing_pid="$(cat "$pidf" 2>/dev/null || true)"
    if [[ -n "$existing_pid" ]] && is_running "$existing_pid"; then
      echo "monitor already running (pid=$existing_pid)"
      [[ -f "$sessf" ]] && echo "session=$(cat "$sessf")"
      return 0
    fi
  fi

  local interval="${1:-$INTERVAL_DEFAULT}"
  local top_every="${2:-$TOP_EVERY_DEFAULT}"
  local session
  session="$(date +%Y%m%d-%H%M%S)"
  local session_dir="$LOG_ROOT/$session"
  mkdir -p "$session_dir"

  nohup bash "$0" collect "$session_dir" "$interval" "$top_every" >"$session_dir/collector.out" 2>&1 &
  local pid=$!
  echo "$pid" >"$pidf"
  echo "$session_dir" >"$sessf"

  echo "started pid=$pid"
  echo "session_dir=$session_dir"
  echo "metrics_csv=$session_dir/metrics.csv"
  echo "top_log=$session_dir/top.log"
}

stop_monitor() {
  ensure_log_root
  local pidf
  pidf="$(pid_file)"
  if [[ ! -f "$pidf" ]]; then
    echo "monitor is not running"
    return 0
  fi

  local pid
  pid="$(cat "$pidf" 2>/dev/null || true)"
  if [[ -z "$pid" ]]; then
    rm -f "$pidf"
    echo "monitor pid file was empty; cleaned up"
    return 0
  fi

  if is_running "$pid"; then
    kill "$pid" 2>/dev/null || true
    sleep 0.2
    if is_running "$pid"; then
      kill -9 "$pid" 2>/dev/null || true
    fi
    echo "stopped pid=$pid"
  else
    echo "monitor was not running (stale pid=$pid)"
  fi
  rm -f "$pidf"
}

status_monitor() {
  ensure_log_root
  local pidf sessf
  pidf="$(pid_file)"
  sessf="$(session_file)"

  if [[ ! -f "$pidf" ]]; then
    echo "status=stopped"
    [[ -f "$sessf" ]] && echo "last_session=$(cat "$sessf")"
    return 0
  fi

  local pid
  pid="$(cat "$pidf" 2>/dev/null || true)"
  if [[ -n "$pid" ]] && is_running "$pid"; then
    echo "status=running"
    echo "pid=$pid"
    [[ -f "$sessf" ]] && echo "session_dir=$(cat "$sessf")"
  else
    echo "status=stopped"
    echo "stale_pid=$pid"
    [[ -f "$sessf" ]] && echo "last_session=$(cat "$sessf")"
  fi
}

cmd="${1:-}"
case "$cmd" in
  start)
    shift
    start_monitor "${1:-}" "${2:-}"
    ;;
  stop)
    stop_monitor
    ;;
  status)
    status_monitor
    ;;
  collect)
    shift
    collect_loop "$1" "$2" "$3"
    ;;
  *)
    usage
    exit 1
    ;;
esac
