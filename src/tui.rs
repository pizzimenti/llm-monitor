use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct TuiOptions {
    pub session_dir: PathBuf,
    pub lm_log: Option<PathBuf>,
    pub refresh_ms: u64,
    pub top_n: usize,
    pub once: bool,
}

#[derive(Clone, Debug, Default)]
struct MetricsSnapshot {
    timestamp: String,
    load1: String,
    load5: String,
    load15: String,
    cpu_util_pct: String,
    mem_available_mb: String,
    mem_used_mb: String,
    swap_used_mb: String,
    psi_some_avg10: String,
    psi_full_avg10: String,
    gpu_busy_pct: String,
    gpu_vram_used_mb: String,
    gpu_gtt_used_mb: String,
    lmstudio_rss_mb: String,
    llm_related_rss_mb: String,
    oom_kill: String,
}

#[derive(Clone, Debug)]
struct TuiSnapshot {
    metrics: MetricsSnapshot,
    top_processes: Vec<String>,
    lm_lines: Vec<String>,
}

pub fn run_tui(opts: &TuiOptions) -> io::Result<()> {
    let metrics_path = opts.session_dir.join("metrics.csv");
    if !metrics_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("metrics file not found: {}", metrics_path.display()),
        ));
    }
    if opts.refresh_ms == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--refresh-ms must be > 0",
        ));
    }
    if opts.top_n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--top-n must be > 0",
        ));
    }

    if opts.once {
        return run_ratatui_once(opts, &metrics_path);
    }

    run_ratatui_interactive(opts, &metrics_path)
}

fn run_ratatui_once(opts: &TuiOptions, metrics_path: &Path) -> io::Result<()> {
    let stdout = io::stdout();
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let snapshot = build_snapshot(opts, metrics_path);
    terminal.draw(|frame| draw_ui(frame, opts, &snapshot))?;
    terminal.show_cursor()?;
    Ok(())
}

