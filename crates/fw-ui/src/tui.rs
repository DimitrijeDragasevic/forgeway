//! `ratatui` Terminal UI dashboard (`forgeway tui` and `forgeway tui --once`).

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use fw_protocol::{
    DashboardSnapshot, GateAction, IncidentReproStatus, JobStatus, ProtocolError, RiskLevel,
};
use fw_telemetry::{ActiveAlarm, AlarmState};
use ratatui::backend::{CrosstermBackend, TestBackend};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Tabs};
use ratatui::{Frame, Terminal};

use crate::error::UiError;
pub use crate::web::SnapshotProvider;

/// Thread-safe callback supplying live active alarms to interactive `forgeway tui`.
pub type AlarmProvider = Arc<dyn Fn() -> Result<Vec<ActiveAlarm>, ProtocolError> + Send + Sync>;

/// Keybinding hint bar rendered in the Terminal UI footer.
pub const KEYBINDING_HINTS: &str =
    "Tab/Shift+Tab: Switch View | j/k/Up/Down: Select | r: Refresh | q/Esc: Quit";

/// Active view tab inside the Forgeway Terminal UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TuiTab {
    #[default]
    Overview,
    Forks,
    Runs,
    Incidents,
    Receipts,
}

impl TuiTab {
    /// Ordered list of all 5 dashboard tabs.
    pub const ALL: [Self; 5] = [
        Self::Overview,
        Self::Forks,
        Self::Runs,
        Self::Incidents,
        Self::Receipts,
    ];

    /// Zero-based index of this tab in [`Self::ALL`].
    pub const fn index(self) -> usize {
        match self {
            Self::Overview => 0,
            Self::Forks => 1,
            Self::Runs => 2,
            Self::Incidents => 3,
            Self::Receipts => 4,
        }
    }

    /// Display title for the tab bar.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Overview => "1:Overview",
            Self::Forks => "2:Forks",
            Self::Runs => "3:PR Runs",
            Self::Incidents => "4:Incidents",
            Self::Receipts => "5:Receipts",
        }
    }

    /// Next tab in circular order.
    pub const fn next(self) -> Self {
        match self {
            Self::Overview => Self::Forks,
            Self::Forks => Self::Runs,
            Self::Runs => Self::Incidents,
            Self::Incidents => Self::Receipts,
            Self::Receipts => Self::Overview,
        }
    }

    /// Previous tab in circular order.
    pub const fn prev(self) -> Self {
        match self {
            Self::Overview => Self::Receipts,
            Self::Forks => Self::Overview,
            Self::Runs => Self::Forks,
            Self::Incidents => Self::Runs,
            Self::Receipts => Self::Incidents,
        }
    }
}

/// Interactive state machine for the Forgeway Terminal UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiApp {
    pub tab: TuiTab,
    pub selected: usize,
    pub should_quit: bool,
}

impl Default for TuiApp {
    fn default() -> Self {
        Self::new()
    }
}

impl TuiApp {
    /// Creates a new `TuiApp` focused on [`TuiTab::Overview`] with row `0` selected.
    pub const fn new() -> Self {
        Self {
            tab: TuiTab::Overview,
            selected: 0,
            should_quit: false,
        }
    }

    /// Advances to the next tab and resets the row selection to `0`.
    pub fn next_tab(&mut self) {
        self.tab = self.tab.next();
        self.selected = 0;
    }

    /// Moves to the previous tab and resets the row selection to `0`.
    pub fn prev_tab(&mut self) {
        self.tab = self.tab.prev();
        self.selected = 0;
    }

    /// Selects the next row within `0..len`, wrapping around at the end.
    pub fn next_row(&mut self, len: usize) {
        if len == 0 {
            self.selected = 0;
        } else {
            let base = self.selected.min(len - 1);
            self.selected = (base + 1) % len;
        }
    }

    /// Selects the previous row within `0..len`, wrapping around from `0` to `len - 1`.
    pub fn prev_row(&mut self, len: usize) {
        if len == 0 {
            self.selected = 0;
        } else {
            let base = self.selected.min(len - 1);
            self.selected = if base == 0 { len - 1 } else { base - 1 };
        }
    }

