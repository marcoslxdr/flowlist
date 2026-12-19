//! Routines and Pomodoro panels.
//!
//! Both surfaces are thin: every mutation is a `Command` executed through
//! the shared store (so checks and timer transitions are undoable and the
//! CLI/MCP see the same state), and every number on screen is derived from
//! the library by `flowlist-core` — checks-per-day progress, streaks and the
//! countdown alike. Nothing here keeps a second copy of the truth.

use chrono::NaiveDate;
use gpui::{Context, IntoElement, div, prelude::*, px};

use flowlist_core::command::{Command, NewRoutine, RoutinePatch};
use flowlist_core::ids::RoutineId;
use flowlist_core::model::routine::{MAX_CHECKS_PER_DAY, statuses_on};
use flowlist_core::model::{PomodoroConfig, PomodoroStatus};
use flowlist_core::time::{local_date, now, weekday_short};

use super::icons::Icon;
use super::theme::Theme;
use super::widgets;
use super::{FlowlistApp, FocusArea};

fn routine_days_label(mask: u8) -> String {
    use chrono::Weekday;
    if mask == flowlist_core::model::routine::EVERY_DAY {
        return "Every day".to_string();
    }
    let days = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];
    days.into_iter()
        .enumerate()
        .filter(|(index, _)| mask & (1u8 << index) != 0)
        .map(|(_, day)| weekday_short(day))
        .collect::<Vec<_>>()
        .join(" ")
}

impl FlowlistApp {
    /// File the inline "new routine" title (Enter in the field, or the Add
    /// button). Keeps the draft checks-per-day chosen by the stepper.
    pub(super) fn commit_routine_title(&mut self, cx: &mut Context<Self>) {
        let title = self.routine_title.text().trim().to_string();
        self.focus = FocusArea::Content;
        if title.is_empty() {
            cx.notify();
            return;
        }
        let mut routine = NewRoutine::new(title);
        routine.checks_per_day = self.routine_draft_checks.clamp(1, MAX_CHECKS_PER_DAY);
        if self.execute(Command::CreateRoutine(routine)).is_some() {
            self.routine_title.clear();
            self.routine_draft_checks = 1;
        }
        cx.notify();
    }

    /// Advance the pomodoro when its phase has run out. Called from the
    /// one-second poll; executing `PomodoroTick` only when due keeps the
    /// history free of per-second snapshots. While the Pomodoro panel is
    /// showing, also repaint so the countdown moves.
    pub(super) fn tick_pomodoro(&mut self, cx: &mut Context<Self>) {
        let at = now();
        let (running, due) = {
            let db = self.store.db();
            let running = db.pomodoro.status == PomodoroStatus::Running;
            let due = running && db.pomodoro.remaining_at(at, &db.settings.pomodoro) == 0;
            (running, due)
        };
        if due {
            self.execute(Command::PomodoroTick);
            cx.notify();
        } else if running {
            // The countdown lives in the Pomodoro panel and the status bar;
            // repainting once a second while it runs keeps both honest.
            cx.notify();
        }
    }