fn run_ratatui_interactive(opts: &TuiOptions, metrics_path: &Path) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut result = Ok(());
    loop {
        let snapshot = build_snapshot(opts, metrics_path);
        if let Err(e) = terminal.draw(|frame| draw_ui(frame, opts, &snapshot)) {
            result = Err(e);
            break;
        }

        match event::poll(Duration::from_millis(opts.refresh_ms)) {
            Ok(true) => match event::read() {
                Ok(Event::Key(key)) => {
                    let quit = key.code == KeyCode::Char('q')
                        || key.code == KeyCode::Esc
                        || (key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL));
                    if quit {
                        break;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    result = Err(e);
                    break;
                }
            },
            Ok(false) => {}
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    result
}

fn draw_ui(frame: &mut Frame<'_>, opts: &TuiOptions, snapshot: &TuiSnapshot) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let meta = vec![
        Line::from(vec![
            Span::styled("Session: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(opts.session_dir.display().to_string()),
        ]),
        Line::from(vec![
            Span::styled("Timestamp: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(snapshot.metrics.timestamp.clone()),
        ]),
        Line::from(format!(
            "Load: {}/{}/{}   CPU: {}%",
            snapshot.metrics.load1,
            snapshot.metrics.load5,
            snapshot.metrics.load15,
            snapshot.metrics.cpu_util_pct
        )),
        Line::from(format!(
            "Mem avail/used: {} / {} MB   Swap used: {} MB",
            snapshot.metrics.mem_available_mb,
            snapshot.metrics.mem_used_mb,
            snapshot.metrics.swap_used_mb
        )),
        Line::from(format!(
            "PSI some/full: {} / {}   OOM kill: {}",
            snapshot.metrics.psi_some_avg10,
            snapshot.metrics.psi_full_avg10,
            snapshot.metrics.oom_kill
        )),
        Line::from(format!(
            "GPU busy: {}%   VRAM used: {} MB   GTT used: {} MB",
            snapshot.metrics.gpu_busy_pct,
            snapshot.metrics.gpu_vram_used_mb,
            snapshot.metrics.gpu_gtt_used_mb
        )),
        Line::from(format!(
            "LMStudio RSS: {} MB   LLM-related RSS: {} MB",
            snapshot.metrics.lmstudio_rss_mb, snapshot.metrics.llm_related_rss_mb
        )),
    ];
    let header = Paragraph::new(meta).block(
        Block::default()
            .title("llm-monitor")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    frame.render_widget(header, chunks[0]);

    let body_chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(chunks[1]);

    let top_text = if snapshot.top_processes.is_empty() {
        vec![Line::from("(no process samples)")]
    } else {
        snapshot
            .top_processes
            .iter()
            .map(|l| Line::from(l.as_str()))
            .collect::<Vec<_>>()
    };
    let top_panel = Paragraph::new(top_text)
        .block(
            Block::default()
                .title("Top Processes")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(top_panel, body_chunks[0]);

    let lm_text = if snapshot.lm_lines.is_empty() {
        vec![Line::from("(no LM logs)")]
    } else {
        snapshot
            .lm_lines
            .iter()
            .map(|l| Line::from(l.as_str()))
            .collect::<Vec<_>>()
    };
    let lm_panel = Paragraph::new(lm_text)
        .block(
            Block::default()
                .title("LM Studio Logs")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Green)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(lm_panel, body_chunks[1]);

    let footer =
        Paragraph::new("q / Esc / Ctrl+C to quit").style(Style::default().fg(Color::DarkGray));
    frame.render_widget(footer, chunks[2]);
}

fn build_snapshot(opts: &TuiOptions, metrics_path: &Path) -> TuiSnapshot {
    let metrics = read_latest_metrics(metrics_path).unwrap_or_else(|e| MetricsSnapshot {
        timestamp: "n/a".to_string(),
        cpu_util_pct: format!("error: {}", e),
        ..MetricsSnapshot::default()
    });

    let top_processes = sample_top_processes(opts.top_n);

    let lm_lines = match &opts.lm_log {
        Some(path) => {
            tail_lines(path, 20).unwrap_or_else(|e| vec![format!("log read error: {}", e)])
        }
        None => vec!["(no --lm-log supplied)".to_string()],
    };

    TuiSnapshot {
        metrics,
        top_processes,
        lm_lines,
    }
}

fn read_latest_metrics(path: &Path) -> io::Result<MetricsSnapshot> {
    let text = fs::read_to_string(path)?;
    parse_latest_metrics(&text).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("could not parse metrics rows from {}", path.display()),
        )
    })
}

fn parse_latest_metrics(text: &str) -> Option<MetricsSnapshot> {
    let mut lines = text.lines();
    let header = lines.next()?.trim();
    if header.is_empty() {
        return None;
    }
    let cols: Vec<&str> = header.split(',').collect();
    let mut idx = HashMap::new();
    for (i, col) in cols.iter().enumerate() {
        idx.insert((*col).to_string(), i);
    }

    let mut last_values: Option<Vec<&str>> = None;
    for line in lines {
        let line = line.trim();
        if line.is_empty() || line == header {
            continue;
        }
        if line.starts_with("timestamp,") {
            continue;
        }
        let values: Vec<&str> = line.split(',').collect();
        last_values = Some(values);
    }

    let values = last_values?;
    Some(MetricsSnapshot {
        timestamp: pick(&values, &idx, "timestamp"),
        load1: pick(&values, &idx, "load1"),
        load5: pick(&values, &idx, "load5"),
        load15: pick(&values, &idx, "load15"),
        cpu_util_pct: pick(&values, &idx, "cpu_util_pct"),
        mem_available_mb: pick(&values, &idx, "mem_available_mb"),
        mem_used_mb: pick(&values, &idx, "mem_used_mb"),
        swap_used_mb: pick(&values, &idx, "swap_used_mb"),
        psi_some_avg10: pick(&values, &idx, "psi_some_avg10"),
        psi_full_avg10: pick(&values, &idx, "psi_full_avg10"),
        gpu_busy_pct: pick(&values, &idx, "gpu_busy_pct"),
        gpu_vram_used_mb: pick(&values, &idx, "gpu_vram_used_mb"),
        gpu_gtt_used_mb: pick(&values, &idx, "gpu_gtt_used_mb"),
        lmstudio_rss_mb: pick(&values, &idx, "lmstudio_rss_mb"),
        llm_related_rss_mb: pick(&values, &idx, "llm_related_rss_mb"),
        oom_kill: pick(&values, &idx, "oom_kill"),
    })
}

fn pick(values: &[&str], idx: &HashMap<String, usize>, key: &str) -> String {
    let Some(i) = idx.get(key).copied() else {
        return "n/a".to_string();
    };
    values.get(i).copied().unwrap_or("n/a").to_string()
}

fn sample_top_processes(top_n: usize) -> Vec<String> {
    let out = Command::new("ps")
        .args(["-eo", "pid,comm,rss,%cpu,%mem,args", "--sort=-rss"])
        .output();
    match out {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            text.lines()
                .skip(1)
                .take(top_n)
                .map(process_line_to_tui)
                .collect()
        }
        Ok(output) => vec![format!("ps failed with status {}", output.status)],
        Err(e) => vec![format!("ps read error: {}", e)],
    }
}