    /// Returns the list length corresponding to the currently active [`TuiTab`].
    pub fn current_list_len(&self, snapshot: &DashboardSnapshot) -> usize {
        match self.tab {
            TuiTab::Overview => snapshot.queued_jobs.len(),
            TuiTab::Forks => snapshot.active_forks.len(),
            TuiTab::Runs => snapshot.recent_runs.len(),
            TuiTab::Incidents => snapshot.recent_incidents.len(),
            TuiTab::Receipts => snapshot.recent_receipts.len(),
        }
    }

    /// Applies a single `crossterm` [`KeyCode`] against the active tab and row list.
    pub fn handle_key_code(&mut self, key: KeyCode, current_list_len: usize) {
        match key {
            KeyCode::Tab | KeyCode::Right => self.next_tab(),
            KeyCode::BackTab | KeyCode::Left => self.prev_tab(),
            KeyCode::Down | KeyCode::Char('j') => self.next_row(current_list_len),
            KeyCode::Up | KeyCode::Char('k') => self.prev_row(current_list_len),
            KeyCode::Char('1') => {
                self.tab = TuiTab::Overview;
                self.selected = 0;
            }
            KeyCode::Char('2') => {
                self.tab = TuiTab::Forks;
                self.selected = 0;
            }
            KeyCode::Char('3') => {
                self.tab = TuiTab::Runs;
                self.selected = 0;
            }
            KeyCode::Char('4') => {
                self.tab = TuiTab::Incidents;
                self.selected = 0;
            }
            KeyCode::Char('5') => {
                self.tab = TuiTab::Receipts;
                self.selected = 0;
            }
            KeyCode::Char('r' | 'R') => {
                if current_list_len == 0 {
                    self.selected = 0;
                } else if self.selected >= current_list_len {
                    self.selected = current_list_len - 1;
                }
            }
            KeyCode::Char('q' | 'Q') | KeyCode::Esc => {
                self.should_quit = true;
            }
            _ => {}
        }
    }
}

/// Renders the Forgeway Terminal UI dashboard onto a `ratatui` [`Frame`].
pub fn draw_dashboard(frame: &mut Frame<'_>, snapshot: &DashboardSnapshot, app: &TuiApp) {
    draw_dashboard_with_alarms(frame, snapshot, &[], app);
}

/// Renders the Forgeway Terminal UI dashboard onto a `ratatui` [`Frame`], inserting a
/// high-contrast `[ALARM FIRING]` top warning banner whenever one or more alarms in `alarms`
/// are in [`AlarmState::Firing`].
pub fn draw_dashboard_with_alarms(
    frame: &mut Frame<'_>,
    snapshot: &DashboardSnapshot,
    alarms: &[ActiveAlarm],
    app: &TuiApp,
) {
    draw_dashboard_with_alarms_and_status(frame, snapshot, alarms, app, None);
}

/// Renders the Forgeway Terminal UI dashboard with firing alarm banner and optional footer
/// status/error indicator (e.g., transient snapshot refresh failures).
pub fn draw_dashboard_with_alarms_and_status(
    frame: &mut Frame<'_>,
    snapshot: &DashboardSnapshot,
    alarms: &[ActiveAlarm],
    app: &TuiApp,
    status_notice: Option<&str>,
) {
    let firing_alarms: Vec<&ActiveAlarm> = alarms
        .iter()
        .filter(|a| a.state == AlarmState::Firing)
        .collect();

    let (header_area, content_area, footer_area) = if firing_alarms.is_empty() {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(4),
                Constraint::Min(8),
                Constraint::Length(1),
            ])
            .split(frame.area());
        (chunks[0], chunks[1], chunks[2])
    } else {
        let banner_height = u16::try_from(firing_alarms.len().min(2) + 2).unwrap_or(3);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(banner_height),
                Constraint::Length(4),
                Constraint::Min(6),
                Constraint::Length(1),
            ])
            .split(frame.area());
        draw_alarm_banner(frame, chunks[0], &firing_alarms);
        (chunks[1], chunks[2], chunks[3])
    };

    draw_header(frame, header_area, snapshot, app);

    match app.tab {
        TuiTab::Overview => draw_overview_tab(frame, content_area, snapshot, app.selected),
        TuiTab::Forks => draw_forks_tab(frame, content_area, snapshot, app.selected),
        TuiTab::Runs => draw_runs_tab(frame, content_area, snapshot, app.selected),
        TuiTab::Incidents => draw_incidents_tab(frame, content_area, snapshot, app.selected),
        TuiTab::Receipts => draw_receipts_tab(frame, content_area, snapshot, app.selected),
    }

    draw_footer(frame, footer_area, status_notice);
}

