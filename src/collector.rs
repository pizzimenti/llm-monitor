use crate::lifecycle::{chown_path, is_effective_root, iso8601_now};
use std::collections::HashMap;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

type AppResult<T> = Result<T, Box<dyn Error>>;

const METRICS_HEADER: &str = "timestamp,uptime_seconds,load1,load5,load15,cpu_util_pct,mem_total_mb,mem_available_mb,mem_used_mb,swap_total_mb,swap_free_mb,swap_used_mb,zram_size_mb,zram_used_mb,zram_orig_data_mb,zram_compr_data_mb,zram_mem_used_mb,psi_some_avg10,psi_full_avg10,pswpin,pswpout,pgscan_kswapd,pgscan_direct,pgsteal_kswapd,pgsteal_direct,allocstall_normal,allocstall_movable,oom_kill,gpu_vram_total_mb,gpu_vram_used_mb,gpu_gtt_total_mb,gpu_gtt_used_mb,gpu_busy_pct,vcn_busy_pct,chrome_rss_mb,chrome_count,lmstudio_rss_mb,lmstudio_count,llm_related_rss_mb,llm_related_count,studio_rss_mb,studio_count,emulator_rss_mb,emulator_count,gradle_rss_mb,gradle_count,java_rss_mb,java_count";
// Linux O_NOFOLLOW; avoids following symlink targets on open.
const O_NOFOLLOW: i32 = 0o400000;

#[derive(Clone, Debug, Default)]
pub struct CollectMetadata {
    pub mode: String,
    pub require_metrics: String,
    pub escalation: String,
    pub probe_summary: String,
    pub benchmark_label: String,
    pub benchmark_model: String,
    pub benchmark_variant: String,
    pub benchmark_target_context: String,
    pub benchmark_prompt_set: String,
    pub benchmark_lm_log: String,
    pub benchmark_notes: String,
    pub owner_uid: Option<u32>,
    pub owner_gid: Option<u32>,
}

