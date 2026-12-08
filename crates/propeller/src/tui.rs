// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Volk

use std::io;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Margin};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::client::{self, ClientError};
use crate::midi_port;

const POLL_INTERVAL: Duration = Duration::from_millis(200);
const RESTART_TIMEOUT: Duration = Duration::from_secs(10);

const HELP_LINE: &str = "d start/stop daemon   o midi port   m mode   y sync port   c clear project   x export midi   q/Esc quit";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Standalone,
    Clock,
    Sync,
}

impl Mode {
    fn next(self) -> Mode {
        match self {
            Mode::Standalone => Mode::Clock,
            Mode::Clock => Mode::Sync,
            Mode::Sync => Mode::Standalone,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Mode::Standalone => "standalone",
            Mode::Clock => "clock",
            Mode::Sync => "sync",
        }
    }

    fn from_str(s: &str) -> Mode {
        match s {
            "clock" => Mode::Clock,
            "sync" => Mode::Sync,
            _ => Mode::Standalone,
        }
    }
}

/// A port picker's value list. Index 0 is always the "default/none" sentinel:
/// for the MIDI output port that means the fallback virtual port, for the sync
/// port it means "no sync port chosen yet".
struct PortPicker {
    values: Vec<Option<String>>,
    index: usize,
    none_label: &'static str,
}

impl PortPicker {
    fn new(names: Vec<String>, none_label: &'static str) -> Self {
        let mut values = vec![None];
        values.extend(names.into_iter().map(Some));
        PortPicker {
            values,
            index: 0,
            none_label,
        }
    }

    fn selected(&self) -> Option<&str> {
        self.values[self.index].as_deref()
    }

    fn advance(&mut self) {
        self.index = (self.index + 1) % self.values.len();
    }

    fn select_by_name(&mut self, name: &str) {
        if let Some(i) = self.values.iter().position(|v| v.as_deref() == Some(name)) {
            self.index = i;
        }
    }

    fn label(&self) -> &str {
        self.selected().unwrap_or(self.none_label)
    }
}

/// The console's `x` (export to MIDI file) interaction.
#[derive(Debug, PartialEq, Eq)]
enum ExportState {
    Idle,
    /// Editing the target filename.
    Prompt {
        input: String,
    },
    /// The target exists; waiting for y/n.
    ConfirmOverwrite {
        path: PathBuf,
    },
}

fn default_export_name() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("propeller-{secs}.mid")
}

struct Console {
    sock_path: PathBuf,
    daemon_running: bool,
    mode: Mode,
    output_port: PortPicker,
    sync_port: PortPicker,
    clock_state: String,
    bpm: Option<u32>,
    sync_clock_state: Option<String>,
    error_message: Option<String>,
    /// Non-error feedback (e.g. a finished export), shown where errors are.
    notice: Option<String>,
    export: ExportState,
}

impl Console {
    fn refresh_from_status(&mut self) {
        match client::send_command(&self.sock_path, serde_json::json!({"command": "status"})) {
            Ok(v) => {
                self.daemon_running = true;
                self.mode = v
                    .get("mode")
                    .and_then(|m| m.as_str())
                    .map(Mode::from_str)
                    .unwrap_or(self.mode);
                self.clock_state = v
                    .get("clock_state")
                    .and_then(|s| s.as_str())
                    .unwrap_or("?")
                    .to_string();
                self.bpm = v.get("bpm").and_then(|b| b.as_u64()).map(|b| b as u32);
                if let Some(name) = v.get("midi_port_name").and_then(|p| p.as_str()) {
                    self.output_port.select_by_name(name);
                }
                self.sync_clock_state = v
                    .get("sync_clock_state")
                    .and_then(|s| s.as_str())
                    .map(|s| s.to_string());
                if let Some(name) = v.get("sync_port_name").and_then(|p| p.as_str()) {
                    self.sync_port.select_by_name(name);
                }
            }
            Err(ClientError::Connect(_)) => {
                self.daemon_running = false;
                self.clock_state = "stopped".to_string();
                self.bpm = None;
                self.sync_clock_state = None;
            }
            Err(_) => {}
        }
    }

    fn stop_daemon(&mut self) {
        let _ = client::send_command(&self.sock_path, serde_json::json!({"command": "stop"}));
        let deadline = Instant::now() + RESTART_TIMEOUT;
        while self.sock_path.exists() {
            if Instant::now() >= deadline {
                self.error_message = Some("timed out waiting for daemon to stop".to_string());
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.daemon_running = false;
    }

    fn spawn_daemon(&mut self) {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                self.error_message = Some(format!("cannot determine executable path: {e}"));
                return;
            }
        };

        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("daemon-run");
        match self.mode {
            Mode::Clock => {
                cmd.arg("--clock");
            }
            Mode::Sync => {
                cmd.arg("--sync");
            }
            Mode::Standalone => {}
        }
        match self.output_port.selected() {
            Some(name) => {
                cmd.env("PROPELLER_MIDI_PORT", name);
            }
            None => {
                cmd.env_remove("PROPELLER_MIDI_PORT");
            }
        }
        match (self.mode, self.sync_port.selected()) {
            (Mode::Sync, Some(name)) => {
                cmd.env("PROPELLER_SYNC_PORT", name);
            }
            _ => {
                cmd.env_remove("PROPELLER_SYNC_PORT");
            }
        }

        use std::os::unix::process::CommandExt;
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);