    /// Keyboard route for the two focus panels, which have no task list:
    /// Pomodoro — `space` start/pause/resume, `s` skip phase. Routines —
    /// `j`/`k` move, `space` check once more, `backspace` step back, `e`
    /// edit, `[`/`]` step the viewed day, `t` back to today. Returns false
    /// for keys the normal handling should still see.
    pub(super) fn handle_focus_panel_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        use super::View;
        use flowlist_core::model::BuiltinPerspective;
        match self.view {
            View::Builtin(BuiltinPerspective::Pomodoro) => {
                let status = self.store.db().pomodoro.status;
                match key {
                    "space" => {
                        let command = match status {
                            PomodoroStatus::Running => Command::PomodoroPause,
                            PomodoroStatus::Paused => Command::PomodoroResume,
                            PomodoroStatus::Idle | PomodoroStatus::Finished => {
                                Command::PomodoroStart { task: None }
                            }
                        };
                        self.execute(command);
                        cx.notify();
                        true
                    }
                    "s" if matches!(status, PomodoroStatus::Running | PomodoroStatus::Paused) => {
                        self.execute(Command::PomodoroSkip);
                        cx.notify();
                        true
                    }
                    _ => false,
                }
            }
            View::Builtin(BuiltinPerspective::Routines) => {
                let today = local_date(now());
                if self.routine_view_date > today {
                    self.routine_view_date = today;
                }
                let date = self.routine_view_date;
                match key {
                    "[" => {
                        if let Some(prev) = date.pred_opt() {
                            self.routine_view_date = prev;
                        }
                        cx.notify();
                        true
                    }
                    "]" if date < today => {
                        if let Some(next) = date.succ_opt() {
                            self.routine_view_date = next;
                        }
                        cx.notify();
                        true
                    }
                    "t" => {
                        self.routine_view_date = today;
                        cx.notify();
                        true
                    }
                    "j" | "down" | "k" | "up" | "space" | "backspace" | "delete" | "e"
                    | "enter" | "return" => {
                        let ids: Vec<RoutineId> = {
                            let db = self.store.db();
                            statuses_on(db.routines.values(), date)
                                .into_iter()
                                .map(|(routine, _)| routine.id.clone())
                                .collect()
                        };
                        if ids.is_empty() {
                            return true;
                        }
                        if self.routine_cursor >= ids.len() {
                            self.routine_cursor = ids.len() - 1;
                        }
                        let id = ids[self.routine_cursor].clone();
                        match key {
                            "j" | "down" => {
                                self.routine_cursor = (self.routine_cursor + 1).min(ids.len() - 1);
                            }
                            "k" | "up" => {
                                self.routine_cursor = self.routine_cursor.saturating_sub(1);
                            }
                            "space" => {
                                self.execute(Command::CheckRoutine { id, date });
                            }
                            "enter" | "return" | "e" => {
                                self.open_routine_edit(id, cx);
                                return true;
                            }
                            "backspace" | "delete" => {
                                self.execute(Command::UncheckRoutine { id, date });
                            }
                            _ => {}
                        }
                        cx.notify();
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Open the inline editor for one routine on the Routines panel.
    pub(super) fn open_routine_edit(&mut self, id: RoutineId, cx: &mut Context<Self>) {
        let Some(routine) = self.store.db().routines.get(&id).cloned() else {
            return;
        };
        let fmt_date = |date: Option<NaiveDate>| {
            date.map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_default()
        };
        self.routine_edit_title = super::text::TextBuffer::new(routine.title.clone());
        self.routine_edit_notes = super::text::TextBuffer::new(routine.notes.clone());
        self.routine_edit_start = super::text::TextBuffer::new(fmt_date(routine.start_date));
        self.routine_edit_end = super::text::TextBuffer::new(fmt_date(routine.end_date));
        self.routine_edit_checks = routine.checks_per_day;
        self.routine_edit_weekdays = routine.weekdays;
        self.routine_edit_field = 0;
        self.editing_routine = Some(id);
        self.focus = FocusArea::RoutineEdit;
        cx.notify();
    }

    /// Save the inline routine editor as one undoable `UpdateRoutine`.
    pub(super) fn commit_routine_edit(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.editing_routine.clone() else {
            return;
        };
        let title = self.routine_edit_title.text().trim().to_string();
        if title.is_empty() {
            self.toast = Some("Routine title cannot be empty".to_string());
            cx.notify();
            return;
        }
        if self.routine_edit_weekdays == 0 {
            self.toast = Some("A routine must run on at least one day".to_string());
            cx.notify();
            return;
        }
        let parse_bound = |label: &str, text: &str| -> Result<Option<NaiveDate>, String> {
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .map(Some)
                .map_err(|_| format!("{label} must be YYYY-MM-DD or blank"))
        };
        let start = match parse_bound("Start date", self.routine_edit_start.text()) {
            Ok(value) => value,
            Err(message) => {
                self.toast = Some(message);
                cx.notify();
                return;
            }
        };
        let end = match parse_bound("End date", self.routine_edit_end.text()) {
            Ok(value) => value,
            Err(message) => {
                self.toast = Some(message);
                cx.notify();
                return;
            }
        };
        if let (Some(start), Some(end)) = (start, end)
            && end < start
        {
            self.toast = Some("Routine end date is before its start date".to_string());
            cx.notify();
            return;
        }
        let mut patch = RoutinePatch::default();
        patch.title = Some(title);
        patch.notes = Some(self.routine_edit_notes.text().trim().to_string());
        patch.checks_per_day = Some(self.routine_edit_checks.clamp(1, MAX_CHECKS_PER_DAY));
        patch.weekdays = Some(self.routine_edit_weekdays);
        patch.start_date = Some(start);
        patch.end_date = Some(end);
        if self.execute(Command::UpdateRoutine { id, patch }).is_some() {
            self.editing_routine = None;
            self.focus = FocusArea::Content;
        }
        cx.notify();
    }

    fn set_routine_checks(
        &mut self,
        id: RoutineId,
        date: NaiveDate,
        count: u32,
        cx: &mut Context<Self>,
    ) {
        self.execute(Command::SetRoutineChecks { id, date, count });
        cx.notify();
    }

    fn pomodoro_config_dispatch(&mut self, config: PomodoroConfig, cx: &mut Context<Self>) {
        self.execute(Command::PomodoroSetConfig { config });
        cx.notify();
    }

    pub(super) fn render_routines(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let today = local_date(now());
        if self.routine_view_date > today {
            self.routine_view_date = today;
        }
        let view_date = self.routine_view_date;
        let viewing_today = view_date == today;
        let (scheduled_snapshot, other_snapshot) = {
            let db = self.store.db();
            let scheduled: Vec<_> = statuses_on(db.routines.values(), view_date)
                .into_iter()
                .map(|(routine, status)| (routine.clone(), status))
                .collect();
            let others: Vec<_> = db
                .routines
                .values()
                .filter(|routine| !routine.is_scheduled_on(view_date))
                .map(|routine| (routine.clone(), routine.status_on(view_date)))
                .collect();
            (scheduled, others)
        };
        if self.routine_cursor >= scheduled_snapshot.len() && !scheduled_snapshot.is_empty() {
            self.routine_cursor = scheduled_snapshot.len() - 1;
        }
        let cursor = self.routine_cursor;
        let done_slots: u32 = scheduled_snapshot.iter().map(|(_, s)| s.done).sum();
        let target_slots: u32 = scheduled_snapshot.iter().map(|(_, s)| s.target).sum();
        let complete_count = scheduled_snapshot
            .iter()
            .filter(|(_, s)| s.complete)
            .count();

        let form = div()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(theme.border_soft)
            .child(
                div()
                    .id("routine-title-field")
                    .flex_1()
                    .min_w_0()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.focus = FocusArea::RoutineTitle;
                        cx.notify();
                    }))
                    .child(widgets::text_field(
                        theme,
                        &self.routine_title,
                        "New routine — e.g. Brush teeth",
                        self.focus == FocusArea::RoutineTitle,
                    )),
            )
            .child(
                div()
                    .id("routine-times-minus")
                    .child(widgets::button(theme, "−", false))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.routine_draft_checks =
                            this.routine_draft_checks.saturating_sub(1).max(1);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.text_dim)
                    .child(format!("{}× / day", self.routine_draft_checks)),
            )
            .child(
                div()
                    .id("routine-times-plus")
                    .child(widgets::button(theme, "+", false))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.routine_draft_checks =
                            (this.routine_draft_checks + 1).min(MAX_CHECKS_PER_DAY);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("routine-add")
                    .child(widgets::button(theme, "Add routine", true))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.commit_routine_title(cx);
                    })),
            );

        let mut column = div()
            .flex()
            .flex_col()
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .pt_4()
                    .pb_2()
                    .child(
                        div()
                            .id("routine-date-prev")
                            .child(widgets::button(theme, "‹", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(prev) = this.routine_view_date.pred_opt() {
                                    this.routine_view_date = prev;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(if viewing_today {
                                "Today".to_string()
                            } else {
                                view_date.format("%a, %d %b %Y").to_string()
                            }),
                    )
                    .child(
                        div()
                            .id("routine-date-next")
                            .child(widgets::button(theme, "›", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let today = local_date(now());
                                if this.routine_view_date < today
                                    && let Some(next) = this.routine_view_date.succ_opt()
                                {
                                    this.routine_view_date = next;
                                }
                                cx.notify();
                            })),
                    )
                    .when(!viewing_today, |this| {
                        this.child(
                            div()
                                .id("routine-date-today")
                                .child(widgets::button(theme, "Today", false))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.routine_view_date = local_date(now());
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text_dim)
                            .child(format!(
                                "{done_slots}/{target_slots} checks · {complete_count}/{} routines complete",
                                scheduled_snapshot.len()
                            )),
                    ),
            )
            .when(viewing_today, |this| this.child(form))
            .when(viewing_today, |this| {
                this.child(
                    div()
                        .px_4()
                        .pt_2()
                        .text_xs()
                        .text_color(theme.text_faint)
                        .child("j/k move · space check · backspace step back · e edit · [ ] step days"),
                )
            })
            .when(!viewing_today, |this| {
                this.child(
                    div()
                        .px_4()
                        .pb_3()
                        .text_xs()
                        .text_color(theme.text_faint)
                        .child(
                            "Backfilling this day — dots, j/k + space and the editor write to it. [ and ] step days.",
                        ),
                )
            });

        if scheduled_snapshot.is_empty() {
            column = column.child(
                div()
                    .px_4()
                    .py_6()
                    .text_sm()
                    .text_color(theme.text_faint)
                    .child(if viewing_today {
                        "No routines run today. Add one above — try “Brush teeth” with 3 checks a day."
                            .to_string()
                    } else {
                        "No routines run on this day.".to_string()
                    }),
            );
        }

        for (row_index, (routine, status)) in scheduled_snapshot.iter().enumerate() {
            let mut dots = div().flex().items_center().gap_1().flex_shrink_0();
            for index in 0..status.target {
                let filled = index < status.done;
                let routine_id = routine.id.clone();
                let done = status.done;
                dots = dots.child(
                    div()
                        .id(gpui::ElementId::Name(
                            format!("routine-{}-dot-{index}", routine.id.short()).into(),
                        ))
                        .size(px(26.))
                        .rounded_full()
                        .border_1()
                        .border_color(if filled {
                            theme.accent
                        } else {
                            theme.text_faint.opacity(0.6)
                        })
                        .bg(if filled { theme.accent } else { theme.clear })
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let count = if done == index + 1 { index } else { index + 1 };
                            this.routine_cursor = row_index;
                            this.set_routine_checks(routine_id.clone(), view_date, count, cx);
                        }))
                        .when(filled, |this| {
                            this.child(super::icons::icon(Icon::Check, 13.0, theme.bg))
                        }),
                );
            }

            let pause_id = routine.id.clone();
            let edit_id = routine.id.clone();
            let delete_id = routine.id.clone();
            let title_color = if status.complete {
                theme.text_dim
            } else {
                theme.text
            };
            column = column.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .bg(if row_index == cursor {
                        theme.accent_soft
                    } else {
                        theme.clear
                    })
                    .child(dots)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(title_color)
                                    .when(status.complete, |this| this.line_through())
                                    .child(routine.title.clone()),
                            )
                            .child(div().text_xs().text_color(theme.text_faint).child(format!(
                                "{} · {} · streak {} · best {} · 30d {}%",
                                routine_days_label(routine.weekdays),
                                if routine.checks_per_day == 1 {
                                    "1 check a day".to_string()
                                } else {
                                    format!("{} checks a day", routine.checks_per_day)
                                },
                                status.streak,
                                status.best_streak,
                                if status.recent_scheduled > 0 {
                                    status.recent_completed * 100 / status.recent_scheduled
                                } else {
                                    0
                                }
                            )))
                            .child({
                                // Last 14 days ending on the viewed day:
                                // filled = complete, soft = part-done,
                                // outline = missed, faint = not scheduled.
                                let mut strip = div().flex().items_center().gap_1().mt_1();
                                let mut day = view_date;
                                let mut days = vec![day];
                                for _ in 1..14 {
                                    match day.pred_opt() {
                                        Some(prev) => {
                                            day = prev;
                                            days.push(day);
                                        }
                                        None => break,
                                    }
                                }
                                for day in days.iter().rev() {
                                    let day = *day;
                                    let (bg, border) = if !routine.is_scheduled_on(day) {
                                        (theme.border_soft, theme.border_soft)
                                    } else if routine.is_complete_on(day) {
                                        (theme.accent, theme.accent)
                                    } else if routine.checks_on(day) > 0 {
                                        (theme.accent_soft, theme.accent)
                                    } else {
                                        (theme.clear, theme.text_faint.opacity(0.6))
                                    };
                                    strip = strip.child(
                                        div()
                                            .size(px(8.))
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(border)
                                            .bg(bg),
                                    );
                                }
                                strip
                            }),
                    )
                    .when(status.complete, |this| {
                        this.child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_full()
                                .bg(theme.accent_soft)
                                .text_xs()
                                .text_color(theme.accent)
                                .child("Done today"),
                        )
                    })
                    .child(
                        div()
                            .id(gpui::ElementId::Name(
                                format!("routine-{}-edit", routine.id.short()).into(),
                            ))
                            .child(widgets::button(theme, "Edit", false))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_routine_edit(edit_id.clone(), cx);
                            })),
                    )
                    .child(
                        div()
                            .id(gpui::ElementId::Name(
                                format!("routine-{}-pause", routine.id.short()).into(),
                            ))
                            .child(widgets::button(theme, "Pause", false))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut patch = RoutinePatch::default();
                                patch.active = Some(false);
                                this.execute(Command::UpdateRoutine {
                                    id: pause_id.clone(),
                                    patch,
                                });
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id(gpui::ElementId::Name(
                                format!("routine-{}-delete", routine.id.short()).into(),
                            ))
                            .child(widgets::button(theme, "Delete", false))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.execute(Command::DeleteRoutine {
                                    id: delete_id.clone(),
                                });
                                cx.notify();
                            })),
                    ),
            );
            if self.editing_routine.as_ref() == Some(&routine.id) {
                column = column.child(self.render_routine_editor(cx));
            }
        }

        if !other_snapshot.is_empty() {
            column = column.child(
                div()
                    .px_4()
                    .pt_4()
                    .pb_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_faint)
                    .child("Other routines"),
            );
            for routine in other_snapshot.iter().map(|(routine, _)| routine) {
                let state = if routine.active {
                    if viewing_today {
                        "not today".to_string()
                    } else {
                        "not on this day".to_string()
                    }
                } else {
                    "paused".to_string()
                };
                let resume_id = routine.id.clone();
                let edit_id = routine.id.clone();
                let delete_id = routine.id.clone();
                let active = routine.active;
                column = column.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme.text_dim)
                                        .child(routine.title.clone()),
                                )
                                .child(div().text_xs().text_color(theme.text_faint).child(
                                    format!(
                                        "{} · {} · {} · streak {}",
                                        state,
                                        routine_days_label(routine.weekdays),
                                        if routine.checks_per_day == 1 {
                                            "1 check a day".to_string()
                                        } else {
                                            format!("{} checks a day", routine.checks_per_day)
                                        },
                                        routine.streak(view_date)
                                    ),
                                )),
                        )
                        .child(
                            div()
                                .id(gpui::ElementId::Name(
                                    format!("routine-{}-edit", routine.id.short()).into(),
                                ))
                                .child(widgets::button(theme, "Edit", false))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_routine_edit(edit_id.clone(), cx);
                                })),
                        )
                        .child(
                            div()
                                .id(gpui::ElementId::Name(
                                    format!("routine-{}-resume", routine.id.short()).into(),
                                ))
                                .child(widgets::button(
                                    theme,
                                    if active { "Pause" } else { "Resume" },
                                    false,
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut patch = RoutinePatch::default();
                                    patch.active = Some(!active);
                                    this.execute(Command::UpdateRoutine {
                                        id: resume_id.clone(),
                                        patch,
                                    });
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id(gpui::ElementId::Name(
                                    format!("routine-{}-delete", routine.id.short()).into(),
                                ))
                                .child(widgets::button(theme, "Delete", false))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.execute(Command::DeleteRoutine {
                                        id: delete_id.clone(),
                                    });
                                    cx.notify();
                                })),
                        ),
                );
                if self.editing_routine.as_ref() == Some(&routine.id) {
                    column = column.child(self.render_routine_editor(cx));
                }
            }
        }

        div()
            .id("routines-scroll")
            .h_full()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.focus_scroll)
            .child(column)
    }

    /// Inline editor under a routine row: title, notes, checks per day,
    /// weekday chips and start/end bounds. One undoable `UpdateRoutine`
    /// on save; Enter saves, Esc cancels, Tab moves between fields.
    fn render_routine_editor(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let field = |cx: &mut Context<Self>,
                     id: &'static str,
                     index: usize,
                     buffer: &super::text::TextBuffer,
                     placeholder: &'static str,
                     focused: bool| {
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.focus = FocusArea::RoutineEdit;
                    this.routine_edit_field = index;
                    cx.notify();
                }))
                .child(widgets::text_field(theme, buffer, placeholder, focused))
        };

        let mut weekday_chips = div().flex().items_center().gap_1();
        for (index, day) in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
            .into_iter()
            .enumerate()
        {
            let bit = 1u8 << index;
            let active = self.routine_edit_weekdays & bit != 0;
            weekday_chips = weekday_chips.child(
                div()
                    .id(gpui::ElementId::Name(
                        format!("routine-edit-day-{index}").into(),
                    ))
                    .child(widgets::button(theme, day, active))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let next = this.routine_edit_weekdays ^ bit;
                        if next != 0 {
                            this.routine_edit_weekdays = next;
                        }
                        cx.notify();
                    })),
            );
        }

        div()
            .id("routine-editor")
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(theme.border_soft)
            .bg(theme.field)
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_faint)
                    .child("EDIT ROUTINE"),
            )
            .child(field(
                cx,
                "routine-edit-title-field",
                0,
                &self.routine_edit_title,
                "Title",
                self.focus == FocusArea::RoutineEdit && self.routine_edit_field == 0,
            ))
            .child(field(
                cx,
                "routine-edit-notes-field",
                1,
                &self.routine_edit_notes,
                "Notes (optional)",
                self.focus == FocusArea::RoutineEdit && self.routine_edit_field == 1,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text_dim)
                            .child("Checks a day"),
                    )
                    .child(
                        div()
                            .id("routine-edit-checks-minus")
                            .child(widgets::button(theme, "−", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.routine_edit_checks =
                                    this.routine_edit_checks.saturating_sub(1).max(1);
                                cx.notify();
                            })),
                    )
                    .child(div().text_sm().child(self.routine_edit_checks.to_string()))
                    .child(
                        div()
                            .id("routine-edit-checks-plus")
                            .child(widgets::button(theme, "+", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.routine_edit_checks =
                                    (this.routine_edit_checks + 1).min(MAX_CHECKS_PER_DAY);
                                cx.notify();
                            })),
                    ),
            )
            .child(weekday_chips)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(field(
                        cx,
                        "routine-edit-start-field",
                        2,
                        &self.routine_edit_start,
                        "Starts (YYYY-MM-DD, blank = none)",
                        self.focus == FocusArea::RoutineEdit && self.routine_edit_field == 2,
                    ))
                    .child(field(
                        cx,
                        "routine-edit-end-field",
                        3,
                        &self.routine_edit_end,
                        "Ends (YYYY-MM-DD, blank = none)",
                        self.focus == FocusArea::RoutineEdit && self.routine_edit_field == 3,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("routine-edit-save")
                            .child(widgets::button(theme, "Save routine", true))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.commit_routine_edit(cx);
                            })),
                    )
                    .child(
                        div()
                            .id("routine-edit-cancel")
                            .child(widgets::button(theme, "Cancel", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.editing_routine = None;
                                this.focus = FocusArea::Content;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.text_faint)
                            .child("Enter saves · Esc cancels · Tab moves between fields"),
                    ),
            )
    }

    pub(super) fn render_pomodoro(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let at = now();
        let (state, config, linked_title, selected_title, selected_id) = {
            let db = self.store.db();
            let linked_title = state_task_title(db, &db.pomodoro.task_id);
            let selected_id = self.selected.first().cloned();
            let selected_title = selected_id
                .as_ref()
                .and_then(|id| db.tasks.get(id))
                .map(|task| task.title.clone());
            (
                db.pomodoro.clone(),
                db.settings.pomodoro.clone(),
                linked_title,
                selected_title,
                selected_id,
            )
        };
        let remaining = state.remaining_at(at, &config);
        let total = state.phase_total_secs(&config).max(1);
        let elapsed = total.saturating_sub(remaining) as usize;
        let every = config.cycles_before_long_break.max(1);
        let filled_cycles = match state.phase {
            flowlist_core::model::PomodoroPhase::Focus => state.cycle.saturating_sub(1),
            _ => state.cycle,
        }
        .min(every);

        let mut controls = div().flex().items_center().gap_2().flex_wrap();
        match state.status {
            PomodoroStatus::Running => {
                controls = controls
                    .child(
                        div()
                            .id("pomo-pause")
                            .child(widgets::button(theme, "Pause", true))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroPause);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("pomo-skip")
                            .child(widgets::button(theme, "Skip phase", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroSkip);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("pomo-stop")
                            .child(widgets::button(theme, "Stop", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroStop);
                                cx.notify();
                            })),
                    );
            }
            PomodoroStatus::Paused => {
                controls = controls
                    .child(
                        div()
                            .id("pomo-resume")
                            .child(widgets::button(theme, "Resume", true))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroResume);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("pomo-skip")
                            .child(widgets::button(theme, "Skip phase", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroSkip);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("pomo-stop")
                            .child(widgets::button(theme, "Stop", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroStop);
                                cx.notify();
                            })),
                    );
            }
            PomodoroStatus::Idle | PomodoroStatus::Finished => {
                controls = controls.child(
                    div()
                        .id("pomo-start")
                        .child(widgets::button(theme, "Start", true))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.execute(Command::PomodoroStart { task: None });
                            cx.notify();
                        })),
                );
            }
        }
        controls = controls.child(
            div()
                .id("pomo-reset-all")
                .child(widgets::button(theme, "Reset set", false))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.execute(Command::PomodoroReset { all: true });
                    cx.notify();
                })),
        );

        let mut link_row = div().flex().items_center().gap_2().flex_wrap();
        if let Some(task_id) = &selected_id {
            let task_id = task_id.clone();
            let label = match &selected_title {
                Some(title) => format!("Focus on “{title}”"),
                None => "Focus on selected task".to_string(),
            };
            link_row = link_row.child(
                div()
                    .id("pomo-link-selected")
                    .child(widgets::button(theme, label, false))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.execute(Command::PomodoroStart {
                            task: Some(task_id.clone()),
                        });
                        cx.notify();
                    })),
            );
        } else {
            link_row = link_row.child(
                div()
                    .text_xs()
                    .text_color(theme.text_faint)
                    .child("Select a task, then “Focus” in its inspector — or just press Start."),
            );
        }
        if state.task_id.is_some() {
            link_row = link_row.child(
                div()
                    .id("pomo-unlink")
                    .child(widgets::button(theme, "Unlink task", false))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.execute(Command::PomodoroUnlinkTask);
                        cx.notify();
                    })),
            );
        }

        let cycle_dots = {
            let mut dots = div().flex().items_center().gap_1();
            for index in 0..every {
                let filled = index < filled_cycles;
                dots = dots.child(div().size(px(10.)).rounded_full().bg(if filled {
                    theme.accent
                } else {
                    theme.border
                }));
            }
            dots
        };

        let mut preset_row = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_wrap()
            .child(div().text_sm().text_color(theme.text_dim).child("Presets"));
        for (name, focus, short, long, cycles) in [
            ("Classic 25/5", 25u32, 5u32, 15u32, 4u32),
            ("Deep 50/10", 50, 10, 30, 3),
            ("Sprint 15/3", 15, 3, 10, 4),
            ("Ultradeep 90/20", 90, 20, 30, 2),
        ] {
            let active = config.focus_min == focus
                && config.short_break_min == short
                && config.long_break_min == long
                && config.cycles_before_long_break == cycles;
            let mut next = config.clone();
            next.focus_min = focus;
            next.short_break_min = short;
            next.long_break_min = long;
            next.cycles_before_long_break = cycles;
            preset_row = preset_row.child(
                div()
                    .id(gpui::ElementId::Name(
                        format!("pomo-preset-{}", name.replace(' ', "-")).into(),
                    ))
                    .child(widgets::button(theme, name, active))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pomodoro_config_dispatch(next.clone(), cx);
                    })),
            );
        }

        let stepper =
            |cx: &mut Context<FlowlistApp>,
             theme: Theme,
             label: &'static str,
             value: String,
             minus_id: &'static str,
             plus_id: &'static str,
             on_minus: fn(&mut FlowlistApp, &mut Context<FlowlistApp>),
             on_plus: fn(&mut FlowlistApp, &mut Context<FlowlistApp>)| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().text_color(theme.text_dim).child(label))
                    .child(
                        div()
                            .id(minus_id)
                            .child(widgets::button(theme, "−", false))
                            .on_click(cx.listener(move |this, _, _, cx| on_minus(this, cx))),
                    )
                    .child(div().text_sm().child(value))
                    .child(
                        div()
                            .id(plus_id)
                            .child(widgets::button(theme, "+", false))
                            .on_click(cx.listener(move |this, _, _, cx| on_plus(this, cx))),
                    )
            };

        div()
            .id("pomodoro-scroll")
            .h_full()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.focus_scroll)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .px_6()
                    .py_8()
                    .w_full()
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded_full()
                            .bg(match state.phase {
                                flowlist_core::model::PomodoroPhase::Focus => theme.accent_soft,
                                _ => theme.field,
                            })
                            .text_xs()
                            .text_color(match state.phase {
                                flowlist_core::model::PomodoroPhase::Focus => theme.accent,
                                _ => theme.text_dim,
                            })
                            .child(format!(
                                "{} · {}",
                                state.phase.label(),
                                match state.status {
                                    PomodoroStatus::Idle => "ready",
                                    PomodoroStatus::Running => "running",
                                    PomodoroStatus::Paused => "paused",
                                    PomodoroStatus::Finished => "phase complete",
                                }
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(72.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(state.format_remaining(at, &config)),
                    )
                    .child(div().w(px(320.)).child(widgets::progress(theme, elapsed, total as usize)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(cycle_dots)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.text_dim)
                                    .child(format!(
                                        "Cycle {} of {} · {} focus session{} completed",
                                        state.cycle,
                                        every,
                                        state.completed_focus_sessions,
                                        if state.completed_focus_sessions == 1 { "" } else { "s" }
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text_dim)
                            .child(match &linked_title {
                                Some(title) => format!("Focusing on “{title}”"),
                                None => "No linked task".to_string(),
                            }),
                    )
                    .child(controls)
                    .child(link_row)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.text_faint)
                            .child("Space — start / pause · S — skip phase"),
                    )
                    .child(
                        div()
                            .mt_4()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_4()
                            .py_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.border_soft)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_faint)
                                    .child("TIMER SETUP"),
                            )
                            .child(preset_row)
                            .child(stepper(
                                cx,
                                theme,
                                "Focus",
                                format!("{}m", config.focus_min),
                                "pomo-focus-minus",
                                "pomo-focus-plus",
                                |this, cx| {
                                    let mut next = this.store.db().settings.pomodoro.clone();
                                    next.focus_min = next.focus_min.saturating_sub(5).max(1);
                                    this.pomodoro_config_dispatch(next, cx);
                                },
                                |this, cx| {
                                    let mut next = this.store.db().settings.pomodoro.clone();
                                    next.focus_min = (next.focus_min + 5).min(180);
                                    this.pomodoro_config_dispatch(next, cx);
                                },
                            ))
                            .child(stepper(
                                cx,
                                theme,
                                "Short break",
                                format!("{}m", config.short_break_min),
                                "pomo-short-minus",
                                "pomo-short-plus",
                                |this, cx| {
                                    let mut next = this.store.db().settings.pomodoro.clone();
                                    next.short_break_min =
                                        next.short_break_min.saturating_sub(5).max(1);
                                    this.pomodoro_config_dispatch(next, cx);
                                },
                                |this, cx| {
                                    let mut next = this.store.db().settings.pomodoro.clone();
                                    next.short_break_min = (next.short_break_min + 5).min(180);
                                    this.pomodoro_config_dispatch(next, cx);
                                },
                            ))
                            .child(stepper(
                                cx,
                                theme,
                                "Long break",
                                format!("{}m", config.long_break_min),
                                "pomo-long-minus",
                                "pomo-long-plus",
                                |this, cx| {
                                    let mut next = this.store.db().settings.pomodoro.clone();
                                    next.long_break_min =
                                        next.long_break_min.saturating_sub(5).max(1);
                                    this.pomodoro_config_dispatch(next, cx);
                                },
                                |this, cx| {
                                    let mut next = this.store.db().settings.pomodoro.clone();
                                    next.long_break_min = (next.long_break_min + 5).min(180);
                                    this.pomodoro_config_dispatch(next, cx);
                                },
                            ))
                            .child(stepper(
                                cx,
                                theme,
                                "Long break every",
                                format!("{} sessions", config.cycles_before_long_break),
                                "pomo-cycles-minus",
                                "pomo-cycles-plus",
                                |this, cx| {
                                    let mut next = this.store.db().settings.pomodoro.clone();
                                    next.cycles_before_long_break =
                                        next.cycles_before_long_break.saturating_sub(1).max(1);
                                    this.pomodoro_config_dispatch(next, cx);
                                },
                                |this, cx| {
                                    let mut next = this.store.db().settings.pomodoro.clone();
                                    next.cycles_before_long_break =
                                        (next.cycles_before_long_break + 1).min(12);
                                    this.pomodoro_config_dispatch(next, cx);
                                },
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .id("pomo-auto-breaks")
                                            .child(widgets::toggle_chip(
                                                theme,
                                                "Auto-start breaks",
                                                config.auto_start_breaks,
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let mut next =
                                                    this.store.db().settings.pomodoro.clone();
                                                next.auto_start_breaks = !next.auto_start_breaks;
                                                this.pomodoro_config_dispatch(next, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("pomo-auto-focus")
                                            .child(widgets::toggle_chip(
                                                theme,
                                                "Auto-start focus",
                                                config.auto_start_focus,
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let mut next =
                                                    this.store.db().settings.pomodoro.clone();
                                                next.auto_start_focus = !next.auto_start_focus;
                                                this.pomodoro_config_dispatch(next, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("pomo-notify-end")
                                            .child(widgets::toggle_chip(
                                                theme,
                                                "Notify at phase end",
                                                config.notify_on_phase_end,
                                            ))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let mut next =
                                                    this.store.db().settings.pomodoro.clone();
                                                next.notify_on_phase_end =
                                                    !next.notify_on_phase_end;
                                                this.pomodoro_config_dispatch(next, cx);
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_faint)
                                    .child("Changes apply to the next phase; a running countdown keeps its end time. Phase-end alerts arrive as system notifications."),
                            ),
                    ),
            )
            .child(island_toggle_row(self, theme, cx))
    }
}

/// The island on/off + side controls, shared by the Pomodoro panel footer.
fn island_toggle_row(
    app: &FlowlistApp,
    theme: Theme,
    cx: &mut Context<FlowlistApp>,
) -> gpui::AnyElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .id("pomo-island-toggle")
                .child(widgets::button(
                    theme,
                    if app.island_open {
                        "Hide side island"
                    } else {
                        "Show side island"
                    },
                    false,
                ))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_island(cx);
                })),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.text_faint)
                .child(format!("Island on the {} edge", app.island_side.label())),
        )
        .into_any_element()
}

/// Title of the task linked to the pomodoro, if it still exists.
fn state_task_title(
    db: &flowlist_core::db::Db,
    task_id: &Option<flowlist_core::ids::TaskId>,
) -> Option<String> {
    task_id
        .as_ref()
        .and_then(|id| db.tasks.get(id))
        .map(|task| task.title.clone())
}