pub fn run_collect_loop(
    session_dir: &Path,
    interval_seconds: f64,
    top_every: u64,
    meta: &CollectMetadata,
) -> AppResult<()> {
    fs::create_dir_all(session_dir)?;
    maybe_fix_owner(session_dir, meta);

    let info_path = session_dir.join("session_info.txt");
    let metrics_path = session_dir.join("metrics.csv");
    let top_log_path = session_dir.join("top.log");

    let started_at = iso8601_now();
    let hostname = command_stdout("hostname").unwrap_or_else(|| "unknown".to_string());
    let kernel = command_stdout_args("uname", &["-r"]).unwrap_or_else(|| "unknown".to_string());
    let gpu_card = find_gpu_card();

    let mut info = String::new();
    info.push_str(&format!("started_at={}\n", started_at));
    info.push_str(&format!("hostname={}\n", hostname));
    info.push_str(&format!("kernel={}\n", kernel));
    info.push_str(&format!(
        "interval_seconds={}\n",
        format_interval(interval_seconds)
    ));
    info.push_str(&format!("top_every_samples={}\n", top_every));
    match &gpu_card {
        Some(card) => info.push_str(&format!("gpu_card={}\n", card.display())),
        None => info.push_str("gpu_card=none\n"),
    }
    if !meta.mode.is_empty() {
        info.push_str(&format!("mode={}\n", meta.mode));
    }
    if !meta.require_metrics.is_empty() {
        info.push_str(&format!("require_metrics={}\n", meta.require_metrics));
    }
    if !meta.escalation.is_empty() {
        info.push_str(&format!("escalation={}\n", meta.escalation));
    }
    if !meta.probe_summary.is_empty() {
        info.push_str(&format!("probe_summary={}\n", meta.probe_summary));
    }
    if !meta.benchmark_label.is_empty() {
        info.push_str(&format!("benchmark_label={}\n", meta.benchmark_label));
    }
    if !meta.benchmark_model.is_empty() {
        info.push_str(&format!("benchmark_model={}\n", meta.benchmark_model));
    }
    if !meta.benchmark_variant.is_empty() {
        info.push_str(&format!("benchmark_variant={}\n", meta.benchmark_variant));
    }
    if !meta.benchmark_target_context.is_empty() {
        info.push_str(&format!(
            "benchmark_target_context={}\n",
            meta.benchmark_target_context
        ));
    }
    if !meta.benchmark_prompt_set.is_empty() {
        info.push_str(&format!(
            "benchmark_prompt_set={}\n",
            meta.benchmark_prompt_set
        ));
    }
    if !meta.benchmark_lm_log.is_empty() {
        info.push_str(&format!("benchmark_lm_log={}\n", meta.benchmark_lm_log));
    }
    if !meta.benchmark_notes.is_empty() {
        info.push_str(&format!("benchmark_notes={}\n", meta.benchmark_notes));
    }
    write_truncate_nofollow(&info_path, &info)?;
    maybe_fix_owner(&session_dir.join("session_info.txt"), meta);

    // Mirror shell behavior: always overwrite header at session start.
    write_truncate_nofollow(&metrics_path, &format!("{}\n", METRICS_HEADER))?;
    maybe_fix_owner(&metrics_path, meta);

    let mut sample_n: u64 = 0;
    let mut prev_total = 0_u64;
    let mut prev_idle = 0_u64;

    loop {
        let ts = iso8601_now();
        let uptime = read_uptime_seconds();
        let (load1, load5, load15) = read_loadavg();
        let mem = read_meminfo();
        let swap = read_swaps();
        let zram_mm = read_zram_mm_stat();
        let (psi_some10, psi_full10) = read_psi_avg10();
        let vm = read_vmstat_counters();

        let (cpu_total, cpu_idle) = read_cpu_totals();
        let cpu_util = if prev_total > 0 {
            let dt = cpu_total.saturating_sub(prev_total) as f64;
            let di = cpu_idle.saturating_sub(prev_idle) as f64;
            if dt > 0.0 {
                100.0 * (dt - di) / dt
            } else {
                0.0
            }
        } else {
            0.0
        };
        prev_total = cpu_total;
        prev_idle = cpu_idle;

        let gpu = read_gpu_stats(gpu_card.as_ref());
        let proc_stats = sample_proc_groups();

        let mut row = Vec::with_capacity(METRICS_HEADER.split(',').count());
        row.push(ts.clone());
        row.push(format!("{:.0}", uptime));
        row.push(load1);
        row.push(load5);
        row.push(load15);
        row.push(format!("{:.1}", cpu_util));

        row.push(fmt_mb_from_kb(mem.mem_total_kb));
        row.push(fmt_mb_from_kb(mem.mem_available_kb));
        row.push(fmt_mb_from_kb(mem.mem_used_kb));
        row.push(fmt_mb_from_kb(mem.swap_total_kb));
        row.push(fmt_mb_from_kb(mem.swap_free_kb));
        row.push(fmt_mb_from_kb(mem.swap_used_kb));
        row.push(fmt_mb_from_kb(swap.zram_size_kb));
        row.push(fmt_mb_from_kb(swap.zram_used_kb));
        row.push(fmt_mb_from_bytes(zram_mm.orig_data_bytes));
        row.push(fmt_mb_from_bytes(zram_mm.compr_data_bytes));
        row.push(fmt_mb_from_bytes(zram_mm.mem_used_total_bytes));

        row.push(psi_some10);
        row.push(psi_full10);

        row.push(vm.pswpin.to_string());
        row.push(vm.pswpout.to_string());
        row.push(vm.pgscan_kswapd.to_string());
        row.push(vm.pgscan_direct.to_string());
        row.push(vm.pgsteal_kswapd.to_string());
        row.push(vm.pgsteal_direct.to_string());
        row.push(vm.allocstall_normal.to_string());
        row.push(vm.allocstall_movable.to_string());
        row.push(vm.oom_kill.to_string());

        row.push(fmt_mb_from_bytes(gpu.gpu_vram_total));
        row.push(fmt_mb_from_bytes(gpu.gpu_vram_used));
        row.push(fmt_mb_from_bytes(gpu.gpu_gtt_total));
        row.push(fmt_mb_from_bytes(gpu.gpu_gtt_used));
        row.push(gpu.gpu_busy_pct);
        row.push(gpu.vcn_busy_pct);

        row.push(format!("{:.1}", proc_stats.chrome_rss_kb / 1024.0));
        row.push(proc_stats.chrome_count.to_string());
        row.push(format!("{:.1}", proc_stats.lmstudio_rss_kb / 1024.0));
        row.push(proc_stats.lmstudio_count.to_string());
        row.push(format!("{:.1}", proc_stats.llm_rss_kb / 1024.0));
        row.push(proc_stats.llm_count.to_string());
        row.push(format!("{:.1}", proc_stats.studio_rss_kb / 1024.0));
        row.push(proc_stats.studio_count.to_string());
        row.push(format!("{:.1}", proc_stats.emu_rss_kb / 1024.0));
        row.push(proc_stats.emu_count.to_string());
        row.push(format!("{:.1}", proc_stats.gradle_rss_kb / 1024.0));
        row.push(proc_stats.gradle_count.to_string());
        row.push(format!("{:.1}", proc_stats.java_rss_kb / 1024.0));
        row.push(proc_stats.java_count.to_string());

        let mut metrics = open_append_nofollow(&metrics_path, false)?;
        writeln!(metrics, "{}", row.join(","))?;

        if sample_n % top_every == 0 {
            append_top_snapshot(&top_log_path, &ts, meta)?;
        }

        sample_n += 1;
        thread::sleep(Duration::from_secs_f64(interval_seconds));
    }
}

