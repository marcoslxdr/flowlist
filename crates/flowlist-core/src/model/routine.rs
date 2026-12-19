//! Daily routines: habits that can need more than one check per day.
//!
//! A routine such as "brush teeth, 3× a day" is not a task series: completing
//! one check must not spawn tomorrow's occurrence by itself. Instead the
//! routine carries the checks the user already ticked, bucketed by local
//! date, and derives today's progress, completion and streak from that log.
//! A new day starts empty automatically because the bucket key changes.

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::RoutineId;
use crate::time::now;

/// The most checks a routine can ask for in one day. Twelve covers realistic
/// habits ("take a glass of water" hourly lists) without turning the editor
/// into a numeric free-for-all.
pub const MAX_CHECKS_PER_DAY: u32 = 12;

/// Weekday mask bits, Monday first: bit 0 is Monday, bit 6 is Sunday.
pub const EVERY_DAY: u8 = 0b111_1111;

/// The routine's progress on one local date.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineStatus {
    /// Local date the status describes (`YYYY-MM-DD`).
    pub date: String,
    /// Checks expected that day — 0 when the routine is not scheduled.
    pub target: u32,
    /// Effective checks done, clamped to `target` for display.
    pub done: u32,
    /// Checks still missing that day.
    pub remaining: u32,
    /// Whether the routine runs on that date at all.
    pub scheduled: bool,
    /// Whether every expected check for that date is done.
    pub complete: bool,
    /// Consecutive completed scheduled days ending today (or yesterday when
    /// today is still in progress). Unscheduled days do not break a streak.
    pub streak: u32,
    /// Longest run of completed scheduled days up to and including `date`.
    pub best_streak: u32,
    /// Scheduled days completed within the last 30 calendar days
    /// (including `date`).
    pub recent_completed: u32,
    /// Scheduled days within those 30 calendar days.
    pub recent_scheduled: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Routine {
    pub id: RoutineId,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    /// Checks expected on each scheduled day, 1..=12.
    #[serde(default = "default_checks_per_day")]
    pub checks_per_day: u32,
    /// Weekday mask, Monday first (bit 0). Never zero for a valid routine.
    #[serde(default = "every_day")]
    pub weekdays: u8,
    /// First scheduled date; `None` starts immediately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_date: Option<NaiveDate>,
    /// Last scheduled date; `None` never ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_date: Option<NaiveDate>,
    /// Paused routines keep their history but expect nothing.
    #[serde(default = "default_true")]
    pub active: bool,
    /// Check instants bucketed by local date (`YYYY-MM-DD`).
    #[serde(default)]
    pub checks: BTreeMap<String, Vec<DateTime<Utc>>>,
    #[serde(default = "now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "now")]
    pub updated_at: DateTime<Utc>,
}

fn default_checks_per_day() -> u32 {
    1
}

fn every_day() -> u8 {
    EVERY_DAY
}

fn default_true() -> bool {
    true
}

