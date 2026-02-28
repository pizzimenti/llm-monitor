use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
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
use std::time::{Duration, Instant};

const INTERVAL_CHOICES: &[f64] = &[0.5, 1.0, 2.0, 5.0];
const TOP_EVERY_CHOICES: &[u64] = &[1, 2, 5, 15, 30];
const MODE_CHOICES: &[&str] = &["user", "auto", "privileged"];
const REQUIRE_CHOICES: &[&str] = &["core", "gpu", "full"];
const ESCALATE_CHOICES: &[&str] = &["none", "sudo", "systemd"];

#[derive(Clone, Debug)]
pub struct TuiOptions {
    pub project_root: PathBuf,
    pub log_root: PathBuf,
    pub state_root: PathBuf,
    pub initial_session_dir: Option<PathBuf>,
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

#[derive(Clone, Debug, Default)]
struct StatusInfo {
    running: bool,
    pid: Option<String>,
    session_dir: Option<PathBuf>,
    last_session: Option<PathBuf>,
    stale_pid: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Home,
    Start,
    Sessions,
}

impl View {
    fn as_str(self) -> &'static str {
        match self {
            View::Home => "home",
            View::Start => "start",
            View::Sessions => "sessions",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct StartFormState {
    field_idx: usize,
    interval_idx: usize,
    top_every_idx: usize,
    mode_idx: usize,
    require_idx: usize,
    escalate_idx: usize,
}

impl Default for StartFormState {
    fn default() -> Self {
        Self {
            field_idx: 0,
            interval_idx: 2,  // 2.0s
            top_every_idx: 3, // 15
            mode_idx: 1,      // auto
            require_idx: 0,   // core
            escalate_idx: 0,  // none
        }
    }
}

impl StartFormState {
    fn interval(self) -> f64 {
        INTERVAL_CHOICES[self.interval_idx]
    }
    fn top_every(self) -> u64 {
        TOP_EVERY_CHOICES[self.top_every_idx]
    }
    fn mode(self) -> &'static str {
        MODE_CHOICES[self.mode_idx]
    }
    fn require(self) -> &'static str {
        REQUIRE_CHOICES[self.require_idx]
    }
    fn escalate(self) -> &'static str {
        ESCALATE_CHOICES[self.escalate_idx]
    }
}

#[derive(Clone, Debug, Default)]
struct SnapshotData {
    metrics: Option<MetricsSnapshot>,
    metrics_error: Option<String>,
    top_processes: Vec<String>,
    lm_lines: Vec<String>,
}

#[derive(Clone, Debug)]
struct AppState {
    view: View,
    status: StatusInfo,
    sessions: Vec<PathBuf>,
    session_cursor: usize,
    selected_session: Option<PathBuf>,
    snapshot: SnapshotData,
    form: StartFormState,
    message: String,
    last_refresh: Instant,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            view: View::Home,
            status: StatusInfo::default(),
            sessions: Vec::new(),
            session_cursor: 0,
            selected_session: None,
            snapshot: SnapshotData::default(),
            form: StartFormState::default(),
            message: "ready".to_string(),
            last_refresh: Instant::now(),
        }
    }
}

#[derive(Clone, Debug)]
struct CommandResult {
    success: bool,
    stdout: String,
    stderr: String,
}

pub fn run_tui(opts: &TuiOptions) -> io::Result<()> {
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

    let mut state = AppState {
        selected_session: opts.initial_session_dir.clone(),
        ..AppState::default()
    };
    refresh_state(opts, &mut state);

    if opts.once {
        return run_ratatui_once(opts, &state);
    }
    run_ratatui_interactive(opts, state)
}

fn run_ratatui_once(opts: &TuiOptions, state: &AppState) -> io::Result<()> {
    let stdout = io::stdout();
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_ui(frame, opts, state))?;
    terminal.show_cursor()?;
    Ok(())
}