        if let Err(e) = cmd.spawn() {
            self.error_message = Some(format!("failed to start daemon: {e}"));
            return;
        }

        let deadline = Instant::now() + RESTART_TIMEOUT;
        loop {
            if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&self.sock_path) {
                let probe = r#"{"command":"status"}"#.to_string() + "\n";
                if stream.write_all(probe.as_bytes()).is_ok() {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                        self.daemon_running = true;
                        self.error_message = None;
                        return;
                    }
                }
            }
            if Instant::now() >= deadline {
                self.error_message =
                    Some("timed out waiting for daemon to become ready".to_string());
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Restarts the daemon with the currently selected mode/ports; a no-op if the daemon
    /// isn't running, since a stopped daemon has nothing to apply the change to yet.
    fn apply_if_running(&mut self) {
        if !self.daemon_running {
            return;
        }
        self.stop_daemon();
        self.spawn_daemon();
    }

    fn toggle_daemon(&mut self) {
        if self.daemon_running {
            self.stop_daemon();
        } else {
            self.spawn_daemon();
        }
    }

    /// Clears both the active and pending project immediately, even while the loop is
    /// running. A no-op (not an error) when the daemon isn't running, since there is no
    /// project state to clear.
    fn clear_project(&mut self) {
        match client::send_command(
            &self.sock_path,
            serde_json::json!({"command": "clear-project"}),
        ) {
            Ok(_) => self.error_message = None,
            Err(ClientError::Connect(_)) => {}
            Err(ClientError::Daemon { message }) => self.error_message = Some(message),
            Err(ClientError::Input(msg)) => self.error_message = Some(msg),
        }
    }

    fn start_export(&mut self) {
        self.notice = None;
        self.error_message = None;
        self.export = ExportState::Prompt {
            input: default_export_name(),
        };
    }

    /// Handles a key press while the export prompt or overwrite confirmation is open.
    fn export_key(&mut self, key: KeyCode) {
        match &mut self.export {
            ExportState::Idle => {}
            ExportState::Prompt { input } => match key {
                KeyCode::Char(c) => input.push(c),
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Esc => self.export = ExportState::Idle,
                KeyCode::Enter => {
                    let path = PathBuf::from(input.as_str());
                    self.export = ExportState::Idle;
                    self.run_export(path, false);
                }
                _ => {}
            },
            ExportState::ConfirmOverwrite { path } => match key {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    let path = std::mem::take(path);
                    self.export = ExportState::Idle;
                    self.run_export(path, true);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.export = ExportState::Idle;
                }
                _ => {}
            },
        }
    }

    fn run_export(&mut self, path: PathBuf, force: bool) {
        use crate::midi_export::{self, ExportFailure, Format};
        match midi_export::export_current(&self.sock_path, &path, Format::Type1, force) {
            Ok(()) => {
                self.error_message = None;
                self.notice = Some(format!("exported to {}", path.display()));
            }
            Err(e) => {
                self.notice = None;
                self.error_message = Some(match e {
                    ExportFailure::Client(ClientError::Connect(_)) => {
                        "daemon not running".to_string()
                    }
                    ExportFailure::Client(ClientError::Daemon { message })
                    | ExportFailure::Client(ClientError::Input(message)) => message,
                    ExportFailure::NoCurrentProject => "no current project to export".to_string(),
                    ExportFailure::Encode(e) => e.0,
                    ExportFailure::Write(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        self.error_message = None;
                        self.export = ExportState::ConfirmOverwrite { path };
                        return;
                    }
                    ExportFailure::Write(e) => format!("cannot write {}: {e}", path.display()),
                });
            }
        }
    }

    fn cycle_output_port(&mut self) {
        self.output_port.advance();
        self.apply_if_running();
    }

    fn cycle_sync_port(&mut self) {
        self.sync_port.advance();
        if self.mode == Mode::Sync {
            self.apply_if_running();
        }
    }

    fn cycle_mode(&mut self) {
        let mut candidate = self.mode.next();
        let blocked = candidate == Mode::Sync && self.sync_port.selected().is_none();
        if blocked {
            candidate = candidate.next();
        }
        self.mode = candidate;
        // apply_if_running() may clear error_message on a successful restart, so the
        // blocked-switch message is set afterwards to make sure it survives that restart.
        self.apply_if_running();
        if blocked {
            self.error_message = Some("select a sync port first (y)".to_string());
        }
    }
}