fn append_top_snapshot(
    top_log_path: &Path,
    timestamp: &str,
    meta: &CollectMetadata,
) -> AppResult<()> {
    let mut f = open_append_nofollow(top_log_path, true)?;

    writeln!(f, "[{}] top processes by RSS (MiB)", timestamp)?;

    let output = Command::new("ps")
        .args(["-eo", "pid,comm,rss,%cpu,%mem,args", "--sort=-rss"])
        .output();

    match output {
        Ok(out) if out.status.success() => {
            let ps_text = String::from_utf8_lossy(&out.stdout);
            for (idx, line) in ps_text.lines().take(25).enumerate() {
                if idx == 0 {
                    writeln!(f, "{}", line)?;
                    continue;
                }
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 6 {
                    writeln!(f, "{}", line)?;
                    continue;
                }
                let rss_kb = cols[2].parse::<f64>().unwrap_or(0.0);
                let args = cols[5..].join(" ");
                writeln!(
                    f,
                    "{} {} {:.1} {} {} {}",
                    cols[0],
                    cols[1],
                    rss_kb / 1024.0,
                    cols[3],
                    cols[4],
                    args
                )?;
            }
        }
        Ok(out) => {
            writeln!(f, "ps command failed with status {}", out.status)?;
        }
        Err(e) => {
            writeln!(f, "ps command failed: {}", e)?;
        }
    }

    writeln!(f)?;
    maybe_fix_owner(top_log_path, meta);
    Ok(())
}

fn command_stdout(cmd: &str) -> Option<String> {
    command_stdout_args(cmd, &[])
}

fn command_stdout_args(cmd: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(cmd).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let s = String::from_utf8(output.stdout).ok()?;
    let trimmed = s.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn read_uptime_seconds() -> f64 {
    let raw = fs::read_to_string("/proc/uptime").unwrap_or_default();
    let first = raw.split_whitespace().next().unwrap_or("0");
    first.parse::<f64>().unwrap_or(0.0)
}

fn read_loadavg() -> (String, String, String) {
    let raw = fs::read_to_string("/proc/loadavg").unwrap_or_default();
    parse_loadavg(&raw)
}

fn parse_loadavg(raw: &str) -> (String, String, String) {
    let mut it = raw.split_whitespace();
    let l1 = it.next().unwrap_or("0").to_string();
    let l5 = it.next().unwrap_or("0").to_string();
    let l15 = it.next().unwrap_or("0").to_string();
    (l1, l5, l15)
}

fn read_cpu_totals() -> (u64, u64) {
    let raw = fs::read_to_string("/proc/stat").unwrap_or_default();
    parse_cpu_totals(&raw)
}

fn parse_cpu_totals(raw: &str) -> (u64, u64) {
    for line in raw.lines() {
        if !line.starts_with("cpu ") {
            continue;
        }
        let fields: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .map(|v| v.parse::<u64>().unwrap_or(0))
            .collect();
        if fields.len() < 6 {
            return (0, 0);
        }
        let total: u64 = fields.iter().take(8).copied().sum();
        let idle = fields[3].saturating_add(fields[4]);
        return (total, idle);
    }
    (0, 0)
}

#[derive(Default)]
struct MemInfo {
    mem_total_kb: u64,
    mem_available_kb: u64,
    mem_used_kb: u64,
    swap_total_kb: u64,
    swap_free_kb: u64,
    swap_used_kb: u64,
}

fn read_meminfo() -> MemInfo {
    let raw = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    parse_meminfo(&raw)
}

fn parse_meminfo(raw: &str) -> MemInfo {
    let mut out = MemInfo::default();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next().unwrap_or("");
        let val = parts
            .next()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        match key {
            "MemTotal:" => out.mem_total_kb = val,
            "MemAvailable:" => out.mem_available_kb = val,
            "SwapTotal:" => out.swap_total_kb = val,
            "SwapFree:" => out.swap_free_kb = val,
            _ => {}
        }
    }
    out.mem_used_kb = out.mem_total_kb.saturating_sub(out.mem_available_kb);
    out.swap_used_kb = out.swap_total_kb.saturating_sub(out.swap_free_kb);
    out
}