fn run_ratatui_interactive(opts: &TuiOptions, mut state: AppState) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut result = Ok(());
    loop {
        if let Err(e) = terminal.draw(|frame| draw_ui(frame, opts, &state)) {
            result = Err(e);
            break;
        }

        match event::poll(Duration::from_millis(opts.refresh_ms)) {
            Ok(true) => match event::read() {
                Ok(Event::Key(key)) => {
                    if handle_key(opts, &mut state, key) {
                        break;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    result = Err(e);
                    break;
                }
            },
            Ok(false) => {
                refresh_state(opts, &mut state);
            }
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

fn handle_key(opts: &TuiOptions, state: &mut AppState, key: KeyEvent) -> bool {
    let quit = key.code == KeyCode::Char('q')
        || key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL));
    if quit {
        return true;
    }

    // View-specific navigation first.
    match state.view {
        View::Sessions => match key.code {
            KeyCode::Up => move_session_cursor(state, -1),
            KeyCode::Down => move_session_cursor(state, 1),
            KeyCode::Enter => select_session_from_cursor(state),
            _ => {}
        },
        View::Start => match key.code {
            KeyCode::Up => move_form_field(state, -1),
            KeyCode::Down => move_form_field(state, 1),
            KeyCode::Left => adjust_form_value(state, -1),
            KeyCode::Right => adjust_form_value(state, 1),
            KeyCode::Enter => start_capture(opts, state),
            _ => {}
        },
        View::Home => {}
    }

    // Global keys.
    match key.code {
        KeyCode::Char('h') => state.view = View::Home,
        KeyCode::Char('l') => state.view = View::Sessions,
        KeyCode::Char('n') => state.view = View::Start,
        KeyCode::Char('r') => refresh_state(opts, state),
        KeyCode::Char('x') => stop_capture(opts, state),
        KeyCode::Char('p') => run_probe_command(opts, state),
        KeyCode::Char('s') => start_capture(opts, state),
        _ => {}
    }

    false
}

fn refresh_state(opts: &TuiOptions, state: &mut AppState) {
    state.status = query_status(opts).unwrap_or_else(|e| {
        state.message = format!("status error: {}", e);
        StatusInfo::default()
    });
    state.sessions = list_sessions(&opts.log_root);
    if state.session_cursor >= state.sessions.len() && !state.sessions.is_empty() {
        state.session_cursor = state.sessions.len() - 1;
    }

    if state.selected_session.is_none() {
        state.selected_session = state
            .status
            .session_dir
            .clone()
            .or_else(|| state.status.last_session.clone())
            .or_else(|| state.sessions.first().cloned());
    }
    if let Some(selected) = &state.selected_session
        && !selected.exists()
    {
        state.selected_session = state
            .status
            .session_dir
            .clone()
            .or_else(|| state.sessions.first().cloned());
    }

    state.snapshot = build_snapshot(opts, state.selected_session.as_deref(), opts.top_n);
    state.last_refresh = Instant::now();
}

fn build_snapshot(
    opts: &TuiOptions,
    selected_session: Option<&Path>,
    top_n: usize,
) -> SnapshotData {
    let mut data = SnapshotData::default();
    data.top_processes = sample_top_processes(top_n);

    if let Some(session_dir) = selected_session {
        let metrics_path = session_dir.join("metrics.csv");
        match read_latest_metrics(&metrics_path) {
            Ok(m) => data.metrics = Some(m),
            Err(e) => data.metrics_error = Some(format!("{}: {}", metrics_path.display(), e)),
        }
    } else {
        data.metrics_error = Some("no session selected".to_string());
    }

    data.lm_lines = if let Some(path) = &opts.lm_log {
        tail_lines(path, 20).unwrap_or_else(|e| vec![format!("LM log read error: {}", e)])
    } else if let Some(session_dir) = selected_session {
        let collector = session_dir.join("collector.out");
        if collector.exists() {
            tail_lines(&collector, 20)
                .unwrap_or_else(|e| vec![format!("collector log error: {}", e)])
        } else {
            vec!["(no --lm-log supplied; showing session collector logs when present)".to_string()]
        }
    } else {
        vec!["(no --lm-log supplied)".to_string()]
    };

    data
}

fn draw_ui(frame: &mut Frame<'_>, _opts: &TuiOptions, state: &AppState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(frame.area());

    let status_text = if state.status.running {
        format!(
            "running pid={}",
            state.status.pid.clone().unwrap_or_else(|| "?".to_string())
        )
    } else {
        "stopped".to_string()
    };
    let header_lines = vec![
        Line::from(vec![
            Span::styled(
                "llm-monitor ",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("[{}]", state.view.as_str()),
                Style::default().fg(Color::Yellow),
            ),
            Span::raw("  "),
            Span::styled("status=", Style::default().fg(Color::Cyan)),
            Span::raw(status_text),
        ]),
        Line::from(format!(
            "selected_session={}",
            state
                .selected_session
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(none)".to_string())
        )),
    ];
    let header = Paragraph::new(header_lines).block(
        Block::default()
            .borders(Borders::ALL)
            .title("Control")
            .border_style(Style::default().fg(Color::Cyan)),
    );
    frame.render_widget(header, chunks[0]);

    match state.view {
        View::Home => draw_home(frame, chunks[1], state),
        View::Start => draw_start_form(frame, chunks[1], state),
        View::Sessions => draw_sessions(frame, chunks[1], state),
    }

    let footer_text = "h=home l=sessions n=start-form s=start x=stop p=probe r=refresh q=quit";
    let footer_lines = vec![
        Line::from(footer_text),
        Line::from(format!("message={}", state.message)),
    ];
    let footer = Paragraph::new(footer_lines)
        .style(Style::default().fg(Color::DarkGray))
        .wrap(Wrap { trim: false });
    frame.render_widget(footer, chunks[2]);
}

fn draw_home(frame: &mut Frame<'_>, area: ratatui::layout::Rect, state: &AppState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let left_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(9), Constraint::Min(8)])
        .split(cols[0]);
    let right_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(7), Constraint::Min(8)])
        .split(cols[1]);

    let metrics_lines = metrics_lines(state);
    let metrics = Paragraph::new(metrics_lines).block(
        Block::default()
            .title("Metrics")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Magenta)),
    );
    frame.render_widget(metrics, left_rows[0]);

    let top_lines = if state.snapshot.top_processes.is_empty() {
        vec![Line::from("(no process samples)")]
    } else {
        state
            .snapshot
            .top_processes
            .iter()
            .map(|l| Line::from(l.as_str()))
            .collect::<Vec<_>>()
    };
    let top = Paragraph::new(top_lines)
        .block(
            Block::default()
                .title("Top Processes")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(top, left_rows[1]);

    let session_lines = vec![
        Line::from(format!(
            "current={}",
            state
                .status
                .session_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(none)".to_string())
        )),
        Line::from(format!(
            "last={}",
            state
                .status
                .last_session
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(none)".to_string())
        )),
        Line::from(format!(
            "stale_pid={}",
            state
                .status
                .stale_pid
                .clone()
                .unwrap_or_else(|| "(none)".to_string())
        )),
        Line::from(format!("sessions={}", state.sessions.len())),
    ];
    let status_panel = Paragraph::new(session_lines).block(
        Block::default()
            .title("Session Status")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Blue)),
    );
    frame.render_widget(status_panel, right_rows[0]);

    let log_lines = if state.snapshot.lm_lines.is_empty() {
        vec![Line::from("(no logs)")]
    } else {
        state
            .snapshot
            .lm_lines
            .iter()
            .map(|l| Line::from(l.as_str()))
            .collect::<Vec<_>>()
    };
    let logs = Paragraph::new(log_lines)
        .block(
            Block::default()
                .title("LM/Collector Logs")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Green)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(logs, right_rows[1]);
}

