//! The side island: a small floating pill hugging the left or right screen
//! edge with the pomodoro countdown, today's routine checks and the next
//! due task. Click the pill (or switch it on from the header) to expand it;
//! click again, flip its side, or move the pointer away and it collapses.
//!
//! The island is its own GPUI window over its own `Store`, polling the
//! library once a second like the main window, so a timer started in the
//! CLI advances here too. Expanding, collapsing and switching sides close
//! and reopen the window at the new size/position — GPUI can resize a
//! window but cannot move its origin, and reopening keeps the pill pinned
//! exactly to the chosen edge.

use std::time::Duration;

use anyhow::Result;
use gpui::{
    App, Bounds, Context, FocusHandle, IntoElement, Render, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, div, point, prelude::*, px, size,
};

use flowlist_core::command::Command;
use flowlist_core::ids::RoutineId;
use flowlist_core::model::PomodoroStatus;
use flowlist_core::paths::DataPaths;
use flowlist_core::store::Store;
use flowlist_core::time::{local_date, now};

use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets;
use super::{FlowlistApp, View};

/// Collapsed pill size.
const PILL_WIDTH: f32 = 64.0;
const PILL_HEIGHT: f32 = 216.0;
/// Expanded card size.
const CARD_WIDTH: f32 = 340.0;
const CARD_HEIGHT: f32 = 520.0;
const EDGE_MARGIN: f32 = 12.0;

/// Which screen edge the island hugs. Per device (session), default right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum IslandSide {
    Left,
    #[default]
    Right,
}

impl IslandSide {
    pub(super) fn slug(self) -> &'static str {
        match self {
            IslandSide::Left => "left",
            IslandSide::Right => "right",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            IslandSide::Left => "left",
            IslandSide::Right => "right",
        }
    }

    pub(super) fn from_slug(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    pub(super) fn opposite(self) -> Self {
        match self {
            IslandSide::Left => IslandSide::Right,
            IslandSide::Right => IslandSide::Left,
        }
    }
}

pub(super) struct Island {
    store: Store,
    paths: DataPaths,
    theme: Theme,
    side: IslandSide,
    expanded: bool,
    #[allow(dead_code)]
    focus_handle: FocusHandle,
}

