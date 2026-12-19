//! Pomodoro timer: one focus/break cycle state machine shared by the GUI,
//! the floating island, the CLI and MCP.
//!
//! The state lives in the library (`Db::pomodoro`) so every front end sees
//! the same running timer. Only transitions mutate it — the per-second
//! countdown is derived from `ends_at`, never written back. Advancing past
//! a due phase is `advance_if_due`, called by each front end's tick; it is
//! idempotent because a second caller observes the already-advanced state.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::TaskId;
use crate::time::now;

/// Longest configurable phase, in minutes.
pub const MAX_PHASE_MINUTES: u32 = 180;
/// Most focus sessions before a long break.
pub const MAX_CYCLES_BEFORE_LONG_BREAK: u32 = 12;

/// Which part of the cycle is on the clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PomodoroPhase {
    #[default]
    Focus,
    ShortBreak,
    LongBreak,
}

impl PomodoroPhase {
    pub fn label(self) -> &'static str {
        match self {
            PomodoroPhase::Focus => "Focus",
            PomodoroPhase::ShortBreak => "Short break",
            PomodoroPhase::LongBreak => "Long break",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            PomodoroPhase::Focus => "focus",
            PomodoroPhase::ShortBreak => "short_break",
            PomodoroPhase::LongBreak => "long_break",
        }
    }

    pub fn from_slug(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "focus" => Some(Self::Focus),
            "short_break" | "short-break" | "break" => Some(Self::ShortBreak),
            "long_break" | "long-break" => Some(Self::LongBreak),
            _ => None,
        }
    }
}

/// Whether the clock counts, waits, or has finished the current phase and
/// is waiting for the user to start the next one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PomodoroStatus {
    /// Armed but not started; `remaining_secs` shows the phase length.
    #[default]
    Idle,
    Running,
    Paused,
    /// The phase ran out and the state already advanced to the next phase,
    /// which is armed. Kept distinct from `Idle` so surfaces can celebrate
    /// the transition exactly once.
    Finished,
}

impl PomodoroStatus {
    pub fn slug(self) -> &'static str {
        match self {
            PomodoroStatus::Idle => "idle",
            PomodoroStatus::Running => "running",
            PomodoroStatus::Paused => "paused",
            PomodoroStatus::Finished => "finished",
        }
    }
}

/// User-tunable cycle lengths, stored in `Settings` so CLI, MCP and GUI
/// share them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PomodoroConfig {
    #[serde(default = "default_focus_min")]
    pub focus_min: u32,
    #[serde(default = "default_short_break_min")]
    pub short_break_min: u32,
    #[serde(default = "default_long_break_min")]
    pub long_break_min: u32,
    #[serde(default = "default_cycles")]
    pub cycles_before_long_break: u32,
    /// Begin the break as soon as a focus session completes.
    #[serde(default)]
    pub auto_start_breaks: bool,
    /// Begin the next focus session as soon as a break completes.
    #[serde(default)]
    pub auto_start_focus: bool,
    /// Alert (system notification + sound) when a phase finishes, so the
    /// user does not have to watch the countdown. Defaults on: a timer you
    /// must stare at is not a timer.
    #[serde(default = "default_true")]
    pub notify_on_phase_end: bool,
}

fn default_true() -> bool {
    true
}

fn default_focus_min() -> u32 {
    25
}

fn default_short_break_min() -> u32 {
    5
}

fn default_long_break_min() -> u32 {
    15
}

fn default_cycles() -> u32 {
    4
}

impl Default for PomodoroConfig {
    fn default() -> Self {
        Self {
            focus_min: default_focus_min(),
            short_break_min: default_short_break_min(),
            long_break_min: default_long_break_min(),
            cycles_before_long_break: default_cycles(),
            auto_start_breaks: false,
            auto_start_focus: false,
            notify_on_phase_end: true,
        }
    }
}