fn draw_alarm_banner(frame: &mut Frame<'_>, area: Rect, firing: &[&ActiveAlarm]) {
    let lines: Vec<Line<'_>> = firing
        .iter()
        .take(2)
        .map(|alarm| {
            let oncall_suffix = alarm
                .assigned_oncall
                .as_deref()
                .map(|actor| format!(" | oncall={actor}"))
                .unwrap_or_default();
            Line::from(vec![
                Span::styled(
                    " [ALARM FIRING] ",
                    Style::default()
                        .fg(Color::White)
                        .bg(Color::Red)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        " {} ({}) {:?}: {} [err={:.2}%, p99={:.1}ms{}]",
                        alarm.service,
                        alarm.alarm_id,
                        alarm.severity,
                        alarm.title,
                        alarm.error_rate * 100.0,
                        alarm.p99_ms,
                        oncall_suffix,
                    ),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ),
            ])
        })
        .collect();

    let block = Block::default()
        .title(format!(
            " [ALARM FIRING] {} Active SLO Breach(es) ",
            firing.len()
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Red).add_modifier(Modifier::BOLD));

    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, snapshot: &DashboardSnapshot, app: &TuiApp) {
    let header_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Length(2)])
        .split(area);

    let cloud_label = snapshot
        .cloud
        .map(|c| format!("{c:?}").to_lowercase())
        .unwrap_or_else(|| "local".to_string());
    let key_short = truncate_str(&snapshot.public_key_hex, 16);

    let meta_line = Line::from(vec![
        Span::styled(
            " FORGEWAY ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" Project: "),
        Span::styled(
            snapshot.project_name.as_str(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" | Mode: "),
        Span::styled(
            format!("{:?}", snapshot.approval_mode),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" | Cloud: "),
        Span::styled(cloud_label, Style::default().fg(Color::Cyan)),
        Span::raw(" | Key: "),
        Span::styled(key_short, Style::default().fg(Color::Gray)),
    ]);

    frame.render_widget(Paragraph::new(meta_line), header_chunks[0]);

    let tab_titles: Vec<Line<'_>> = TuiTab::ALL
        .iter()
        .map(|t| {
            let count_suffix = match t {
                TuiTab::Overview => String::new(),
                TuiTab::Forks => format!(" ({})", snapshot.active_forks.len()),
                TuiTab::Runs => format!(" ({})", snapshot.recent_runs.len()),
                TuiTab::Incidents => format!(" ({})", snapshot.recent_incidents.len()),
                TuiTab::Receipts => format!(" ({})", snapshot.recent_receipts.len()),
            };
            Line::from(format!("{}{}", t.title(), count_suffix))
        })
        .collect();

    let tabs = Tabs::new(tab_titles)
        .select(app.tab.index())
        .style(Style::default().fg(Color::Gray))
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )
        .divider(" | ");

    frame.render_widget(
        tabs.block(Block::default().borders(Borders::BOTTOM)),
        header_chunks[1],
    );
}