/// Runs the interactive console against the daemon at `sock_path` until the user quits
/// (q/Esc). If the daemon isn't already running when the console opens, it is launched
/// in the background with default settings, mirroring `propeller-clock console`. Always
/// restores the terminal before returning, even on error.
pub fn run(sock_path: &Path) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = event_loop(&mut terminal, sock_path);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    result
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    sock_path: &Path,
) -> io::Result<()> {
    let mut console = Console {
        sock_path: sock_path.to_path_buf(),
        daemon_running: false,
        mode: Mode::Standalone,
        output_port: PortPicker::new(
            midi_port::list_ports()
                .into_iter()
                .map(|p| p.name)
                .collect(),
            "default (virtual)",
        ),
        sync_port: PortPicker::new(midi_port::list_input_port_names(), "none chosen"),
        clock_state: "?".to_string(),
        bpm: None,
        sync_clock_state: None,
        error_message: None,
        notice: None,
        export: ExportState::Idle,
    };

    console.refresh_from_status();
    if !console.daemon_running {
        console.spawn_daemon();
    }
    console.refresh_from_status();

    loop {
        terminal.draw(|f| draw(f, &console))?;

        if event::poll(POLL_INTERVAL)?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            if console.export != ExportState::Idle {
                console.export_key(key.code);
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('x') => console.start_export(),
                KeyCode::Char('d') => console.toggle_daemon(),
                KeyCode::Char('o') => console.cycle_output_port(),
                KeyCode::Char('m') => console.cycle_mode(),
                KeyCode::Char('y') => console.cycle_sync_port(),
                KeyCode::Char('c') => console.clear_project(),
                _ => {}
            }
        }

        console.refresh_from_status();
    }
}