impl PomodoroConfig {
    /// Seconds for one phase under this config.
    pub fn duration_secs(&self, phase: PomodoroPhase) -> u32 {
        let minutes = match phase {
            PomodoroPhase::Focus => self.focus_min,
            PomodoroPhase::ShortBreak => self.short_break_min,
            PomodoroPhase::LongBreak => self.long_break_min,
        };
        minutes.saturating_mul(60)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (label, minutes) in [
            ("focus", self.focus_min),
            ("short break", self.short_break_min),
            ("long break", self.long_break_min),
        ] {
            if !(1..=MAX_PHASE_MINUTES).contains(&minutes) {
                return Err(format!(
                    "pomodoro {label} must be within 1–{MAX_PHASE_MINUTES} minutes"
                ));
            }
        }
        if !(1..=MAX_CYCLES_BEFORE_LONG_BREAK).contains(&self.cycles_before_long_break) {
            return Err(format!(
                "pomodoro cycles before a long break must be within 1–{MAX_CYCLES_BEFORE_LONG_BREAK}"
            ));
        }
        Ok(())
    }
}

/// What one `advance_if_due`/`skip` transition did, so callers can announce
/// exactly the boundary that just crossed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PomodoroEvent {
    /// A running phase reached zero (or was skipped) and the timer moved on.
    /// `counted` is false for a skipped focus session.
    Advanced {
        from: PomodoroPhase,
        to: PomodoroPhase,
        counted: bool,
    },
}

/// The persisted timer state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PomodoroState {
    #[serde(default)]
    pub phase: PomodoroPhase,
    #[serde(default)]
    pub status: PomodoroStatus,
    /// When the running phase ends; `Some` exactly while `Running`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<DateTime<Utc>>,
    /// Seconds left while idle, paused or finished: the armed phase length.
    #[serde(default)]
    pub remaining_secs: u32,
    /// 1-based index of the current focus session within this set.
    #[serde(default = "one")]
    pub cycle: u32,
    /// Focus sessions completed since the last full reset.
    #[serde(default)]
    pub completed_focus_sessions: u32,
    /// Task this set is focused on, when the user linked one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// Total length of the phase as armed when it began. Persisted because
    /// `started_at` is the current run segment (a pause/resume starts a new
    /// one): without it the progress bar would restart on every resume.
    /// Zero in libraries saved before this field existed; readers fall back
    /// to the segment span, then the configured phase length.
    #[serde(default)]
    pub armed_total_secs: u32,
}

fn one() -> u32 {
    1
}

impl Default for PomodoroState {
    fn default() -> Self {
        Self {
            phase: PomodoroPhase::Focus,
            status: PomodoroStatus::Idle,
            ends_at: None,
            remaining_secs: PomodoroConfig::default().duration_secs(PomodoroPhase::Focus),
            cycle: 1,
            completed_focus_sessions: 0,
            task_id: None,
            started_at: None,
            armed_total_secs: PomodoroConfig::default().duration_secs(PomodoroPhase::Focus),
        }
    }
}

impl PomodoroState {
    /// A fresh state armed for `config`'s focus phase.
    pub fn armed(config: &PomodoroConfig) -> Self {
        Self {
            remaining_secs: config.duration_secs(PomodoroPhase::Focus),
            armed_total_secs: config.duration_secs(PomodoroPhase::Focus),
            ..Self::default()
        }
    }

    pub fn is_running(&self) -> bool {
        self.status == PomodoroStatus::Running
    }

    /// Seconds left at `at`, derived — never persisted on a tick.
    pub fn remaining_at(&self, at: DateTime<Utc>, config: &PomodoroConfig) -> u32 {
        match self.status {
            PomodoroStatus::Running => match self.ends_at {
                Some(ends) => ends
                    .signed_duration_since(at)
                    .to_std()
                    .map(|left| left.as_secs() as u32)
                    .unwrap_or(0),
                None => self.remaining_secs,
            },
            PomodoroStatus::Idle | PomodoroStatus::Finished => {
                if self.remaining_secs > 0 {
                    self.remaining_secs
                } else {
                    config.duration_secs(self.phase)
                }
            }
            PomodoroStatus::Paused => self.remaining_secs,
        }
    }

    /// Total seconds of the current phase, for progress rings/bars. The
    /// length armed when the phase began wins, so pausing and resuming
    /// never shrinks the bar. Libraries saved before `armed_total_secs`
    /// existed recover it from `ends_at - started_at` while running,
    /// falling back to the configured phase length.
    pub fn phase_total_secs(&self, config: &PomodoroConfig) -> u32 {
        if self.armed_total_secs > 0 {
            return self.armed_total_secs;
        }
        if let (Some(started), Some(ends)) = (self.started_at, self.ends_at)
            && self.status == PomodoroStatus::Running
            && ends > started
        {
            return ends.signed_duration_since(started).to_std().map_or_else(
                |_| config.duration_secs(self.phase),
                |span| span.as_secs() as u32,
            );
        }
        config.duration_secs(self.phase)
    }