#[derive(Default)]
struct SwapStats {
    zram_size_kb: u64,
    zram_used_kb: u64,
}

fn read_swaps() -> SwapStats {
    let raw = fs::read_to_string("/proc/swaps").unwrap_or_default();
    parse_swaps(&raw)
}

fn parse_swaps(raw: &str) -> SwapStats {
    for line in raw.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        if cols[0] == "/dev/zram0" {
            return SwapStats {
                zram_size_kb: cols[2].parse::<u64>().unwrap_or(0),
                zram_used_kb: cols[3].parse::<u64>().unwrap_or(0),
            };
        }
    }
    SwapStats::default()
}

#[derive(Default)]
struct ZramMmStat {
    orig_data_bytes: u64,
    compr_data_bytes: u64,
    mem_used_total_bytes: u64,
}

fn read_zram_mm_stat() -> ZramMmStat {
    let raw = fs::read_to_string("/sys/block/zram0/mm_stat").unwrap_or_default();
    parse_zram_mm_stat(&raw)
}

fn parse_zram_mm_stat(raw: &str) -> ZramMmStat {
    let cols: Vec<&str> = raw.split_whitespace().collect();
    if cols.len() < 3 {
        return ZramMmStat::default();
    }
    ZramMmStat {
        orig_data_bytes: cols[0].parse::<u64>().unwrap_or(0),
        compr_data_bytes: cols[1].parse::<u64>().unwrap_or(0),
        mem_used_total_bytes: cols[2].parse::<u64>().unwrap_or(0),
    }
}

fn read_psi_avg10() -> (String, String) {
    let raw = fs::read_to_string("/proc/pressure/memory").unwrap_or_default();
    parse_psi_avg10(&raw)
}

fn parse_psi_avg10(raw: &str) -> (String, String) {
    let mut some = "0".to_string();
    let mut full = "0".to_string();
    for line in raw.lines() {
        if line.starts_with("some ") {
            if let Some(v) = extract_avg10(line) {
                some = v;
            }
        } else if line.starts_with("full ") {
            if let Some(v) = extract_avg10(line) {
                full = v;
            }
        }
    }
    (some, full)
}

fn extract_avg10(line: &str) -> Option<String> {
    for part in line.split_whitespace() {
        if let Some(v) = part.strip_prefix("avg10=") {
            return Some(v.to_string());
        }
    }
    None
}

#[derive(Default)]
struct VmCounters {
    pswpin: u64,
    pswpout: u64,
    pgscan_kswapd: u64,
    pgscan_direct: u64,
    pgsteal_kswapd: u64,
    pgsteal_direct: u64,
    allocstall_normal: u64,
    allocstall_movable: u64,
    oom_kill: u64,
}

fn read_vmstat_counters() -> VmCounters {
    let raw = fs::read_to_string("/proc/vmstat").unwrap_or_default();
    parse_vmstat_counters(&raw)
}

