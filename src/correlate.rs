use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
pub struct CorrelateOptions {
    pub session_dir: PathBuf,
    pub lm_log: PathBuf,
    pub window_sec: i64,
    pub limit: usize,
}

#[derive(Clone, Debug)]
struct HwSample {
    epoch: i64,
    ts: String,
    summary: String,
}

#[derive(Clone, Debug)]
struct LmEvent {
    epoch: i64,
    ts: String,
    msg: String,
}

pub fn run_correlate(opts: &CorrelateOptions) -> io::Result<()> {
    let metrics_path = opts.session_dir.join("metrics.csv");
    let hw = read_hw_samples(&metrics_path)?;
    let lm = read_lm_events(&opts.lm_log)?;

    if hw.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("no hardware samples parsed from {}", metrics_path.display()),
        ));
    }
    if lm.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "no timestamped LM events parsed from {}",
                opts.lm_log.display()
            ),
        ));
    }

    println!("timestamp | lmstudio | hardware");
    println!("---");

    let mut printed = 0_usize;
    for event in lm.iter() {
        if printed >= opts.limit {
            break;
        }
        if let Some(sample) = nearest_within_window(&hw, event.epoch, opts.window_sec) {
            println!(
                "{} | {} | {} [{}]",
                event.ts, event.msg, sample.summary, sample.ts
            );
            printed += 1;
        }
    }

    if printed == 0 {
        println!(
            "no LM events had a hardware sample within +/-{}s window",
            opts.window_sec
        );
    }
    Ok(())
}

fn read_hw_samples(path: &Path) -> io::Result<Vec<HwSample>> {
    let text = fs::read_to_string(path)?;
    let mut lines = text.lines();
    let Some(header) = lines.next() else {
        return Ok(Vec::new());
    };
    let cols: Vec<&str> = header.split(',').collect();

    let idx = |name: &str| cols.iter().position(|c| *c == name);
    let ts_idx = idx("timestamp").unwrap_or(0);
    let cpu_idx = idx("cpu_util_pct").unwrap_or(5);
    let mem_used_idx = idx("mem_used_mb").unwrap_or(8);
    let psi_some_idx = idx("psi_some_avg10").unwrap_or(17);
    let gpu_busy_idx = idx("gpu_busy_pct").unwrap_or(32);
    let lmstudio_rss_idx = idx("lmstudio_rss_mb").unwrap_or(36);
    let llm_rss_idx = idx("llm_related_rss_mb").unwrap_or(38);

    let mut cache = HashMap::new();
    let mut out = Vec::new();
    for line in lines {
        let row: Vec<&str> = line.split(',').collect();
        if row.len() <= ts_idx {
            continue;
        }
        let ts = row[ts_idx].trim().to_string();
        if let Some(epoch) = to_epoch_cached(&ts, &mut cache) {
            let cpu = row.get(cpu_idx).copied().unwrap_or("0");
            let mem_used = row.get(mem_used_idx).copied().unwrap_or("0");
            let psi = row.get(psi_some_idx).copied().unwrap_or("0");
            let gpu = row.get(gpu_busy_idx).copied().unwrap_or("0");
            let lm_rss = row.get(lmstudio_rss_idx).copied().unwrap_or("0");
            let llm_rss = row.get(llm_rss_idx).copied().unwrap_or("0");
            out.push(HwSample {
                epoch,
                ts,
                summary: format!(
                    "cpu={}%, mem_used={}MB, psi_some10={}, gpu_busy={}%, lmstudio_rss={}MB, llm_rss={}MB",
                    cpu, mem_used, psi, gpu, lm_rss, llm_rss
                ),
            });
        }
    }
    out.sort_by(|a, b| a.epoch.cmp(&b.epoch));
    Ok(out)
}

fn read_lm_events(path: &Path) -> io::Result<Vec<LmEvent>> {
    let f = fs::File::open(path)?;
    let reader = io::BufReader::new(f);
    let mut cache = HashMap::new();
    let mut out = Vec::new();

    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((ts, epoch)) = extract_ts_epoch(trimmed, &mut cache) {
            out.push(LmEvent {
                epoch,
                ts,
                msg: truncate(trimmed, 140),
            });
        }
    }

    out.sort_by(|a, b| a.epoch.cmp(&b.epoch));
    Ok(out)
}

fn extract_ts_epoch(line: &str, cache: &mut HashMap<String, Option<i64>>) -> Option<(String, i64)> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut candidates = Vec::new();

    if !tokens.is_empty() {
        candidates.push(tokens[0].to_string());
    }
    if tokens.len() >= 2 {
        candidates.push(format!("{} {}", tokens[0], tokens[1]));
    }
    if tokens.len() >= 3 {
        candidates.push(format!("{} {} {}", tokens[0], tokens[1], tokens[2]));
    }

    for cand in candidates {
        if let Some(epoch) = to_epoch_cached(&cand, cache) {
            return Some((cand, epoch));
        }
    }
    None
}

fn to_epoch_cached(ts: &str, cache: &mut HashMap<String, Option<i64>>) -> Option<i64> {
    if let Some(v) = cache.get(ts) {
        return *v;
    }

    let out = Command::new("date").args(["-d", ts, "+%s"]).output();
    let parsed = match out {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            s.parse::<i64>().ok()
        }
        _ => None,
    };
    cache.insert(ts.to_string(), parsed);
    parsed
}

fn nearest_within_window(samples: &[HwSample], target: i64, window_sec: i64) -> Option<&HwSample> {
    if samples.is_empty() {
        return None;
    }
    let idx = match samples.binary_search_by(|s| {
        if s.epoch < target {
            Ordering::Less
        } else if s.epoch > target {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }) {
        Ok(i) => i,
        Err(i) => i,
    };

    let mut candidates = Vec::with_capacity(3);
    if idx > 0 {
        candidates.push(idx - 1);
    }
    if idx < samples.len() {
        candidates.push(idx);
    }
    if idx + 1 < samples.len() {
        candidates.push(idx + 1);
    }

    let mut best: Option<&HwSample> = None;
    let mut best_diff = i64::MAX;
    for cand_idx in candidates {
        let s = &samples[cand_idx];
        let diff = (s.epoch - target).abs();
        if diff < best_diff {
            best = Some(s);
            best_diff = diff;
        }
    }
    if best_diff <= window_sec { best } else { None }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut out = s.chars().take(max).collect::<String>();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::{HwSample, nearest_within_window, truncate};

    #[test]
    fn nearest_sample_respects_window() {
        let samples = vec![
            HwSample {
                epoch: 10,
                ts: "t1".to_string(),
                summary: "a".to_string(),
            },
            HwSample {
                epoch: 20,
                ts: "t2".to_string(),
                summary: "b".to_string(),
            },
            HwSample {
                epoch: 30,
                ts: "t3".to_string(),
                summary: "c".to_string(),
            },
        ];

        let nearest = nearest_within_window(&samples, 22, 3).expect("nearest");
        assert_eq!(nearest.epoch, 20);
        assert!(nearest_within_window(&samples, 22, 1).is_none());
        assert_eq!(
            nearest_within_window(&samples, 999, 1000)
                .expect("nearest beyond range")
                .epoch,
            30
        );
    }

    #[test]
    fn truncate_appends_ellipsis() {
        assert_eq!(truncate("abcdef", 3), "abc...");
        assert_eq!(truncate("abc", 3), "abc");
    }
}