    /// Fraction of the current phase already elapsed, 0.0..=1.0.
    pub fn progress_at(&self, at: DateTime<Utc>, config: &PomodoroConfig) -> f32 {
        let total = self.phase_total_secs(config).max(1) as f32;
        let left = self.remaining_at(at, config) as f32;
        (1.0 - left / total).clamp(0.0, 1.0)
    }

    /// Start (or resume) the armed phase. Linking a task replaces the
    /// previous link; passing `None` keeps it.
    pub fn start(&mut self, config: &PomodoroConfig, at: DateTime<Utc>, task_id: Option<TaskId>) {
        if let Some(task) = task_id {
            self.task_id = Some(task);
        }
        if self.status == PomodoroStatus::Running {
            return;
        }
        let resuming = self.status == PomodoroStatus::Paused && self.remaining_secs > 0;
        let remaining = if resuming {
            self.remaining_secs
        } else {
            config.duration_secs(self.phase)
        };
        if !resuming || self.armed_total_secs == 0 {
            // A fresh phase arms at the length about to run; a resume keeps
            // the original total so progress does not restart.
            self.armed_total_secs = if resuming {
                config.duration_secs(self.phase)
            } else {
                remaining
            };
        }
        self.remaining_secs = remaining;
        self.ends_at = Some(at + chrono::Duration::seconds(remaining as i64));
        self.started_at = Some(at);
        self.status = PomodoroStatus::Running;
    }

    /// Freeze the countdown, keeping the exact seconds left.
    pub fn pause(&mut self, at: DateTime<Utc>) {
        if self.status != PomodoroStatus::Running {
            return;
        }
        if let Some(ends) = self.ends_at {
            self.remaining_secs = ends
                .signed_duration_since(at)
                .to_std()
                .map(|left| left.as_secs() as u32)
                .unwrap_or(0);
        }
        self.ends_at = None;
        self.status = PomodoroStatus::Paused;
    }

    /// Freeze and re-arm the current phase without losing the set: cycle
    /// and completed count stay, the clock returns to the phase length.
    pub fn stop(&mut self, config: &PomodoroConfig) {
        self.status = PomodoroStatus::Idle;
        self.ends_at = None;
        self.remaining_secs = config.duration_secs(self.phase);
        self.armed_total_secs = self.remaining_secs;
    }

    /// Back to a fresh set: focus phase, cycle 1, no completions, no task.
    pub fn reset(&mut self, config: &PomodoroConfig) {
        *self = Self::armed(config);
    }

    /// Advance past a due running phase exactly once. Returns the event so
    /// the GUI/CLI can announce it; a second call at the same instant is a
    /// no-op because the status has already left `Running`.
    pub fn advance_if_due(
        &mut self,
        config: &PomodoroConfig,
        at: DateTime<Utc>,
    ) -> Option<PomodoroEvent> {
        if self.status != PomodoroStatus::Running {
            return None;
        }
        let due = self.ends_at.is_some_and(|ends| at >= ends);
        if !due {
            return None;
        }
        Some(self.advance(config, at, true))
    }

    /// Skip the current phase. A skipped focus does not count as completed.
    /// Skipping while idle changes nothing: there is no phase to leave.
    pub fn skip(&mut self, config: &PomodoroConfig, at: DateTime<Utc>) -> PomodoroEvent {
        if self.status == PomodoroStatus::Idle {
            return PomodoroEvent::Advanced {
                from: self.phase,
                to: self.phase,
                counted: false,
            };
        }
        self.advance(config, at, false)
    }