fn draw(f: &mut Frame, console: &Console) {
    let area = f.area();
    let block = Block::default().borders(Borders::ALL).title(" propeller ");
    let inner = block.inner(area);
    f.render_widget(block, area);

    let inner = inner.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(7),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(inner);

    let mut status_lines = vec![
        Line::from(format!(
            "daemon: {}",
            if console.daemon_running {
                "running"
            } else {
                "stopped"
            }
        )),
        Line::from(format!("mode:   {}", console.mode.as_str())),
        Line::from(format!("clock:  {}", console.clock_state)),
        Line::from(format!(
            "bpm:    {}",
            console
                .bpm
                .map(|b| b.to_string())
                .unwrap_or_else(|| "-".to_string())
        )),
        Line::from(format!("port:   {}", console.output_port.label())),
    ];
    if console.mode == Mode::Sync {
        status_lines.push(Line::from(format!(
            "sync:   {} ({})",
            console.sync_port.label(),
            console.sync_clock_state.as_deref().unwrap_or("-")
        )));
    } else {
        status_lines.push(Line::from(format!("sync:   {}", console.sync_port.label())));
    }
    f.render_widget(
        Paragraph::new(status_lines).alignment(Alignment::Center),
        rows[1],
    );

    match &console.export {
        ExportState::Prompt { input } => f.render_widget(
            Paragraph::new(format!("export to: {input}_   (Enter export, Esc cancel)"))
                .alignment(Alignment::Center)
                .style(Style::default().fg(Color::Yellow)),
            rows[2],
        ),
        ExportState::ConfirmOverwrite { path } => f.render_widget(
            Paragraph::new(format!("{} exists, overwrite? (y/n)", path.display()))
                .alignment(Alignment::Center)
                .style(Style::default().fg(Color::Yellow)),
            rows[2],
        ),
        ExportState::Idle => {}
    }

    // While exporting, the export line above occupies the message row.
    let message = match (&console.export, &console.notice, &console.error_message) {
        (ExportState::Idle, Some(notice), _) => Some((notice.as_str(), Color::Green)),
        (ExportState::Idle, None, Some(err)) => Some((err.as_str(), Color::Red)),
        _ => None,
    };
    if let Some((msg, color)) = message {
        f.render_widget(
            Paragraph::new(msg)
                .alignment(Alignment::Center)
                .style(Style::default().fg(color)),
            rows[2],
        );
    }

    f.render_widget(
        Paragraph::new(HELP_LINE)
            .alignment(Alignment::Center)
            .style(Style::default().fg(Color::DarkGray)),
        rows[4],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_console(sock_path: &Path) -> Console {
        Console {
            sock_path: sock_path.to_path_buf(),
            daemon_running: true,
            mode: Mode::Standalone,
            output_port: PortPicker::new(vec![], "default (virtual)"),
            sync_port: PortPicker::new(vec![], "none chosen"),
            clock_state: "?".to_string(),
            bpm: None,
            sync_clock_state: None,
            error_message: None,
            notice: None,
            export: ExportState::Idle,
        }
    }

    const CURRENT_RESPONSE: &str =
        r#"{"status":"ok","current":{"header":{"bpm":120,"loop_duration":1920},"tracks":[]}}"#;

    #[rustfmt::skip]
    const CURRENT_TYPE1: &[u8] = &[
        b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 1, 0, 1, 0x01, 0xE0,
        b'M', b'T', b'r', b'k', 0, 0, 0, 12,
        0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20,
        0x8F, 0x00, 0xFF, 0x2F, 0x00,
    ];

    /// Mock daemon: answers every connection with `response`.
    fn spawn_mock_daemon(sock_path: &Path, response: &'static str) {
        let listener = std::os::unix::net::UnixListener::bind(sock_path).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                stream
                    .write_all(format!("{response}\n").as_bytes())
                    .unwrap();
            }
        });
    }

    /// Replaces the prompt's text with `path` and presses Enter.
    fn submit_prompt(console: &mut Console, path: &Path) {
        while matches!(&console.export, ExportState::Prompt { input } if !input.is_empty()) {
            console.export_key(KeyCode::Backspace);
        }
        for c in path.to_str().unwrap().chars() {
            console.export_key(KeyCode::Char(c));
        }
        console.export_key(KeyCode::Enter);
    }

    #[test]
    fn submitting_prompt_exports_current_project_and_closes_prompt() {
        let dir = tempfile::TempDir::new().unwrap();
        let sock = dir.path().join("d.sock");
        let out = dir.path().join("song.mid");
        spawn_mock_daemon(&sock, CURRENT_RESPONSE);
        let mut console = test_console(&sock);

        console.start_export();
        submit_prompt(&mut console, &out);

        assert_eq!(std::fs::read(&out).unwrap(), CURRENT_TYPE1);
        assert_eq!(console.export, ExportState::Idle);
        assert!(console.error_message.is_none());
        assert!(console.notice.as_deref().unwrap().contains("song.mid"));
    }

    #[test]
    fn existing_target_asks_for_confirmation_and_n_keeps_the_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let sock = dir.path().join("d.sock");
        let out = dir.path().join("song.mid");
        std::fs::write(&out, b"keep me").unwrap();
        spawn_mock_daemon(&sock, CURRENT_RESPONSE);
        let mut console = test_console(&sock);

        console.start_export();
        submit_prompt(&mut console, &out);
        assert_eq!(
            console.export,
            ExportState::ConfirmOverwrite { path: out.clone() }
        );
        assert!(console.error_message.is_none());

        console.export_key(KeyCode::Char('n'));

        assert_eq!(console.export, ExportState::Idle);
        assert_eq!(std::fs::read(&out).unwrap(), b"keep me");
    }

    #[test]
    fn confirming_overwrite_with_y_replaces_the_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let sock = dir.path().join("d.sock");
        let out = dir.path().join("song.mid");
        std::fs::write(&out, b"old").unwrap();
        spawn_mock_daemon(&sock, CURRENT_RESPONSE);
        let mut console = test_console(&sock);

        console.start_export();
        submit_prompt(&mut console, &out);
        console.export_key(KeyCode::Char('y'));

        assert_eq!(console.export, ExportState::Idle);
        assert_eq!(std::fs::read(&out).unwrap(), CURRENT_TYPE1);
    }

    #[test]
    fn no_current_project_shows_error_and_writes_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let sock = dir.path().join("d.sock");
        let out = dir.path().join("song.mid");
        spawn_mock_daemon(&sock, r#"{"status":"ok"}"#);
        let mut console = test_console(&sock);

        console.start_export();
        submit_prompt(&mut console, &out);

        assert_eq!(console.export, ExportState::Idle);
        assert!(!out.exists());
        assert!(
            console
                .error_message
                .as_deref()
                .unwrap()
                .contains("no current project")
        );
    }

    #[test]
    fn esc_cancels_the_prompt_without_exporting() {
        let mut console = test_console(Path::new("/nonexistent.sock"));

        console.start_export();
        console.export_key(KeyCode::Esc);

        assert_eq!(console.export, ExportState::Idle);
        assert!(console.error_message.is_none() && console.notice.is_none());
    }

    #[test]
    fn start_export_opens_prompt_prefilled_with_timestamped_default_name() {
        let mut console = test_console(Path::new("/nonexistent.sock"));

        console.start_export();

        let ExportState::Prompt { input } = &console.export else {
            panic!("expected prompt state");
        };
        let stamp = input
            .strip_prefix("propeller-")
            .and_then(|s| s.strip_suffix(".mid"))
            .unwrap_or_else(|| panic!("unexpected default name {input:?}"));
        assert!(!stamp.is_empty() && stamp.chars().all(|c| c.is_ascii_digit()));
    }
}