fn draw_start_form(frame: &mut Frame<'_>, area: ratatui::layout::Rect, state: &AppState) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(11), Constraint::Min(5)])
        .split(area);

    let form_lines = vec![
        form_line(
            "interval_seconds",
            state.form.interval(),
            state.form.field_idx == 0,
        ),
        form_line(
            "top_every_samples",
            state.form.top_every(),
            state.form.field_idx == 1,
        ),
        form_line("mode", state.form.mode(), state.form.field_idx == 2),
        form_line(
            "require_metrics",
            state.form.require(),
            state.form.field_idx == 3,
        ),
        form_line("escalate", state.form.escalate(), state.form.field_idx == 4),
        Line::from(""),
        Line::from("Use Up/Down to select field; Left/Right to change."),
        Line::from("Press Enter (or s) to start capture with these values."),
    ];
    let form = Paragraph::new(form_lines).block(
        Block::default()
            .title("Start Capture")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow)),
    );
    frame.render_widget(form, rows[0]);

    let preview = vec![
        Line::from(format!(
            "llm-monitor start {} {} --mode {} --require-metrics {} --escalate {}",
            state.form.interval(),
            state.form.top_every(),
            state.form.mode(),
            state.form.require(),
            state.form.escalate()
        )),
        Line::from(""),
        Line::from("Tip: use p to run probe with current form mode/require settings."),
    ];
    let preview_panel = Paragraph::new(preview)
        .block(
            Block::default()
                .title("Command Preview")
                .borders(Borders::ALL),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(preview_panel, rows[1]);
}

