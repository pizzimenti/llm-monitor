use crate::modes::RequireMetrics;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessState {
    Available,
    PermissionDenied,
    NotSupported,
    Error,
}

impl AccessState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::PermissionDenied => "permission_denied",
            Self::NotSupported => "not_supported",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProbeItem {
    pub metric: &'static str,
    pub source: String,
    pub state: AccessState,
    pub required: bool,
    pub details: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ProbeReport {
    pub items: Vec<ProbeItem>,
    pub satisfies_requirements: bool,
    pub blocked_required_count: usize,
    pub blocked_required_permission_denied: usize,
    pub blocked_required_not_supported: usize,
}

impl ProbeReport {
    pub fn summary(&self) -> String {
        if self.satisfies_requirements {
            "ok".to_string()
        } else {
            format!(
                "blocked_required={} permission_denied={} not_supported={}",
                self.blocked_required_count,
                self.blocked_required_permission_denied,
                self.blocked_required_not_supported
            )
        }
    }

    pub fn has_required_not_supported(&self) -> bool {
        self.blocked_required_not_supported > 0
    }
}

pub fn run_probe(require: RequireMetrics) -> ProbeReport {
    let core_required = matches!(require, RequireMetrics::Core | RequireMetrics::Full);
    let gpu_required = matches!(require, RequireMetrics::Gpu | RequireMetrics::Full);

    let mut items = vec![
        probe_file("proc_uptime", "/proc/uptime", core_required),
        probe_file("proc_loadavg", "/proc/loadavg", core_required),
        probe_file("proc_meminfo", "/proc/meminfo", core_required),
        probe_file("proc_stat", "/proc/stat", core_required),
        probe_file("proc_swaps", "/proc/swaps", core_required),
        probe_file("proc_vmstat", "/proc/vmstat", core_required),
        probe_file(
            "proc_pressure_memory",
            "/proc/pressure/memory",
            core_required,
        ),
        // Optional: many systems may not have zram configured.
        probe_file("zram_mm_stat", "/sys/block/zram0/mm_stat", false),
        probe_ps(core_required),
    ];

    let gpu_items = probe_gpu(gpu_required);
    items.extend(gpu_items);

    apply_env_overrides(&mut items);
    finalize_report(items)
}

fn finalize_report(items: Vec<ProbeItem>) -> ProbeReport {
    let mut blocked_required_count = 0_usize;
    let mut blocked_required_permission_denied = 0_usize;
    let mut blocked_required_not_supported = 0_usize;
    for item in &items {
        if !item.required || item.state == AccessState::Available {
            continue;
        }
        blocked_required_count += 1;
        match item.state {
            AccessState::PermissionDenied => blocked_required_permission_denied += 1,
            AccessState::NotSupported => blocked_required_not_supported += 1,
            AccessState::Error => {}
            AccessState::Available => {}
        }
    }

    ProbeReport {
        items,
        satisfies_requirements: blocked_required_count == 0,
        blocked_required_count,
        blocked_required_permission_denied,
        blocked_required_not_supported,
    }
}

fn probe_gpu(required: bool) -> Vec<ProbeItem> {
    let mut out = Vec::new();
    match find_gpu_card() {
        Ok(Some(card)) => {
            out.push(ProbeItem {
                metric: "gpu_card",
                source: card.display().to_string(),
                state: AccessState::Available,
                required,
                details: None,
            });
            let files = [
                ("gpu_vram_total", "device/mem_info_vram_total"),
                ("gpu_vram_used", "device/mem_info_vram_used"),
                ("gpu_gtt_total", "device/mem_info_gtt_total"),
                ("gpu_gtt_used", "device/mem_info_gtt_used"),
                ("gpu_busy_pct", "device/gpu_busy_percent"),
                ("vcn_busy_pct", "device/vcn_busy_percent"),
            ];
            for (metric, rel) in files {
                let p = card.join(rel);
                out.push(probe_path(metric, &p, required));
            }
        }
        Ok(None) => {
            out.push(ProbeItem {
                metric: "gpu_card",
                source: "/sys/class/drm/card*".to_string(),
                state: AccessState::NotSupported,
                required,
                details: Some("no DRM card with mem_info_vram_total found".to_string()),
            });
        }
        Err(e) => {
            out.push(ProbeItem {
                metric: "gpu_card",
                source: "/sys/class/drm".to_string(),
                state: map_io_error_to_state(&e),
                required,
                details: Some(e.to_string()),
            });
        }
    }
    out
}

fn find_gpu_card() -> Result<Option<PathBuf>, std::io::Error> {
    let root = Path::new("/sys/class/drm");
    let entries = fs::read_dir(root)?;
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
            return Ok(Some(card));
        }
    }
    Ok(None)
}

fn probe_ps(required: bool) -> ProbeItem {
    let output = Command::new("ps").args(["-eo", "pid"]).output();
    match output {
        Ok(out) if out.status.success() => ProbeItem {
            metric: "process_table",
            source: "ps -eo pid".to_string(),
            state: AccessState::Available,
            required,
            details: None,
        },
        Ok(out) => ProbeItem {
            metric: "process_table",
            source: "ps -eo pid".to_string(),
            state: AccessState::Error,
            required,
            details: Some(format!("ps exit status {}", out.status)),
        },
        Err(e) => ProbeItem {
            metric: "process_table",
            source: "ps -eo pid".to_string(),
            state: map_io_error_to_state(&e),
            required,
            details: Some(e.to_string()),
        },
    }
}

fn probe_file(metric: &'static str, path: &str, required: bool) -> ProbeItem {
    probe_path(metric, Path::new(path), required)
}

fn probe_path(metric: &'static str, path: &Path, required: bool) -> ProbeItem {
    match fs::read_to_string(path) {
        Ok(_) => ProbeItem {
            metric,
            source: path.display().to_string(),
            state: AccessState::Available,
            required,
            details: None,
        },
        Err(e) => ProbeItem {
            metric,
            source: path.display().to_string(),
            state: map_io_error_to_state(&e),
            required,
            details: Some(e.to_string()),
        },
    }
}

fn map_io_error_to_state(err: &std::io::Error) -> AccessState {
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => AccessState::PermissionDenied,
        std::io::ErrorKind::NotFound => AccessState::NotSupported,
        _ => AccessState::Error,
    }
}

fn apply_env_overrides(items: &mut [ProbeItem]) {
    match env::var("LLM_MONITOR_ENABLE_TEST_OVERRIDES") {
        Ok(v) if v == "1" => {}
        _ => return,
    }

    let Ok(raw) = env::var("LLM_MONITOR_PROBE_OVERRIDE") else {
        return;
    };

    for rule in raw.split(',') {
        let mut parts = rule.splitn(2, ':');
        let metric = parts.next().unwrap_or("").trim();
        let state_str = parts.next().unwrap_or("").trim();
        if metric.is_empty() || state_str.is_empty() {
            continue;
        }
        let Some(state) = parse_state(state_str) else {
            continue;
        };
        for item in items.iter_mut().filter(|i| i.metric == metric) {
            item.state = state.clone();
            item.details = Some(format!("overridden by LLM_MONITOR_PROBE_OVERRIDE={}", rule));
        }
    }
}

fn parse_state(value: &str) -> Option<AccessState> {
    match value {
        "available" => Some(AccessState::Available),
        "permission_denied" => Some(AccessState::PermissionDenied),
        "not_supported" => Some(AccessState::NotSupported),
        "error" => Some(AccessState::Error),
        _ => None,
    }
}