/// The bucket key for a local date.
pub fn date_key(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// Parse a `YYYY-MM-DD` bucket key back into a date.
pub fn parse_date_key(key: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(key, "%Y-%m-%d").ok()
}

impl Routine {
    pub fn new(title: impl Into<String>) -> Self {
        let at = now();
        Self {
            id: RoutineId::new(),
            title: title.into(),
            notes: String::new(),
            checks_per_day: 1,
            weekdays: EVERY_DAY,
            start_date: None,
            end_date: None,
            active: true,
            checks: BTreeMap::new(),
            created_at: at,
            updated_at: at,
        }
    }

    /// Whether the routine runs on `date`, ignoring how many checks it has.
    pub fn is_scheduled_on(&self, date: NaiveDate) -> bool {
        if !self.active {
            return false;
        }
        if self.start_date.is_some_and(|start| date < start) {
            return false;
        }
        if self.end_date.is_some_and(|end| date > end) {
            return false;
        }
        let bit = 1u8 << date.weekday().num_days_from_monday();
        self.weekdays & bit != 0
    }

    /// Raw stored checks for `date`, unclamped (lowering the daily target
    /// later does not rewrite history).
    pub fn raw_checks_on(&self, date: NaiveDate) -> usize {
        self.checks.get(&date_key(date)).map_or(0, Vec::len)
    }

    /// Checks that count toward `date`: zero when unscheduled, otherwise the
    /// stored checks clamped to the target.
    pub fn checks_on(&self, date: NaiveDate) -> u32 {
        if !self.is_scheduled_on(date) {
            return 0;
        }
        (self.raw_checks_on(date) as u32).min(self.checks_per_day)
    }

    pub fn is_complete_on(&self, date: NaiveDate) -> bool {
        self.is_scheduled_on(date) && self.checks_on(date) >= self.checks_per_day
    }

    /// Record one more check on `date`. Returns the effective count after the
    /// check; checking a completed or unscheduled day changes nothing.
    pub fn check(&mut self, date: NaiveDate, at: DateTime<Utc>) -> u32 {
        if self.is_complete_on(date) || !self.is_scheduled_on(date) {
            return self.checks_on(date);
        }
        self.checks.entry(date_key(date)).or_default().push(at);
        self.updated_at = at;
        self.checks_on(date)
    }

    /// Remove the most recent check on `date`. Returns what remains.
    pub fn uncheck(&mut self, date: NaiveDate) -> u32 {
        let key = date_key(date);
        if let Some(list) = self.checks.get_mut(&key) {
            list.pop();
            if list.is_empty() {
                self.checks.remove(&key);
            }
        }
        self.updated_at = now();
        self.checks_on(date)
    }

    /// Set the effective checks on `date` to `count` (clamped to the target),
    /// trimming or padding the stored log. Padding stamps the extra checks
    /// at `at`, so a dot-by-dot editor and an undo both stay honest.
    pub fn set_checks(&mut self, date: NaiveDate, count: u32, at: DateTime<Utc>) -> u32 {
        let target = if self.is_scheduled_on(date) {
            count.min(self.checks_per_day)
        } else {
            0
        };
        let key = date_key(date);
        let list = self.checks.entry(key.clone()).or_default();
        list.truncate(target as usize);
        while list.len() < target as usize {
            list.push(at);
        }
        if list.is_empty() {
            self.checks.remove(&key);
        }
        self.updated_at = at;
        self.checks_on(date)
    }

    /// Consecutive completed scheduled days. The run ends today when today
    /// is complete, otherwise yesterday — an in-progress today does not
    /// break the streak yet. Unscheduled days are skipped, not failures.
    pub fn streak(&self, today: NaiveDate) -> u32 {
        let mut cursor = if self.is_complete_on(today) {
            today
        } else {
            match today.pred_opt() {
                Some(yesterday) => yesterday,
                None => return 0,
            }
        };
        let mut streak = 0u32;
        // A little over ten years of daily history is a generous ceiling and
        // keeps a malformed log from looping forever.
        for _ in 0..4_000 {
            if !self.is_scheduled_on(cursor) {
                cursor = match cursor.pred_opt() {
                    Some(day) => day,
                    None => break,
                };
                // Unscheduled days before the routine started are the floor.
                if self.start_date.is_some_and(|start| cursor < start) {
                    break;
                }
                continue;
            }
            if !self.is_complete_on(cursor) {
                break;
            }
            streak += 1;
            cursor = match cursor.pred_opt() {
                Some(day) => day,
                None => break,
            };
        }
        streak
    }

    /// Longest run of consecutive completed scheduled days up to `up_to`.
    /// Unscheduled days neither extend nor break a run, mirroring `streak`.
    pub fn best_streak(&self, up_to: NaiveDate) -> u32 {
        let mut best = 0u32;
        let mut run = 0u32;
        let mut cursor = up_to;
        for _ in 0..4_000 {
            if self.start_date.is_some_and(|start| cursor < start) {
                break;
            }
            if self.is_scheduled_on(cursor) {
                if self.is_complete_on(cursor) {
                    run += 1;
                    best = best.max(run);
                } else {
                    run = 0;
                }
            }
            match cursor.pred_opt() {
                Some(day) => cursor = day,
                None => break,
            }
        }
        best
    }

    /// `(completed, scheduled)` over the last `days` calendar days ending
    /// `up_to` inclusive — the denominator for a recent completion rate.
    pub fn recent_completion(&self, up_to: NaiveDate, days: u32) -> (u32, u32) {
        let (mut completed, mut scheduled) = (0u32, 0u32);
        let mut cursor = up_to;
        for _ in 0..days {
            if self.is_scheduled_on(cursor) {
                scheduled += 1;
                if self.is_complete_on(cursor) {
                    completed += 1;
                }
            }
            match cursor.pred_opt() {
                Some(day) => cursor = day,
                None => break,
            }
        }
        (completed, scheduled)
    }

    pub fn status_on(&self, date: NaiveDate) -> RoutineStatus {
        let scheduled = self.is_scheduled_on(date);
        let target = if scheduled { self.checks_per_day } else { 0 };
        let done = self.checks_on(date);
        let (recent_completed, recent_scheduled) = self.recent_completion(date, 30);
        RoutineStatus {
            date: date_key(date),
            target,
            done,
            remaining: target.saturating_sub(done),
            scheduled,
            complete: scheduled && done >= target && target > 0,
            streak: self.streak(date),
            best_streak: self.best_streak(date),
            recent_completed,
            recent_scheduled,
        }
    }

    /// Validation shared by the command engine and `Db::validate`.
    pub fn validate(&self) -> Result<(), String> {
        if self.title.trim().is_empty() {
            return Err("routine title cannot be empty".to_string());
        }
        if !(1..=MAX_CHECKS_PER_DAY).contains(&self.checks_per_day) {
            return Err(format!(
                "routine checks per day must be within 1–{MAX_CHECKS_PER_DAY}"
            ));
        }
        if self.weekdays & EVERY_DAY == 0 {
            return Err("routine must run on at least one weekday".to_string());
        }
        if let (Some(start), Some(end)) = (self.start_date, self.end_date)
            && end < start
        {
            return Err("routine end date is before its start date".to_string());
        }
        for (day, stamps) in &self.checks {
            if parse_date_key(day).is_none() {
                return Err(format!("routine check bucket “{day}” is not a date"));
            }
            if stamps.len() > MAX_CHECKS_PER_DAY as usize {
                return Err(format!(
                    "routine has more than {MAX_CHECKS_PER_DAY} checks on {day}"
                ));
            }
        }
        Ok(())
    }
}

/// Today's statuses for every routine scheduled on `date`, in creation order
/// (ULIDs sort by creation time, so the map order is already the list order).
/// Shared by the GUI perspective, the island, the CLI and MCP.
pub fn statuses_on<'a>(
    routines: impl IntoIterator<Item = &'a Routine>,
    date: NaiveDate,
) -> Vec<(&'a Routine, RoutineStatus)> {
    routines
        .into_iter()
        .filter(|routine| routine.is_scheduled_on(date))
        .map(|routine| {
            let status = routine.status_on(date);
            (routine, status)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn day(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn at(year: i32, month: u32, day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, 9, 0, 0).unwrap()
    }

    #[test]
    fn multiple_checks_per_day_complete_only_at_target() {
        let mut routine = Routine::new("Brush teeth");
        routine.checks_per_day = 3;
        let today = day(2026, 12, 11);
        assert_eq!(routine.check(today, at(2026, 12, 11)), 1);
        assert!(!routine.is_complete_on(today));
        assert_eq!(routine.check(today, at(2026, 12, 11)), 2);
        assert_eq!(routine.check(today, at(2026, 12, 11)), 3);
        assert!(routine.is_complete_on(today));
        // A fourth check on a completed day changes nothing.
        assert_eq!(routine.check(today, at(2026, 12, 11)), 3);
        assert_eq!(routine.raw_checks_on(today), 3);
        let status = routine.status_on(today);
        assert_eq!(status.remaining, 0);
        assert!(status.complete);
    }

    #[test]
    fn a_new_day_starts_empty_and_uncheck_steps_back() {
        let mut routine = Routine::new("Shower");
        routine.checks_per_day = 2;
        let monday = day(2026, 12, 7);
        let tuesday = day(2026, 12, 8);
        routine.check(monday, at(2026, 12, 7));
        routine.check(monday, at(2026, 12, 7));
        assert!(routine.is_complete_on(monday));
        assert_eq!(routine.checks_on(tuesday), 0);
        assert!(!routine.is_complete_on(tuesday));
        assert_eq!(routine.uncheck(monday), 1);
        assert!(!routine.is_complete_on(monday));
    }

    #[test]
    fn streak_skips_unscheduled_days_but_not_missed_scheduled_days() {
        let mut routine = Routine::new("Train");
        routine.weekdays = (1 << 0) | (1 << 2) | (1 << 4); // Mon, Wed, Fri
        for date in [day(2026, 12, 7), day(2026, 12, 9), day(2026, 12, 11)] {
            routine.set_checks(date, 1, at(2026, 12, 11));
        }
        // Friday 11th complete, Wednesday 9th complete, Tuesday unscheduled,
        // Monday 7th complete: a streak of three scheduled days.
        assert_eq!(routine.streak(day(2026, 12, 11)), 3);
        // Saturday is unscheduled; the streak still reads the same.
        assert_eq!(routine.streak(day(2026, 12, 12)), 3);
        // Missing Monday breaks the backwards run from Friday.
        routine.set_checks(day(2026, 12, 7), 0, at(2026, 12, 11));
        assert_eq!(routine.streak(day(2026, 12, 11)), 2);
    }

    #[test]
    fn an_in_progress_today_does_not_break_the_streak_yet() {
        let mut routine = Routine::new("Read");
        let yesterday = day(2026, 12, 10);
        let today = day(2026, 12, 11);
        routine.set_checks(yesterday, 1, at(2026, 12, 10));
        assert_eq!(routine.streak(today), 1);
    }

    #[test]
    fn paused_and_out_of_range_routines_expect_nothing() {
        let mut routine = Routine::new("Meditate");
        routine.start_date = Some(day(2026, 12, 10));
        routine.end_date = Some(day(2026, 12, 20));
        assert!(!routine.is_scheduled_on(day(2026, 12, 9)));
        assert!(routine.is_scheduled_on(day(2026, 12, 10)));
        assert!(!routine.is_scheduled_on(day(2026, 12, 21)));
        routine.active = false;
        let status = routine.status_on(day(2026, 12, 11));
        assert!(!status.scheduled);
        assert_eq!(status.target, 0);
    }

    #[test]
    fn best_streak_and_recent_completion_survive_a_missed_day() {
        let mut routine = Routine::new("Read");
        // Complete Dec 1-3 and Dec 5-6 (miss the 4th), viewed on Dec 6.
        for date in [
            day(2026, 12, 1),
            day(2026, 12, 2),
            day(2026, 12, 3),
            day(2026, 12, 5),
            day(2026, 12, 6),
        ] {
            routine.set_checks(date, 1, at(2026, 12, 6));
        }
        let status = routine.status_on(day(2026, 12, 6));
        assert_eq!(status.streak, 2);
        assert_eq!(status.best_streak, 3);
        assert_eq!(status.recent_completed, 5);
        // Every day is scheduled, so the 30-day window counts 30 days.
        assert_eq!(status.recent_scheduled, 30);
        assert_eq!(routine.recent_completion(day(2026, 12, 6), 3), (2, 3));
    }

    #[test]
    fn validation_rejects_empty_title_zero_days_and_bad_range() {
        let mut routine = Routine::new("  ");
        assert!(routine.validate().is_err());
        routine.title = "Run".to_string();
        routine.weekdays = 0;
        assert!(routine.validate().is_err());
        routine.weekdays = EVERY_DAY;
        routine.checks_per_day = 0;
        assert!(routine.validate().is_err());
        routine.checks_per_day = 2;
        routine.start_date = Some(day(2026, 12, 11));
        routine.end_date = Some(day(2026, 12, 10));
        assert!(routine.validate().is_err());
    }

    #[test]
    fn lowering_the_target_clamps_display_without_rewriting_history() {
        let mut routine = Routine::new("Water");
        routine.checks_per_day = 3;
        let today = day(2026, 12, 11);
        for _ in 0..3 {
            routine.check(today, at(2026, 12, 11));
        }
        routine.checks_per_day = 2;
        assert_eq!(routine.checks_on(today), 2);
        assert_eq!(routine.raw_checks_on(today), 3);
        assert!(routine.is_complete_on(today));
    }
}