fn draw_overview_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    snapshot: &DashboardSnapshot,
    selected: usize,
) {
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(6), Constraint::Min(4)])
        .split(area);

    let cloud_label = snapshot
        .cloud
        .map(|c| format!("{c:?}").to_lowercase())
        .unwrap_or_else(|| "local".to_string());

    let summary_lines = vec![
        Line::from(vec![
            Span::styled("Project: ", Style::default().fg(Color::Gray)),
            Span::styled(
                snapshot.project_name.as_str(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled("Approval Mode: ", Style::default().fg(Color::Gray)),
            Span::styled(
                format!("{:?}", snapshot.approval_mode),
                Style::default().fg(Color::Yellow),
            ),
            Span::raw("   "),
            Span::styled("Cloud: ", Style::default().fg(Color::Gray)),
            Span::styled(cloud_label, Style::default().fg(Color::Cyan)),
        ]),
        Line::from(vec![
            Span::styled("Ed25519 Verifying Key: ", Style::default().fg(Color::Gray)),
            Span::raw(snapshot.public_key_hex.as_str()),
        ]),
        Line::from(vec![
            Span::styled("KPIs -> ", Style::default().fg(Color::Cyan)),
            Span::raw(format!(
                "Active Forks: {} | Proof Runs: {} | Incidents: {} | Signed Receipts: {} | Queued Jobs: {}",
                snapshot.active_forks.len(),
                snapshot.recent_runs.len(),
                snapshot.recent_incidents.len(),
                snapshot.recent_receipts.len(),
                snapshot.queued_jobs.len()
            )),
        ]),
    ];

    let summary_block = Paragraph::new(summary_lines).block(
        Block::default()
            .title(" Fleet Overview ")
            .borders(Borders::ALL),
    );
    frame.render_widget(summary_block, sections[0]);

    let header = Row::new(vec![
        Cell::from("Job ID"),
        Cell::from("Kind"),
        Cell::from("Status"),
        Cell::from("Repo / PR"),
        Cell::from("Commit"),
        Cell::from("Attempts"),
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = if snapshot.queued_jobs.is_empty() {
        vec![Row::new(vec![
            Cell::from("(none)"),
            Cell::from("-"),
            Cell::from("idle"),
            Cell::from("No queued control jobs"),
            Cell::from("-"),
            Cell::from("0"),
        ])]
    } else {
        snapshot
            .queued_jobs
            .iter()
            .map(|job| {
                let repo_pr = match job.pr_number {
                    Some(pr) => format!("{}#{pr}", job.repo),
                    None => job.repo.clone(),
                };
                let status_color = match job.status {
                    JobStatus::Succeeded => Color::Green,
                    JobStatus::Failed => Color::Red,
                    JobStatus::Running => Color::Cyan,
                    JobStatus::Pending => Color::Yellow,
                };
                Row::new(vec![
                    Cell::from(job.job_id.as_str()),
                    Cell::from(format!("{:?}", job.kind)),
                    Cell::from(Span::styled(
                        format!("{:?}", job.status),
                        Style::default().fg(status_color),
                    )),
                    Cell::from(repo_pr),
                    Cell::from(truncate_str(&job.commit_sha, 12)),
                    Cell::from(job.attempts.to_string()),
                ])
            })
            .collect()
    };

    render_table(
        frame,
        sections[1],
        " Queued Control Jobs ",
        header,
        rows,
        &[
            Constraint::Percentage(20),
            Constraint::Percentage(18),
            Constraint::Percentage(14),
            Constraint::Percentage(24),
            Constraint::Percentage(14),
            Constraint::Percentage(10),
        ],
        snapshot.queued_jobs.len(),
        selected,
    );
}

fn draw_forks_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    snapshot: &DashboardSnapshot,
    selected: usize,
) {
    let header = Row::new(vec![
        Cell::from("Fork ID"),
        Cell::from("Backend"),
        Cell::from("Duration"),
        Cell::from("Delta / Logical"),
        Cell::from("Isolation"),
        Cell::from("DB Port"),
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = if snapshot.active_forks.is_empty() {
        vec![Row::new(vec![
            Cell::from("(none)"),
            Cell::from("-"),
            Cell::from("-"),
            Cell::from("No active CoW forks"),
            Cell::from("-"),
            Cell::from("-"),
        ])]
    } else {
        snapshot
            .active_forks
            .iter()
            .map(|f| {
                let isolation = if f.network_sealed {
                    Span::styled("SEALED", Style::default().fg(Color::Green))
                } else {
                    Span::styled("UNSEALED", Style::default().fg(Color::Red))
                };
                let db_port = f
                    .db_port
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "-".to_string());
                Row::new(vec![
                    Cell::from(f.fork_id.as_str()),
                    Cell::from(format!("{:?}", f.backend_used)),
                    Cell::from(format!("{} ms", f.duration_ms)),
                    Cell::from(format!(
                        "{} / {}",
                        format_bytes(f.physical_delta_bytes),
                        format_bytes(f.logical_bytes)
                    )),
                    Cell::from(isolation),
                    Cell::from(db_port),
                ])
            })
            .collect()
    };

    render_table(
        frame,
        area,
        " Active Copy-on-Write Forks ",
        header,
        rows,
        &[
            Constraint::Percentage(24),
            Constraint::Percentage(16),
            Constraint::Percentage(12),
            Constraint::Percentage(24),
            Constraint::Percentage(14),
            Constraint::Percentage(10),
        ],
        snapshot.active_forks.len(),
        selected,
    );
}

fn draw_runs_tab(frame: &mut Frame<'_>, area: Rect, snapshot: &DashboardSnapshot, selected: usize) {
    let header = Row::new(vec![
        Cell::from("Run ID"),
        Cell::from("Repo / PR"),
        Cell::from("Commit"),
        Cell::from("Risk"),
        Cell::from("Gate Action"),
        Cell::from("Checks"),
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = if snapshot.recent_runs.is_empty() {
        vec![Row::new(vec![
            Cell::from("(none)"),
            Cell::from("No PR proof runs"),
            Cell::from("-"),
            Cell::from("-"),
            Cell::from("-"),
            Cell::from("-"),
        ])]
    } else {
        snapshot
            .recent_runs
            .iter()
            .map(|r| {
                let repo_pr = match r.pr_number {
                    Some(pr) => format!("{}#{pr}", r.repo),
                    None => r.repo.clone(),
                };
                let risk_color = match r.decision.computed_risk {
                    RiskLevel::Low => Color::Green,
                    RiskLevel::Medium => Color::Yellow,
                    RiskLevel::High | RiskLevel::Critical => Color::Red,
                };
                let action_color = match r.decision.action {
                    GateAction::AutoMergeAllowed => Color::Green,
                    GateAction::BlockedFailedChecks | GateAction::BlockedSelfApproval => Color::Red,
                    GateAction::ShadowReportOnly
                    | GateAction::ProposeOnly
                    | GateAction::AwaitHumanApproval => Color::Yellow,
                };
                let checks_span = if r.decision.checks_passed {
                    Span::styled("PASS", Style::default().fg(Color::Green))
                } else {
                    Span::styled("FAIL", Style::default().fg(Color::Red))
                };

                Row::new(vec![
                    Cell::from(r.run_id.as_str()),
                    Cell::from(repo_pr),
                    Cell::from(truncate_str(&r.candidate_commit, 12)),
                    Cell::from(Span::styled(
                        format!("{:?}", r.decision.computed_risk),
                        Style::default().fg(risk_color),
                    )),
                    Cell::from(Span::styled(
                        format!("{:?}", r.decision.action),
                        Style::default().fg(action_color),
                    )),
                    Cell::from(checks_span),
                ])
            })
            .collect()
    };

    render_table(
        frame,
        area,
        " PR Proof Runs & Asymmetric Risk Verdicts ",
        header,
        rows,
        &[
            Constraint::Percentage(18),
            Constraint::Percentage(22),
            Constraint::Percentage(14),
            Constraint::Percentage(12),
            Constraint::Percentage(24),
            Constraint::Percentage(10),
        ],
        snapshot.recent_runs.len(),
        selected,
    );
}

fn draw_incidents_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    snapshot: &DashboardSnapshot,
    selected: usize,
) {
    let header = Row::new(vec![
        Cell::from("Incident ID"),
        Cell::from("Source"),
        Cell::from("Snapshot"),
        Cell::from("5xx (Before -> After)"),
        Cell::from("Status"),
        Cell::from("Fix / Fork"),
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = if snapshot.recent_incidents.is_empty() {
        vec![Row::new(vec![
            Cell::from("(none)"),
            Cell::from("-"),
            Cell::from("-"),
            Cell::from("No incidents recorded"),
            Cell::from("-"),
            Cell::from("-"),
        ])]
    } else {
        snapshot
            .recent_incidents
            .iter()
            .map(|inc| {
                let after = inc
                    .after_5xx_count
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "?".to_string());
                let delta_5xx = format!("{} -> {after}", inc.before_5xx_count);
                let status_color = match inc.status {
                    IncidentReproStatus::FixProven => Color::Green,
                    IncidentReproStatus::Reproduced | IncidentReproStatus::Pending => Color::Yellow,
                    IncidentReproStatus::NotReproduced | IncidentReproStatus::FixFailed => {
                        Color::Red
                    }
                };
                let fix_or_fork = inc
                    .proven_fix_commit
                    .as_deref()
                    .or(inc.repro_fork_id.as_deref())
                    .unwrap_or("-");
                Row::new(vec![
                    Cell::from(inc.incident_id.as_str()),
                    Cell::from(format!("{:?}", inc.alert.source)),
                    Cell::from(inc.selected_snapshot_id.as_deref().unwrap_or("-")),
                    Cell::from(delta_5xx),
                    Cell::from(Span::styled(
                        format!("{:?}", inc.status),
                        Style::default().fg(status_color),
                    )),
                    Cell::from(truncate_str(fix_or_fork, 16)),
                ])
            })
            .collect()
    };

    render_table(
        frame,
        area,
        " Incident Reproductions & Proven Fixes ",
        header,
        rows,
        &[
            Constraint::Percentage(18),
            Constraint::Percentage(14),
            Constraint::Percentage(18),
            Constraint::Percentage(20),
            Constraint::Percentage(14),
            Constraint::Percentage(16),
        ],
        snapshot.recent_incidents.len(),
        selected,
    );
}

fn draw_receipts_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    snapshot: &DashboardSnapshot,
    selected: usize,
) {
    let header = Row::new(vec![
        Cell::from("Receipt ID"),
        Cell::from("Statement SHA-256"),
        Cell::from("Gate Verdict"),
        Cell::from("Compliance Controls"),
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = if snapshot.recent_receipts.is_empty() {
        vec![Row::new(vec![
            Cell::from("(none)"),
            Cell::from("No signed DSSE receipts"),
            Cell::from("-"),
            Cell::from("-"),
        ])]
    } else {
        snapshot
            .recent_receipts
            .iter()
            .map(|rcpt| {
                let controls = if rcpt.compliance_controls.is_empty() {
                    "-".to_string()
                } else {
                    rcpt.compliance_controls.join(", ")
                };
                Row::new(vec![
                    Cell::from(rcpt.receipt_id.as_str()),
                    Cell::from(truncate_str(&rcpt.statement_sha256, 24)),
                    Cell::from(format!("{:?}", rcpt.decision.action)),
                    Cell::from(controls),
                ])
            })
            .collect()
    };

    render_table(
        frame,
        area,
        " Signed Ed25519 DSSE Audit Log ",
        header,
        rows,
        &[
            Constraint::Percentage(22),
            Constraint::Percentage(30),
            Constraint::Percentage(20),
            Constraint::Percentage(28),
        ],
        snapshot.recent_receipts.len(),
        selected,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_table(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    header: Row<'_>,
    rows: Vec<Row<'_>>,
    widths: &[Constraint],
    real_len: usize,
    selected: usize,
) {
    let table = Table::new(rows, widths)
        .header(header)
        .block(Block::default().title(title).borders(Borders::ALL))
        .row_highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
        )
        .highlight_symbol(">> ");

    let mut state = TableState::default();
    if real_len > 0 {
        state.select(Some(selected.min(real_len - 1)));
    }
    frame.render_stateful_widget(table, area, &mut state);
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, status_notice: Option<&str>) {
    let line = match status_notice {
        Some(msg) if !msg.trim().is_empty() => Line::from(vec![
            Span::styled(
                format!("[{msg}] "),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(KEYBINDING_HINTS, Style::default().fg(Color::Gray)),
        ]),
        _ => Line::from(Span::styled(
            KEYBINDING_HINTS,
            Style::default().fg(Color::Gray),
        )),
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// Renders [`draw_dashboard`] onto a headless [`TestBackend`] of `(width, height)` cells
/// and returns a deterministic multi-line [`String`] (used by `forgeway tui --once` and tests).
pub fn render_snapshot_headless(
    snapshot: &DashboardSnapshot,
    tab: TuiTab,
    width: u16,
    height: u16,
) -> Result<String, UiError> {
    render_snapshot_with_alarms_headless(snapshot, &[], tab, width, height)
}

/// Renders [`draw_dashboard_with_alarms`] onto a headless [`TestBackend`] of `(width, height)`
/// cells, displaying a prominent `[ALARM FIRING]` top banner when any alarm in `alarms` is firing.
pub fn render_snapshot_with_alarms_headless(
    snapshot: &DashboardSnapshot,
    alarms: &[ActiveAlarm],
    tab: TuiTab,
    width: u16,
    height: u16,
) -> Result<String, UiError> {
    if width == 0 || height == 0 {
        return Err(UiError::Terminal(
            "headless terminal width and height must be greater than zero".to_string(),
        ));
    }

    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend)?;
    let app = TuiApp {
        tab,
        selected: 0,
        should_quit: false,
    };

    terminal.draw(|frame| draw_dashboard_with_alarms(frame, snapshot, alarms, &app))?;

    let buffer = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(usize::from(height));

    for y in 0..height {
        let mut line = String::with_capacity(usize::from(width));
        for x in 0..width {
            if let Some(cell) = buffer.cell((x, y)) {
                line.push_str(cell.symbol());
            }
        }
        lines.push(line.trim_end().to_string());
    }

    Ok(lines.join("\n"))
}

struct TerminalCleanupGuard;

impl Drop for TerminalCleanupGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

/// Runs the live interactive Terminal UI in raw mode + alternate screen until `q` / `Esc` / `Ctrl+C`.
///
/// Restores terminal state cleanly via an RAII `Drop` guard even when `provider` or terminal I/O errors.
pub fn run_tui_interactive(provider: SnapshotProvider, tick_rate: Duration) -> Result<(), UiError> {
    run_tui_interactive_with_alarms(provider, None, tick_rate)
}

/// Runs the live interactive Terminal UI with live firing alarm banners and non-fatal refresh error
/// reporting in the footer.
pub fn run_tui_interactive_with_alarms(
    provider: SnapshotProvider,
    alarm_provider: Option<AlarmProvider>,
    tick_rate: Duration,
) -> Result<(), UiError> {
    let mut snapshot = provider()?;
    let mut alarms: Vec<ActiveAlarm> = match &alarm_provider {
        Some(ap) => ap().unwrap_or_default(),
        None => Vec::new(),
    };
    let mut refresh_error: Option<String> = None;

    let tick_rate = if tick_rate.is_zero() {
        Duration::from_millis(250)
    } else {
        tick_rate
    };

    enable_raw_mode()?;
    let _guard = TerminalCleanupGuard;

    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut app = TuiApp::new();
    let mut last_tick = Instant::now();

    loop {
        terminal.draw(|frame| {
            draw_dashboard_with_alarms_and_status(
                frame,
                &snapshot,
                &alarms,
                &app,
                refresh_error.as_deref(),
            )
        })?;

        let timeout = tick_rate.saturating_sub(last_tick.elapsed());
        if event::poll(timeout)? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('c' | 'C'))
                    {
                        app.should_quit = true;
                    } else if matches!(key.code, KeyCode::Char('r' | 'R')) {
                        match provider() {
                            Ok(fresh) => {
                                snapshot = fresh;
                                refresh_error = None;
                            }
                            Err(err) => {
                                refresh_error = Some(format!("Refresh failed: {err}"));
                            }
                        }
                        if let Some(ref ap) = alarm_provider {
                            match ap() {
                                Ok(fresh_alarms) => alarms = fresh_alarms,
                                Err(err) => {
                                    if refresh_error.is_none() {
                                        refresh_error =
                                            Some(format!("Alarm refresh failed: {err}"));
                                    }
                                }
                            }
                        }
                        let len = app.current_list_len(&snapshot);
                        app.handle_key_code(key.code, len);
                        last_tick = Instant::now();
                    } else {
                        let len = app.current_list_len(&snapshot);
                        app.handle_key_code(key.code, len);
                    }
                }
            }
        }

        if app.should_quit {
            break;
        }

        if last_tick.elapsed() >= tick_rate {
            match provider() {
                Ok(fresh) => {
                    snapshot = fresh;
                    refresh_error = None;
                    let len = app.current_list_len(&snapshot);
                    if len == 0 {
                        app.selected = 0;
                    } else if app.selected >= len {
                        app.selected = len - 1;
                    }
                }
                Err(err) => {
                    refresh_error = Some(format!("Refresh failed: {err}"));
                }
            }
            if let Some(ref ap) = alarm_provider {
                match ap() {
                    Ok(fresh_alarms) => alarms = fresh_alarms,
                    Err(err) => {
                        if refresh_error.is_none() {
                            refresh_error = Some(format!("Alarm refresh failed: {err}"));
                        }
                    }
                }
            }
            last_tick = Instant::now();
        }
    }

    terminal.show_cursor()?;
    Ok(())
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;

    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else if bytes < GIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    }
}