impl Island {
    fn new(
        store: Store,
        paths: DataPaths,
        theme: Theme,
        side: IslandSide,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn(async move |this, cx| {
            // Repaint only when what the pill shows actually changed: the
            // library revision, or the countdown second while running.
            // An idle island must not repaint every second forever.
            let mut last_seen: Option<(u64, u32, &'static str, &'static str)> = None;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    let _ = this.store.reload_if_changed();
                    let at = now();
                    let due = {
                        let db = this.store.db();
                        db.pomodoro.status == PomodoroStatus::Running
                            && db.pomodoro.remaining_at(at, &db.settings.pomodoro) == 0
                    };
                    if due {
                        let _ = this.store.execute(Command::PomodoroTick);
                    }
                    let signature = {
                        let db = this.store.db();
                        (
                            this.store.revision(),
                            db.pomodoro.remaining_at(at, &db.settings.pomodoro),
                            db.pomodoro.status.slug(),
                            db.pomodoro.phase.slug(),
                        )
                    };
                    if last_seen != Some(signature) {
                        last_seen = Some(signature);
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            store,
            paths,
            theme,
            side,
            expanded,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Close this window and reopen it at the size/position for `side` and
    /// `expanded`, which pins the card exactly to that screen edge.
    fn reopen(&self, window: &mut Window, app: &mut App, side: IslandSide, expanded: bool) {
        let paths = self.paths.clone();
        let theme = self.theme;
        window.remove_window();
        window.defer(app, move |_, app| {
            let _ = show(app, paths, theme, side, expanded);
        });
    }

    fn execute(&mut self, command: Command, cx: &mut Context<Self>) {
        let _ = self.store.execute(command);
        cx.notify();
    }

    fn set_routine_checks(
        &mut self,
        id: RoutineId,
        date: chrono::NaiveDate,
        count: u32,
        cx: &mut Context<Self>,
    ) {
        self.execute(Command::SetRoutineChecks { id, date, count }, cx);
    }

    fn collapsed(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let at = now();
        let (
            remaining_text,
            progress,
            routine_done,
            routine_target,
            routines_complete,
            today_count,
        ) = {
            let db = self.store.db();
            let today = local_date(at);
            let scheduled: Vec<_> = db
                .routines
                .values()
                .filter(|routine| routine.is_scheduled_on(today))
                .collect();
            let done: u32 = scheduled.iter().map(|r| r.checks_on(today)).sum();
            let target: u32 = scheduled.iter().map(|r| r.status_on(today).target).sum();
            let complete = scheduled.iter().filter(|r| r.is_complete_on(today)).count();
            let today_tasks = flowlist_core::query::today(db, true, at)
                .into_iter()
                .flat_map(|group| group.rows)
                .count();
            (
                db.pomodoro.format_remaining(at, &db.settings.pomodoro),
                db.pomodoro.progress_at(at, &db.settings.pomodoro),
                done,
                target,
                complete,
                today_tasks,
            )
        };
        let (minutes, seconds) = match remaining_text.split_once(':') {
            Some((m, s)) => (m.to_string(), s.to_string()),
            None => (remaining_text.clone(), String::new()),
        };

        div()
            .id("island-pill")
            .h_full()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .p_2()
            .rounded_2xl()
            .border_1()
            .border_color(theme.border)
            .bg(theme.raised)
            .cursor_pointer()
            .hover(|style| style.bg(theme.hover))
            .on_click(cx.listener(|this, _, window, cx| {
                this.reopen(window, cx, this.side, true);
            }))
            .child(icons::icon(Icon::Clock, 18.0, theme.accent))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(minutes),
                    )
                    .child(div().text_xs().text_color(theme.text_faint).child(seconds)),
            )
            .child(div().w(px(40.)).child(widgets::progress(
                theme,
                (progress * 100.0) as usize,
                100,
            )))
            .child(div().w(px(28.)).h(px(1.)).bg(theme.border_soft))
            .child(icons::icon(Icon::ListChecks, 16.0, theme.accent))
            .child(
                div()
                    .text_xs()
                    .text_color(theme.text_dim)
                    .child(format!("{routine_done}/{routine_target}")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.text_faint)
                    .child(format!("{routines_complete} done")),
            )
            .child(icons::icon(Icon::Sun, 16.0, theme.accent))
            .child(
                div()
                    .text_xs()
                    .text_color(theme.text_dim)
                    .child(format!("{today_count} today")),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_base()
                    .text_color(theme.text_faint)
                    .child(match self.side {
                        IslandSide::Left => "›",
                        IslandSide::Right => "‹",
                    }),
            )
    }

    fn expanded_contents(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let at = now();
        let today = local_date(at);
        let (pomodoro_block, routines_block, next_task) = {
            let db = self.store.db();
            let state = &db.pomodoro;
            let config = &db.settings.pomodoro;
            let linked = state
                .task_id
                .as_ref()
                .and_then(|id| db.tasks.get(id))
                .map(|task| task.title.clone());
            let pomo = (
                state.phase,
                state.status,
                state.format_remaining(at, config),
                state.progress_at(at, config),
                linked,
            );
            let routines: Vec<_> =
                flowlist_core::model::routine::statuses_on(db.routines.values(), today)
                    .into_iter()
                    .map(|(routine, status)| (routine.clone(), status))
                    .collect();
            // `today` already excludes completed tasks.
            let next = flowlist_core::query::today(db, true, at)
                .into_iter()
                .flat_map(|group| group.rows)
                .next()
                .and_then(|row| db.tasks.get(&row.id))
                .map(|task| task.title.clone());
            (pomo, routines, next)
        };
        let (phase, status, remaining, progress, linked) = pomodoro_block;

        let mut pomo_controls = div().flex().items_center().gap_2().flex_wrap();
        match status {
            PomodoroStatus::Running => {
                pomo_controls = pomo_controls
                    .child(
                        div()
                            .id("island-pomo-pause")
                            .child(widgets::ghost_button_with_icon(theme, Icon::Pause, "Pause"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroPause, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("island-pomo-skip")
                            .child(widgets::ghost_button_with_icon(
                                theme,
                                Icon::ChevronRight,
                                "Skip",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroSkip, cx);
                            })),
                    );
            }
            PomodoroStatus::Paused => {
                pomo_controls = pomo_controls
                    .child(
                        div()
                            .id("island-pomo-resume")
                            .child(widgets::ghost_button_with_icon(
                                theme,
                                Icon::Check,
                                "Resume",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroResume, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("island-pomo-skip")
                            .child(widgets::ghost_button_with_icon(
                                theme,
                                Icon::ChevronRight,
                                "Skip",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.execute(Command::PomodoroSkip, cx);
                            })),
                    );
            }
            PomodoroStatus::Idle | PomodoroStatus::Finished => {
                pomo_controls = pomo_controls.child(
                    div()
                        .id("island-pomo-start")
                        .child(widgets::button(theme, "Start", true))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.execute(Command::PomodoroStart { task: None }, cx);
                        })),
                );
            }
        }

        let mut routines_column = div().flex().flex_col().gap_2();
        if routines_block.is_empty() {
            routines_column = routines_column.child(
                div()
                    .text_xs()
                    .text_color(theme.text_faint)
                    .child("No routines run today."),
            );
        }
        for (routine, routine_status) in &routines_block {
            let mut dots = div().flex().items_center().gap_1();
            for index in 0..routine_status.target {
                let filled = index < routine_status.done;
                let routine_id = routine.id.clone();
                let done = routine_status.done;
                dots = dots.child(
                    div()
                        .id(gpui::ElementId::Name(
                            format!("island-routine-{}-dot-{index}", routine.id.short()).into(),
                        ))
                        .size(px(22.))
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
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            let _ = window;
                            let count = if done == index + 1 { index } else { index + 1 };
                            this.set_routine_checks(routine_id.clone(), today, count, cx);
                        }))
                        .when(filled, |this| {
                            this.child(icons::icon(Icon::Check, 11.0, theme.bg))
                        }),
                );
            }
            routines_column = routines_column.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(if routine_status.complete {
                                theme.text_dim
                            } else {
                                theme.text
                            })
                            .when(routine_status.complete, |this| this.line_through())
                            .overflow_hidden()
                            .child(routine.title.clone()),
                    )
                    .child(dots),
            );
        }

        let opposite = self.side.opposite();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Flowlist"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("island-side")
                            .child(widgets::button(
                                theme,
                                format!("{} edge", opposite.label()),
                                false,
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                sync_main(cx, Some(opposite), Some(true), None, false);
                                this.reopen(window, cx, opposite, true);
                            })),
                    )
                    .child(
                        div()
                            .id("island-close")
                            .child(widgets::icon_button(theme, Icon::Close, false))
                            .on_click(cx.listener(|_, _, window, cx| {
                                sync_main(cx, None, Some(false), None, false);
                                window.remove_window();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.field)
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.accent)
                                    .child(format!(
                                        "{} · {}",
                                        phase.label(),
                                        match status {
                                            PomodoroStatus::Idle => "ready",
                                            PomodoroStatus::Running => "running",
                                            PomodoroStatus::Paused => "paused",
                                            PomodoroStatus::Finished => "phase complete",
                                        }
                                    )),
                            )
                            .child(div().flex_1())
                            .child(div().text_xs().text_color(theme.text_faint).child(
                                match &linked {
                                    Some(title) => format!("“{title}”"),
                                    None => "No linked task".to_string(),
                                },
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(40.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(remaining),
                    )
                    .child(widgets::progress(theme, (progress * 100.0) as usize, 100))
                    .child(pomo_controls),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_faint)
                                    .child("ROUTINE TODAY"),
                            )
                            .child(div().flex_1())
                            .child(div().text_xs().text_color(theme.text_faint).child(
                                match &next_task {
                                    Some(title) => format!("Next: {title}"),
                                    None => "Nothing due today".to_string(),
                                },
                            )),
                    )
                    .child(routines_column),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("island-open-pomodoro")
                            .child(widgets::button(theme, "Open Pomodoro", false))
                            .on_click(cx.listener(|_, _, _, cx| {
                                sync_main(
                                    cx,
                                    None,
                                    None,
                                    Some(View::Builtin(
                                        flowlist_core::model::BuiltinPerspective::Pomodoro,
                                    )),
                                    true,
                                );
                            })),
                    )
                    .child(
                        div()
                            .id("island-open-routines")
                            .child(widgets::button(theme, "Open Routines", false))
                            .on_click(cx.listener(|_, _, _, cx| {
                                sync_main(
                                    cx,
                                    None,
                                    None,
                                    Some(View::Builtin(
                                        flowlist_core::model::BuiltinPerspective::Routines,
                                    )),
                                    true,
                                );
                            })),
                    ),
            )
    }
}

