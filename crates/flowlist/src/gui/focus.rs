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
        let (scheduled_snapshot, other_snapshot) = {
            let db = self.store.db();
            let scheduled: Vec<_> = statuses_on(db.routines.values(), today)
                .into_iter()
                .map(|(routine, status)| (routine.clone(), status))
                .collect();
            let others: Vec<_> = db
                .routines
                .values()
                .filter(|routine| !routine.is_scheduled_on(today))
                .map(|routine| {
                    (
                        routine.clone(),
                        flowlist_core::model::RoutineStatus {
                            date: today.format("%Y-%m-%d").to_string(),
                            target: 0,
                            done: 0,
                            remaining: 0,
                            scheduled: false,
                            complete: false,
                            streak: routine.streak(today),
                        },
                    )
                })
                .collect();
            (scheduled, others)
        };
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
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Today"),
                    )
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
            .child(form);

        if scheduled_snapshot.is_empty() {
            column = column.child(
                div()
                    .px_4()
                    .py_6()
                    .text_sm()
                    .text_color(theme.text_faint)
                    .child("No routines run today. Add one above — try “Brush teeth” with 3 checks a day."),
            );
        }

        for (routine, status) in &scheduled_snapshot {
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
                            this.set_routine_checks(routine_id.clone(), today, count, cx);
                        }))
                        .when(filled, |this| {
                            this.child(super::icons::icon(Icon::Check, 13.0, theme.bg))
                        }),
                );
            }

            let pause_id = routine.id.clone();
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
                                "{} · {} · streak {}",
                                routine_days_label(routine.weekdays),
                                if routine.checks_per_day == 1 {
                                    "1 check a day".to_string()
                                } else {
                                    format!("{} checks a day", routine.checks_per_day)
                                },
                                status.streak
                            ))),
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
                    "not today".to_string()
                } else {
                    "paused".to_string()
                };
                let resume_id = routine.id.clone();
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
                                        routine.streak(today)
                                    ),
                                )),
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
            link_row = link_row.child(div().text_xs().text_color(theme.text_faint).child(
                "Select a task in Today, then focus on it from here — or just press Start.",
            ));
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
                            .bg(theme.accent_soft)
                            .text_xs()
                            .text_color(theme.accent)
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
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_faint)
                                    .child("Changes apply to the next phase; a running countdown keeps its end time."),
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