fn process_line_to_tui(line: &str) -> String {
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 6 {
        return line.to_string();
    }
    let pid = cols[0];
    let comm = cols[1];
    let rss_mib = cols[2].parse::<f64>().unwrap_or(0.0) / 1024.0;
    let cpu = cols[3];
    let mem = cols[4];
    let cmd = cols[5..].join(" ");
    format!(
        "{} {} {:.1}MiB {}%cpu {}%mem {}",
        pid, comm, rss_mib, cpu, mem, cmd
    )
}

fn tail_lines(path: &Path, max_lines: usize) -> io::Result<Vec<String>> {
    let f = fs::File::open(path)?;
    let reader = io::BufReader::new(f);
    let mut ring = VecDeque::with_capacity(max_lines);
    for line in reader.lines() {
        let line = line?;
        if ring.len() == max_lines {
            ring.pop_front();
        }
        ring.push_back(line);
    }
    Ok(ring.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::parse_latest_metrics;

    #[test]
    fn parse_latest_metrics_uses_last_data_row() {
        let text = "timestamp,cpu_util_pct,mem_available_mb,swap_used_mb,psi_some_avg10,psi_full_avg10,gpu_busy_pct,lmstudio_rss_mb,llm_related_rss_mb,oom_kill,load1,load5,load15,mem_used_mb,gpu_vram_used_mb,gpu_gtt_used_mb\n\
timestamp,cpu_util_pct,mem_available_mb,swap_used_mb,psi_some_avg10,psi_full_avg10,gpu_busy_pct,lmstudio_rss_mb,llm_related_rss_mb,oom_kill,load1,load5,load15,mem_used_mb,gpu_vram_used_mb,gpu_gtt_used_mb\n\
2026-02-27T00:00:01+00:00,1.0,2000,3000,0.01,0.01,5,100,90,0,0.1,0.2,0.3,12000,200,900\n\
2026-02-27T00:00:02+00:00,2.0,2100,3100,0.02,0.02,6,110,95,1,0.4,0.5,0.6,11900,210,910\n";
        let m = parse_latest_metrics(text).expect("metrics parse");
        assert_eq!(m.timestamp, "2026-02-27T00:00:02+00:00");
        assert_eq!(m.cpu_util_pct, "2.0");
        assert_eq!(m.mem_available_mb, "2100");
        assert_eq!(m.oom_kill, "1");
    }
}