fn parse_vmstat_counters(raw: &str) -> VmCounters {
    let mut map: HashMap<&str, u64> = HashMap::new();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next().unwrap_or("");
        let val = parts
            .next()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        match key {
            "pswpin" | "pswpout" | "pgscan_kswapd" | "pgscan_direct" | "pgsteal_kswapd"
            | "pgsteal_direct" | "allocstall_normal" | "allocstall_movable" | "oom_kill" => {
                map.insert(key, val);
            }
            _ => {}
        }
    }
    VmCounters {
        pswpin: *map.get("pswpin").unwrap_or(&0),
        pswpout: *map.get("pswpout").unwrap_or(&0),
        pgscan_kswapd: *map.get("pgscan_kswapd").unwrap_or(&0),
        pgscan_direct: *map.get("pgscan_direct").unwrap_or(&0),
        pgsteal_kswapd: *map.get("pgsteal_kswapd").unwrap_or(&0),
        pgsteal_direct: *map.get("pgsteal_direct").unwrap_or(&0),
        allocstall_normal: *map.get("allocstall_normal").unwrap_or(&0),
        allocstall_movable: *map.get("allocstall_movable").unwrap_or(&0),
        oom_kill: *map.get("oom_kill").unwrap_or(&0),
    }
}

fn find_gpu_card() -> Option<PathBuf> {
    let root = Path::new("/sys/class/drm");
    let entries = fs::read_dir(root).ok()?;
    let mut cards: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("card"))
                .unwrap_or(false)
        })
        .collect();
    cards.sort();
    for card in cards {
        if card.join("device/mem_info_vram_total").exists() {
            return Some(card);
        }
    }
    None
}

#[derive(Default)]
struct GpuStats {
    gpu_vram_total: u64,
    gpu_vram_used: u64,
    gpu_gtt_total: u64,
    gpu_gtt_used: u64,
    gpu_busy_pct: String,
    vcn_busy_pct: String,
}

fn read_gpu_stats(card: Option<&PathBuf>) -> GpuStats {
    let Some(card) = card else {
        return GpuStats {
            gpu_busy_pct: "0".to_string(),
            vcn_busy_pct: "0".to_string(),
            ..GpuStats::default()
        };
    };

    GpuStats {
        gpu_vram_total: read_u64_file(&card.join("device/mem_info_vram_total")),
        gpu_vram_used: read_u64_file(&card.join("device/mem_info_vram_used")),
        gpu_gtt_total: read_u64_file(&card.join("device/mem_info_gtt_total")),
        gpu_gtt_used: read_u64_file(&card.join("device/mem_info_gtt_used")),
        gpu_busy_pct: read_string_file(&card.join("device/gpu_busy_percent"))
            .unwrap_or_else(|| "0".to_string()),
        vcn_busy_pct: read_string_file(&card.join("device/vcn_busy_percent"))
            .unwrap_or_else(|| "0".to_string()),
    }
}

#[derive(Default)]
struct ProcStats {
    chrome_rss_kb: f64,
    chrome_count: u64,
    lmstudio_rss_kb: f64,
    lmstudio_count: u64,
    llm_rss_kb: f64,
    llm_count: u64,
    studio_rss_kb: f64,
    studio_count: u64,
    emu_rss_kb: f64,
    emu_count: u64,
    gradle_rss_kb: f64,
    gradle_count: u64,
    java_rss_kb: f64,
    java_count: u64,
}

fn sample_proc_groups() -> ProcStats {
    let output = Command::new("ps")
        .args(["-eo", "comm=,rss=,args="])
        .output();
    let Ok(out) = output else {
        return ProcStats::default();
    };
    if !out.status.success() {
        return ProcStats::default();
    }

    let mut stats = ProcStats::default();
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let comm = it.next().unwrap_or("");
        let rss = it.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        let line_has = |needle: &str| line.contains(needle);

        if comm == "chrome" {
            stats.chrome_rss_kb += rss;
            stats.chrome_count += 1;
        }
        if comm == "lm-studio" {
            stats.lmstudio_rss_kb += rss;
            stats.lmstudio_count += 1;
        }
        if line_has("lmstudio")
            || line_has("ollama")
            || line_has("llama")
            || line_has("vllm")
            || line_has("text-generation")
            || line_has("kobold")
        {
            stats.llm_rss_kb += rss;
            stats.llm_count += 1;
        }
        if line_has("android-studio") || line_has("studio.sh") {
            stats.studio_rss_kb += rss;
            stats.studio_count += 1;
        }
        if line_has("qemu-system") || line_has("emulator") {
            stats.emu_rss_kb += rss;
            stats.emu_count += 1;
        }
        if line_has("gradle") || line_has("GradleDaemon") {
            stats.gradle_rss_kb += rss;
            stats.gradle_count += 1;
        }
        if comm == "java" {
            stats.java_rss_kb += rss;
            stats.java_count += 1;
        }
    }
    stats
}