fn draw_sessions(frame: &mut Frame<'_>, area: ratatui::layout::Rect, state: &AppState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);

    let list_lines = if state.sessions.is_empty() {
        vec![Line::from("(no sessions found)")]
    } else {
        state
            .sessions
            .iter()
            .enumerate()
            .map(|(idx, path)| {
                let mut line = String::new();
                line.push_str(if idx == state.session_cursor {
                    "> "
                } else {
                    "  "
                });
                if state
                    .selected_session
                    .as_ref()
                    .map(|p| p == path)
                    .unwrap_or(false)
                {
                    line.push('*');
                    line.push(' ');
                } else {
                    line.push_str("  ");
                }
                let label = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("(unknown)");
                line.push_str(label);
                if state
                    .status
                    .session_dir
                    .as_ref()
                    .map(|p| p == path)
                    .unwrap_or(false)
                {
                    line.push_str(" [running]");
                }
                Line::from(line)
            })
            .collect::<Vec<_>>()
    };
    let sessions_panel = Paragraph::new(list_lines)
        .block(
            Block::default()
                .title("Sessions (Enter to select)")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Blue)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(sessions_panel, cols[0]);

    let preview_lines = if let Some(path) = state.sessions.get(state.session_cursor) {
        session_preview_lines(path)
    } else {
        vec![Line::from("(select a session to preview)")]
    };
    let preview_panel = Paragraph::new(preview_lines)
        .block(
            Block::default()
                .title("Session Preview")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Green)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(preview_panel, cols[1]);
}

fn metrics_lines(state: &AppState) -> Vec<Line<'static>> {
    if let Some(e) = &state.snapshot.metrics_error {
        return vec![Line::from(format!("error: {}", e))];
    }
    let Some(m) = &state.snapshot.metrics else {
        return vec![Line::from("(no metrics)")];
    };
    vec![
        Line::from(format!("timestamp={}", m.timestamp)),
        Line::from(format!(
            "load={}/{}/{} cpu_util_pct={}",
            m.load1, m.load5, m.load15, m.cpu_util_pct
        )),
        Line::from(format!(
            "mem_available_mb={} mem_used_mb={} swap_used_mb={}",
            m.mem_available_mb, m.mem_used_mb, m.swap_used_mb
        )),
        Line::from(format!(
            "psi_some_avg10={} psi_full_avg10={}",
            m.psi_some_avg10, m.psi_full_avg10
        )),
        Line::from(format!(
            "gpu_busy_pct={} gpu_vram_used_mb={} gpu_gtt_used_mb={}",
            m.gpu_busy_pct, m.gpu_vram_used_mb, m.gpu_gtt_used_mb
        )),
        Line::from(format!(
            "lmstudio_rss_mb={} llm_related_rss_mb={} oom_kill={}",
            m.lmstudio_rss_mb, m.llm_related_rss_mb, m.oom_kill
        )),
    ]
}

fn form_line<T: ToString>(name: &str, value: T, selected: bool) -> Line<'static> {
    let mut style = Style::default();
    if selected {
        style = style
            .fg(Color::Black)
            .bg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
    }
    Line::from(vec![
        Span::styled(format!("{:<18}", name), style),
        Span::styled(value.to_string(), style),
    ])
}

fn move_form_field(state: &mut AppState, delta: i32) {
    let max_fields = 5_i32;
    let next = (state.form.field_idx as i32 + delta).clamp(0, max_fields - 1);
    state.form.field_idx = next as usize;
}