impl Render for Island {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        if self.expanded {
            let paths = self.paths.clone();
            let side = self.side;
            let card_theme = theme;
            div()
                .id("island-card")
                .h_full()
                .w_full()
                .flex()
                .flex_col()
                .p_3()
                .rounded_2xl()
                .border_1()
                .border_color(theme.border)
                .bg(theme.raised)
                .on_hover(move |hovered: &bool, window, app| {
                    if !*hovered {
                        let paths = paths.clone();
                        let card_theme = card_theme;
                        let side = side;
                        window.remove_window();
                        window.defer(app, move |_, app| {
                            let _ = show(app, paths, card_theme, side, false);
                        });
                    }
                })
                .child(self.expanded_contents(cx))
                .into_any_element()
        } else {
            self.collapsed(cx).into_any_element()
        }
    }
}

fn island_bounds(app: &App, side: IslandSide, expanded: bool) -> Bounds<gpui::Pixels> {
    let (width, height) = if expanded {
        (CARD_WIDTH, CARD_HEIGHT)
    } else {
        (PILL_WIDTH, PILL_HEIGHT)
    };
    let panel = size(px(width), px(height));
    let display = app
        .primary_display()
        .or_else(|| app.displays().into_iter().next());
    let bounds = display
        .map(|display| display.bounds())
        .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.))));
    let x = match side {
        IslandSide::Left => bounds.origin.x + px(EDGE_MARGIN),
        IslandSide::Right => bounds.origin.x + bounds.size.width - panel.width - px(EDGE_MARGIN),
    };
    let mid_y = bounds.origin.y + (bounds.size.height - panel.height) / 2.0;
    let y =
        bounds.origin.y + px(EDGE_MARGIN) + (mid_y - bounds.origin.y - px(EDGE_MARGIN)).max(px(0.));
    Bounds::new(
        point(px(f32::from(x).round()), px(f32::from(y).round())),
        panel,
    )
}