fn read_u64_file(path: &Path) -> u64 {
    read_string_file(path)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

fn read_string_file(path: &Path) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn fmt_mb_from_kb(kb: u64) -> String {
    format!("{:.1}", kb as f64 / 1024.0)
}

fn fmt_mb_from_bytes(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

fn format_interval(interval: f64) -> String {
    if (interval.fract()).abs() < f64::EPSILON {
        format!("{}", interval as u64)
    } else {
        let mut s = format!("{:.6}", interval);
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.push('0');
        }
        s
    }
}

fn maybe_fix_owner(path: &Path, meta: &CollectMetadata) {
    if !is_effective_root() {
        return;
    }
    let (Some(uid), Some(gid)) = (meta.owner_uid, meta.owner_gid) else {
        return;
    };
    let _ = chown_path(path, uid, gid);
}

fn write_truncate_nofollow(path: &Path, content: &str) -> io::Result<()> {
    ensure_parent_not_symlink(path)?;
    reject_if_symlink(path)?;
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o644)
        .custom_flags(O_NOFOLLOW)
        .open(path)?;
    file.write_all(content.as_bytes())?;
    file.sync_data()?;
    Ok(())
}

fn open_append_nofollow(path: &Path, create: bool) -> io::Result<File> {
    ensure_parent_not_symlink(path)?;
    reject_if_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.append(true).write(true).custom_flags(O_NOFOLLOW);
    if create {
        opts.create(true).mode(0o644);
    }
    opts.open(path)
}

fn ensure_parent_not_symlink(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path has no parent: {}", path.display()),
        ));
    };
    let meta = fs::symlink_metadata(parent)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing symlink parent {}", parent.display()),
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("parent is not directory {}", parent.display()),
        ));
    }
    Ok(())
}