fn adjust_form_value(state: &mut AppState, delta: i32) {
    match state.form.field_idx {
        0 => adjust_index(&mut state.form.interval_idx, INTERVAL_CHOICES.len(), delta),
        1 => adjust_index(
            &mut state.form.top_every_idx,
            TOP_EVERY_CHOICES.len(),
            delta,
        ),
        2 => adjust_index(&mut state.form.mode_idx, MODE_CHOICES.len(), delta),
        3 => adjust_index(&mut state.form.require_idx, REQUIRE_CHOICES.len(), delta),
        4 => adjust_index(&mut state.form.escalate_idx, ESCALATE_CHOICES.len(), delta),
        _ => {}
    }
}

fn adjust_index(idx: &mut usize, len: usize, delta: i32) {
    if len == 0 {
        return;
    }
    let mut next = *idx as i32 + delta;
    if next < 0 {
        next = len as i32 - 1;
    }
    if next >= len as i32 {
        next = 0;
    }
    *idx = next as usize;
}

fn move_session_cursor(state: &mut AppState, delta: i32) {
    if state.sessions.is_empty() {
        state.session_cursor = 0;
        return;
    }
    let max = state.sessions.len() as i32 - 1;
    let next = (state.session_cursor as i32 + delta).clamp(0, max);
    state.session_cursor = next as usize;
}

fn select_session_from_cursor(state: &mut AppState) {
    if let Some(path) = state.sessions.get(state.session_cursor).cloned() {
        state.selected_session = Some(path.clone());
        state.message = format!("selected session {}", path.display());
        state.view = View::Home;
    }
}

fn start_capture(opts: &TuiOptions, state: &mut AppState) {
    let interval = state.form.interval().to_string();
    let top_every = state.form.top_every().to_string();
    let mode = state.form.mode().to_string();
    let require = state.form.require().to_string();
    let escalate = state.form.escalate().to_string();
    let args = [
        "start",
        interval.as_str(),
        top_every.as_str(),
        "--mode",
        mode.as_str(),
        "--require-metrics",
        require.as_str(),
        "--escalate",
        escalate.as_str(),
    ];
    match run_monitor_command(opts, &args) {
        Ok(res) if res.success => {
            if let Some(path) = parse_key_value(&res.stdout, "session_dir").map(PathBuf::from) {
                state.selected_session = Some(path.clone());
                state.message = format!("capture started: {}", path.display());
            } else {
                state.message = "capture start succeeded".to_string();
            }
            state.view = View::Home;
            refresh_state(opts, state);
        }
        Ok(res) => {
            state.message = format!(
                "start failed: {}",
                first_non_empty_line(&res.stderr)
                    .or_else(|| first_non_empty_line(&res.stdout))
                    .unwrap_or_else(|| "unknown error".to_string())
            );
        }
        Err(e) => {
            state.message = format!("start command error: {}", e);
        }
    }
}

fn stop_capture(opts: &TuiOptions, state: &mut AppState) {
    match run_monitor_command(opts, &["stop"]) {
        Ok(res) if res.success => {
            state.message =
                first_non_empty_line(&res.stdout).unwrap_or_else(|| "stopped".to_string());
            refresh_state(opts, state);
        }
        Ok(res) => {
            state.message = format!(
                "stop failed: {}",
                first_non_empty_line(&res.stderr)
                    .or_else(|| first_non_empty_line(&res.stdout))
                    .unwrap_or_else(|| "unknown error".to_string())
            );
        }
        Err(e) => {
            state.message = format!("stop command error: {}", e);
        }
    }
}

fn run_probe_command(opts: &TuiOptions, state: &mut AppState) {
    let mode = state.form.mode().to_string();
    let require = state.form.require().to_string();
    let args = [
        "probe",
        "--mode",
        mode.as_str(),
        "--require-metrics",
        require.as_str(),
    ];
    match run_monitor_command(opts, &args) {
        Ok(res) if res.success => {
            let summary = parse_key_value(&res.stdout, "probe_summary").unwrap_or("probe complete");
            let sat = parse_key_value(&res.stdout, "satisfies_requirements").unwrap_or("unknown");
            state.message = format!("probe_summary={} satisfies={}", summary, sat);
        }
        Ok(res) => {
            state.message = format!(
                "probe failed: {}",
                first_non_empty_line(&res.stderr)
                    .or_else(|| first_non_empty_line(&res.stdout))
                    .unwrap_or_else(|| "unknown error".to_string())
            );
        }
        Err(e) => {
            state.message = format!("probe command error: {}", e);
        }
    }
}