    fn advance(
        &mut self,
        config: &PomodoroConfig,
        at: DateTime<Utc>,
        counted: bool,
    ) -> PomodoroEvent {
        let from = self.phase;
        let mut counted_focus = false;
        let to = match from {
            PomodoroPhase::Focus => {
                if counted {
                    self.completed_focus_sessions += 1;
                    counted_focus = true;
                }
                // The long break follows every Nth *completed* focus; a
                // skip still moves the set along by cycle position.
                let position = if counted {
                    self.completed_focus_sessions
                } else {
                    self.cycle
                };
                let every = config.cycles_before_long_break.max(1);
                if position % every == 0 {
                    PomodoroPhase::LongBreak
                } else {
                    PomodoroPhase::ShortBreak
                }
            }
            PomodoroPhase::ShortBreak => PomodoroPhase::Focus,
            PomodoroPhase::LongBreak => PomodoroPhase::Focus,
        };
        if from == PomodoroPhase::ShortBreak {
            self.cycle += 1;
        }
        if from == PomodoroPhase::LongBreak {
            self.cycle = 1;
        }
        self.phase = to;
        self.remaining_secs = config.duration_secs(to);
        self.armed_total_secs = self.remaining_secs;
        self.ends_at = None;
        let auto = match to {
            PomodoroPhase::Focus => config.auto_start_focus,
            _ => config.auto_start_breaks,
        };
        if auto {
            self.status = PomodoroStatus::Running;
            self.ends_at = Some(at + chrono::Duration::seconds(self.remaining_secs as i64));
            self.started_at = Some(at);
        } else {
            self.status = PomodoroStatus::Finished;
            self.started_at = None;
        }
        PomodoroEvent::Advanced {
            from,
            to,
            counted: counted_focus,
        }
    }

    /// Seconds left formatted as `MM:SS` (or `H:MM:SS` past an hour).
    pub fn format_remaining(&self, at: DateTime<Utc>, config: &PomodoroConfig) -> String {
        format_clock_secs(self.remaining_at(at, config))
    }

    pub fn validate(&self, config: &PomodoroConfig) -> Result<(), String> {
        config.validate()?;
        if self.cycle == 0 {
            return Err("pomodoro cycle cannot be zero".to_string());
        }
        if self.status == PomodoroStatus::Running && self.ends_at.is_none() {
            return Err("running pomodoro has no end time".to_string());
        }
        if self.status != PomodoroStatus::Running && self.ends_at.is_some() {
            return Err("idle pomodoro still has an end time".to_string());
        }
        Ok(())
    }

    /// Convenience for command handlers: stamp `now` as modification time is
    /// the caller's job (`Db::touch`); this keeps a `started_at` when a
    /// transition begins a running phase from `Idle`.
    pub fn touch_started(&mut self, at: DateTime<Utc>) {
        if self.started_at.is_none() {
            self.started_at = Some(at);
        }
    }
}

/// `MM:SS`/`H:MM:SS` formatting for a countdown, shared… (crate-local).
pub fn format_clock_secs(total_secs: u32) -> String {
    let secs = total_secs % 60;
    let minutes = total_secs / 60;
    if minutes >= 60 {
        format!("{}:{:02}:{:02}", minutes / 60, minutes % 60, secs)
    } else {
        format!("{:02}:{:02}", minutes, secs)
    }
}