fn reject_if_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing symlink path {}", path.display()),
                ))
            } else {
                Ok(())
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_loadavg_works() {
        let (l1, l5, l15) = parse_loadavg("0.12 0.34 1.23 1/999 1234\n");
        assert_eq!(l1, "0.12");
        assert_eq!(l5, "0.34");
        assert_eq!(l15, "1.23");
    }

    #[test]
    fn parse_cpu_totals_works() {
        let raw = "cpu  10 20 30 40 50 60 70 80 90 100\ncpu0 1 2 3 4 5 6 7 8 9 10\n";
        let (total, idle) = parse_cpu_totals(raw);
        assert_eq!(total, 360);
        assert_eq!(idle, 90);
    }

    #[test]
    fn parse_meminfo_works() {
        let raw = "MemTotal:       2048 kB\nMemAvailable:   1024 kB\nSwapTotal:      512 kB\nSwapFree:       128 kB\n";
        let m = parse_meminfo(raw);
        assert_eq!(m.mem_total_kb, 2048);
        assert_eq!(m.mem_available_kb, 1024);
        assert_eq!(m.mem_used_kb, 1024);
        assert_eq!(m.swap_total_kb, 512);
        assert_eq!(m.swap_free_kb, 128);
        assert_eq!(m.swap_used_kb, 384);
    }

    #[test]
    fn parse_swaps_works() {
        let raw = "Filename\t\t\tType\t\tSize\tUsed\tPriority\n/dev/zram0                               partition\t1024\t128\t100\n";
        let s = parse_swaps(raw);
        assert_eq!(s.zram_size_kb, 1024);
        assert_eq!(s.zram_used_kb, 128);
    }

    #[test]
    fn parse_zram_mm_stat_works() {
        let z = parse_zram_mm_stat("1048576 524288 262144 0 0 0 0 0\n");
        assert_eq!(z.orig_data_bytes, 1_048_576);
        assert_eq!(z.compr_data_bytes, 524_288);
        assert_eq!(z.mem_used_total_bytes, 262_144);
    }

    #[test]
    fn parse_psi_avg10_works() {
        let raw = "some avg10=1.11 avg60=0.22 avg300=0.03 total=100\nfull avg10=2.22 avg60=0.33 avg300=0.04 total=200\n";
        let (some, full) = parse_psi_avg10(raw);
        assert_eq!(some, "1.11");
        assert_eq!(full, "2.22");
    }

    #[test]
    fn parse_vmstat_counters_works() {
        let raw = "pswpin 1\npswpout 2\npgscan_kswapd 3\npgscan_direct 4\npgsteal_kswapd 5\npgsteal_direct 6\nallocstall_normal 7\nallocstall_movable 8\noom_kill 9\n";
        let v = parse_vmstat_counters(raw);
        assert_eq!(v.pswpin, 1);
        assert_eq!(v.pswpout, 2);
        assert_eq!(v.pgscan_kswapd, 3);
        assert_eq!(v.pgscan_direct, 4);
        assert_eq!(v.pgsteal_kswapd, 5);
        assert_eq!(v.pgsteal_direct, 6);
        assert_eq!(v.allocstall_normal, 7);
        assert_eq!(v.allocstall_movable, 8);
        assert_eq!(v.oom_kill, 9);
    }

    #[test]
    fn parse_fixtures_from_files() {
        let loadavg = include_str!("../tests/fixtures/proc/loadavg.txt");
        let (l1, l5, l15) = parse_loadavg(loadavg);
        assert_eq!(l1, "0.05");
        assert_eq!(l5, "0.24");
        assert_eq!(l15, "1.01");

        let stat = include_str!("../tests/fixtures/proc/stat.txt");
        let (total, idle) = parse_cpu_totals(stat);
        assert_eq!(total, 22_637_015);
        assert_eq!(idle, 22_631_853);

        let meminfo = include_str!("../tests/fixtures/proc/meminfo.txt");
        let m = parse_meminfo(meminfo);
        assert_eq!(m.mem_total_kb, 16_384_256);
        assert_eq!(m.mem_available_kb, 8_234_567);
        assert_eq!(m.mem_used_kb, 8_149_689);
        assert_eq!(m.swap_total_kb, 2_097_148);
        assert_eq!(m.swap_free_kb, 1_097_148);
        assert_eq!(m.swap_used_kb, 1_000_000);

        let swaps = include_str!("../tests/fixtures/proc/swaps.txt");
        let s = parse_swaps(swaps);
        assert_eq!(s.zram_size_kb, 2_097_148);
        assert_eq!(s.zram_used_kb, 1_000_000);

        let psi = include_str!("../tests/fixtures/proc/pressure-memory.txt");
        let (some, full) = parse_psi_avg10(psi);
        assert_eq!(some, "0.72");
        assert_eq!(full, "0.54");

        let vmstat = include_str!("../tests/fixtures/proc/vmstat.txt");
        let v = parse_vmstat_counters(vmstat);
        assert_eq!(v.pswpin, 42);
        assert_eq!(v.pswpout, 84);
        assert_eq!(v.pgscan_kswapd, 500);
        assert_eq!(v.pgscan_direct, 50);
        assert_eq!(v.pgsteal_kswapd, 450);
        assert_eq!(v.pgsteal_direct, 40);
        assert_eq!(v.allocstall_normal, 7);
        assert_eq!(v.allocstall_movable, 9);
        assert_eq!(v.oom_kill, 1);

        let zram = include_str!("../tests/fixtures/sys/zram-mm_stat.txt");
        let z = parse_zram_mm_stat(zram);
        assert_eq!(z.orig_data_bytes, 4_380_428_288);
        assert_eq!(z.compr_data_bytes, 1_321_856_512);
        assert_eq!(z.mem_used_total_bytes, 1_366_542_336);
    }

    #[test]
    fn format_interval_trims_fraction_zeros() {
        assert_eq!(format_interval(2.0), "2");
        assert_eq!(format_interval(0.5), "0.5");
        assert_eq!(format_interval(1.25), "1.25");
    }
}