fn run_monitor_command(opts: &TuiOptions, args: &[&str]) -> io::Result<CommandResult> {
    let exe = std::env::current_exe()?;
    let output = Command::new(exe)
        .args(args)
        .env("PROJECT_ROOT", &opts.project_root)
        .env("LOG_ROOT", &opts.log_root)
        .env("STATE_ROOT", &opts.state_root)
        .output()?;
    Ok(CommandResult {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    })
}

fn query_status(opts: &TuiOptions) -> io::Result<StatusInfo> {
    let res = run_monitor_command(opts, &["status"])?;
    if !res.success {
        return Err(io::Error::other(format!("status failed: {}", res.stderr)));
    }
    Ok(parse_status_output(&res.stdout))
}

fn parse_status_output(stdout: &str) -> StatusInfo {
    let mut info = StatusInfo::default();
    for line in stdout.lines() {
        if let Some(v) = line.strip_prefix("status=") {
            info.running = v.trim() == "running";
        } else if let Some(v) = line.strip_prefix("pid=") {
            if !v.trim().is_empty() {
                info.pid = Some(v.trim().to_string());
            }
        } else if let Some(v) = line.strip_prefix("session_dir=") {
            if !v.trim().is_empty() {
                info.session_dir = Some(PathBuf::from(v.trim()));
            }
        } else if let Some(v) = line.strip_prefix("last_session=") {
            if !v.trim().is_empty() {
                info.last_session = Some(PathBuf::from(v.trim()));
            }
        } else if let Some(v) = line.strip_prefix("stale_pid=")
            && !v.trim().is_empty()
        {
            info.stale_pid = Some(v.trim().to_string());
        }
    }
    info
}

fn list_sessions(log_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(log_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.push(path);
            }
        }
    }
    out.sort_by(|a, b| b.cmp(a));
    out
}

fn session_preview_lines(session_dir: &Path) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(format!("path={}", session_dir.display()))];
    let metrics_path = session_dir.join("metrics.csv");
    if metrics_path.exists() {
        match read_latest_metrics(&metrics_path) {
            Ok(m) => {
                lines.push(Line::from(format!("timestamp={}", m.timestamp)));
                lines.push(Line::from(format!(
                    "cpu={} mem_used_mb={} swap_used_mb={}",
                    m.cpu_util_pct, m.mem_used_mb, m.swap_used_mb
                )));
                lines.push(Line::from(format!(
                    "psi_some={} psi_full={}",
                    m.psi_some_avg10, m.psi_full_avg10
                )));
                lines.push(Line::from(format!(
                    "lmstudio_rss={} llm_related_rss={}",
                    m.lmstudio_rss_mb, m.llm_related_rss_mb
                )));
            }
            Err(e) => lines.push(Line::from(format!("metrics parse error: {}", e))),
        }
    } else {
        lines.push(Line::from("metrics.csv not found"));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(
        "Use Enter to make this the active dashboard session.",
    ));
    lines
}

fn parse_key_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{}=", key);
    for line in text.lines() {
        if let Some(v) = line.strip_prefix(&prefix) {
            return Some(v.trim());
        }
    }
    None
}

fn first_non_empty_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|s| s.to_string())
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
        if line.is_empty() || line == header || line.starts_with("timestamp,") {
            continue;
        }
        last_values = Some(line.split(',').collect());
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
    use super::{parse_latest_metrics, parse_status_output};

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

    #[test]
    fn parse_status_extracts_running_fields() {
        let out = "status=running\npid=123\nsession_dir=/tmp/session\n";
        let s = parse_status_output(out);
        assert!(s.running);
        assert_eq!(s.pid.as_deref(), Some("123"));
        assert_eq!(
            s.session_dir.as_ref().and_then(|p| p.to_str()),
            Some("/tmp/session")
        );
    }
}