/// Open the island window, or just refresh the theme of the one showing.
/// `show` never activates the app: the island watches while other apps work.
pub(super) fn show(
    app: &mut App,
    paths: DataPaths,
    theme: Theme,
    side: IslandSide,
    expanded: bool,
) -> Result<()> {
    for any in app.windows() {
        if let Some(handle) = any.downcast::<Island>() {
            let mismatch = handle
                .update(app, |view, _, _| {
                    view.expanded != expanded || view.side != side
                })
                .unwrap_or(true);
            if mismatch {
                let _ = handle.update(app, |_, window, _| window.remove_window());
            } else {
                let _ = handle.update(app, |view, _, cx| {
                    view.theme = theme;
                    cx.notify();
                });
                return Ok(());
            }
            break;
        }
    }

    let bounds = island_bounds(app, side, expanded);
    let store = Store::open(paths.clone())?;
    let card_paths = paths.clone();
    app.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::Floating,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            window_min_size: Some(bounds.size),
            ..Default::default()
        },
        move |window, cx| {
            let view = cx.new(|cx| Island::new(store, card_paths, theme, side, expanded, cx));
            window.defer(cx, |window, _| {
                super::quick_capture::float_panel(window);
            });
            view
        },
    )?;
    Ok(())
}

/// Close the island window if it is showing.
pub(super) fn close(app: &mut App) {
    for any in app.windows() {
        if let Some(handle) = any.downcast::<Island>() {
            let _ = handle.update(app, |_, window, _| window.remove_window());
            break;
        }
    }
}

/// Update the main window's island state (and optionally open a view there),
/// so the header toggle, the Pomodoro panel button and this window agree.
fn sync_main(
    app: &mut App,
    side: Option<IslandSide>,
    open: Option<bool>,
    view: Option<View>,
    activate: bool,
) {
    for any in app.windows() {
        if let Some(handle) = any.downcast::<FlowlistApp>() {
            let _ = handle.update(app, |this, window, cx| {
                if let Some(side) = side {
                    this.island_side = side;
                }
                if let Some(open) = open {
                    this.island_open = open;
                }
                this.save_session();
                if let Some(view) = view {
                    this.open_view(view, cx);
                }
                if activate {
                    window.activate_window();
                    cx.activate(true);
                }
                cx.notify();
            });
            return;
        }
    }
}

impl FlowlistApp {
    /// Toggle the side island from the header button or the Pomodoro panel.
    pub(super) fn toggle_island(&mut self, cx: &mut Context<Self>) {
        self.island_open = !self.island_open;
        self.save_session();
        if self.island_open {
            if let Err(error) = show(
                cx,
                self.store.paths().clone(),
                self.theme,
                self.island_side,
                false,
            ) {
                self.island_open = false;
                self.save_session();
                self.toast = Some(format!("Could not open the island: {error}"));
            }
        } else {
            close(cx);
        }
        cx.notify();
    }
}