/// The current instant, for callers that only need "now" for a transition.
pub fn now_utc() -> DateTime<Utc> {
    now()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 11, 9, 0, 0).unwrap() + chrono::Duration::seconds(secs)
    }

    fn config() -> PomodoroConfig {
        PomodoroConfig {
            focus_min: 25,
            short_break_min: 5,
            long_break_min: 15,
            cycles_before_long_break: 2,
            auto_start_breaks: false,
            auto_start_focus: false,
            notify_on_phase_end: true,
        }
    }

    #[test]
    fn countdown_is_derived_from_ends_at_and_pause_freezes_it() {
        let cfg = config();
        let mut state = PomodoroState::armed(&cfg);
        state.start(&cfg, at(0), None);
        assert_eq!(state.remaining_at(at(60), &cfg), 24 * 60);
        assert_eq!(state.format_remaining(at(60), &cfg), "24:00");
        state.pause(at(90));
        assert_eq!(state.status, PomodoroStatus::Paused);
        assert_eq!(state.remaining_at(at(600), &cfg), 23 * 60 + 30);
        state.start(&cfg, at(600), None);
        assert_eq!(state.remaining_at(at(660), &cfg), 22 * 60 + 30);
    }

    #[test]
    fn completing_focus_moves_to_short_then_long_break() {
        let cfg = config();
        let mut state = PomodoroState::armed(&cfg);
        state.start(&cfg, at(0), None);
        // Not due yet.
        assert!(state.advance_if_due(&cfg, at(25 * 60 - 1)).is_none());
        let event = state.advance_if_due(&cfg, at(25 * 60)).unwrap();
        assert_eq!(
            event,
            PomodoroEvent::Advanced {
                from: PomodoroPhase::Focus,
                to: PomodoroPhase::ShortBreak,
                counted: true,
            }
        );
        assert_eq!(state.completed_focus_sessions, 1);
        assert_eq!(state.status, PomodoroStatus::Finished);
        assert_eq!(state.remaining_secs, 5 * 60);
        // A second tick at the same instant does not advance again.
        assert!(state.advance_if_due(&cfg, at(25 * 60)).is_none());

        state.start(&cfg, at(25 * 60), None);
        state.advance_if_due(&cfg, at(30 * 60));
        assert_eq!(state.phase, PomodoroPhase::Focus);
        assert_eq!(state.cycle, 2);

        state.start(&cfg, at(30 * 60), None);
        state.advance_if_due(&cfg, at(55 * 60));
        assert_eq!(state.phase, PomodoroPhase::LongBreak);
        assert_eq!(state.completed_focus_sessions, 2);

        state.start(&cfg, at(55 * 60), None);
        state.advance_if_due(&cfg, at(70 * 60));
        assert_eq!(state.phase, PomodoroPhase::Focus);
        assert_eq!(state.cycle, 1);
    }

    #[test]
    fn skipping_focus_does_not_count_it() {
        let cfg = config();
        let mut state = PomodoroState::armed(&cfg);
        state.start(&cfg, at(0), None);
        let event = state.skip(&cfg, at(10));
        assert_eq!(
            event,
            PomodoroEvent::Advanced {
                from: PomodoroPhase::Focus,
                to: PomodoroPhase::ShortBreak,
                counted: false,
            }
        );
        assert_eq!(state.completed_focus_sessions, 0);
    }

    #[test]
    fn auto_start_begins_the_next_phase_running() {
        let mut cfg = config();
        cfg.auto_start_breaks = true;
        let mut state = PomodoroState::armed(&cfg);
        state.start(&cfg, at(0), None);
        state.advance_if_due(&cfg, at(25 * 60));
        assert_eq!(state.status, PomodoroStatus::Running);
        assert_eq!(state.phase, PomodoroPhase::ShortBreak);
        assert_eq!(state.remaining_at(at(25 * 60 + 60), &cfg), 4 * 60);
    }

    #[test]
    fn reset_returns_to_a_fresh_set_and_stop_rearms_the_phase() {
        let cfg = config();
        let mut state = PomodoroState::armed(&cfg);
        state.start(&cfg, at(0), Some(TaskId::new()));
        state.skip(&cfg, at(5));
        state.stop(&cfg);
        assert_eq!(state.phase, PomodoroPhase::ShortBreak);
        assert_eq!(state.remaining_secs, 5 * 60);
        assert_eq!(state.status, PomodoroStatus::Idle);
        state.reset(&cfg);
        assert_eq!(state, PomodoroState::armed(&cfg));
    }

    #[test]
    fn pause_and_long_resume_keeps_the_phase_total_for_progress() {
        let cfg = config();
        let mut state = PomodoroState::armed(&cfg);
        state.start(&cfg, at(0), None);
        state.pause(at(5 * 60));
        // Resume an hour later: the bar must still span the full 25 minutes,
        // not just the resumed segment.
        state.start(&cfg, at(65 * 60), None);
        assert_eq!(state.phase_total_secs(&cfg), 25 * 60);
        assert_eq!(state.remaining_at(at(70 * 60), &cfg), 15 * 60);
        assert!(
            (state.progress_at(at(70 * 60), &cfg) - 0.4).abs() < 0.001,
            "{}",
            state.progress_at(at(70 * 60), &cfg)
        );
    }

    #[test]
    fn skipping_while_idle_does_not_advance() {
        let cfg = config();
        let mut state = PomodoroState::armed(&cfg);
        state.skip(&cfg, at(10));
        assert_eq!(state, PomodoroState::armed(&cfg));
    }

    #[test]
    fn config_validation_bounds_every_knob() {
        let mut cfg = config();
        cfg.focus_min = 0;
        assert!(cfg.validate().is_err());
        cfg.focus_min = 25;
        cfg.cycles_before_long_break = 0;
        assert!(cfg.validate().is_err());
    }
}
