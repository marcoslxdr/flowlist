//! The main task list, project dashboards, review queue and nearby places.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use chrono::{Datelike, Duration, NaiveDate};
use gpui::{
    AnyElement, Context, CursorStyle, DragMoveEvent, IntoElement, MouseButton, ScrollDelta,
    SharedString, TextAlign, TextRun, Window, div, font, prelude::*, px,
};

use flowlist_core::command::{Command, ProjectPatch};
use flowlist_core::db::Db;
use flowlist_core::ids::{ProjectId, TagId, TaskId};
use flowlist_core::model::tag::Geo;
use flowlist_core::model::{
    BuiltinPerspective, GroupBy, Priority, ProjectStatus, RepeatRule, SortBy,
};
use flowlist_core::query::{self, Group, TaskRow};
use flowlist_core::time::{Stamp, format_duration, human_date, local_date, now};

use super::drag::{
    DragColumn, DragColumnResize, DragContentScroll, DragForecastResize, DragReviewProject,
    DragReviewResize, DragTask, column_ghost, column_resize_ghost, content_scroll_ghost, ghost,
    resize_ghost, review_project_ghost, review_resize_ghost,
};
use super::icons::{self, Icon};
use super::platform_keys;
use super::widgets::TipExt;
use super::{
    DateField, EditField, FlowlistApp, FocusArea, View, calendar, group_label, group_slug,
    nearby_map, session, sort_label, sort_slug, widgets,
};

/// The fluid metadata fields the Layout menu can hide. These are the only
/// checks in the menu: the title, completion circle, subtask chevron and drag
/// targets stay on every row.
pub(super) const FLUID_FIELDS: [(&str, &str); 8] = [
    ("project", "Project"),
    ("dates", "Dates"),
    ("tags", "Tags"),
    ("estimate", "Estimate"),
    ("checklist", "Subtasks"),
    ("attachments", "Attachments"),
    ("repeat", "Repeat"),
    ("flag", "Flag"),
];

/// Every column the one-line layout can show, in paint order. Project, Tags,
/// Due and Flag are on by default; the rest are opt-in.
pub(super) const COLUMN_FIELDS: [(&str, &str); 8] = [
    ("project", "Project"),
    ("tags", "Tags"),
    ("due", "Due"),
    ("defer", "Defer"),
    ("planned", "Planned"),
    ("estimate", "Estimate"),
    ("checklist", "Subtasks"),
    ("flag", "Flag"),
];

fn layout_label(layout: session::RowLayout) -> &'static str {
    match layout {
        session::RowLayout::Fluid => "Fluid",
        session::RowLayout::Columns => "Columns",
    }
}

fn density_label(density: session::Density) -> &'static str {
    match density {
        session::Density::Comfortable => "Comfortable",
        session::Density::Compact => "Compact",
    }
}

fn column_label(id: &str) -> &'static str {
    COLUMN_FIELDS
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, label)| *label)
        .unwrap_or("")
}

/// How much of a column's share each field asks for. The title keeps its own
/// minimum, and the remaining width is divided by these weights so the one
/// line still fits when the window or inspector changes.
/// The width a column gets before the user resizes it. Deliberately modest so
/// one column cannot eat the whole pane; its content floor can still widen it.
/// Cut a title for display when the row has a known width. This is only a
/// string, never the stored title: the layout still clips as a backstop, but
/// the reader sees a clear ellipsis instead of a word chopped in half.
fn elide_title(title: &str, width: f32) -> String {
    const CHAR_PX: f32 = 6.9;
    if !width.is_finite() || width <= 0.0 {
        return title.to_string();
    }
    let budget = (width / CHAR_PX).floor() as usize;
    if title.chars().count() <= budget {
        return title.to_string();
    }
    let mut cut: String = title.chars().take(budget.saturating_sub(1)).collect();
    if let Some(space) = cut.rfind(' ')
        && space > cut.len() / 2
    {
        cut.truncate(space);
    }
    while cut.ends_with(' ') {
        cut.pop();
    }
    cut.push('…');
    cut
}

fn column_default_width(id: &str) -> f32 {
    match id {
        "project" => 180.0,
        "tags" => 240.0,
        "due" | "defer" | "planned" => 130.0,
        "estimate" => 90.0,
        "checklist" => 80.0,
        "flag" => 60.0,
        _ => 120.0,
    }
}

pub(super) const COLUMN_MIN: f32 = 48.0;
const COLUMN_ROW_PADDING: f32 = 56.0;
const COLUMN_TITLE_MIN: f32 = 190.0;

/// Width the visible columns may use. The title keeps its minimum.
pub(super) fn column_usable_width(pane_width: f32) -> f32 {
    (pane_width - COLUMN_ROW_PADDING - COLUMN_TITLE_MIN).max(0.0)
}

/// The visible columns in paint order. Unknown ids and duplicates from an old
/// or hand-edited session are ignored.
pub(super) fn visible_column_ids(columns: &[String]) -> Vec<&str> {
    let mut seen = BTreeSet::new();
    columns
        .iter()
        .map(String::as_str)
        .filter(|id| COLUMN_FIELDS.iter().any(|(known, _)| known == id))
        .filter(|id| seen.insert(*id))
        .collect()
}

/// The width a column needs before its content starts clipping. Dates carry
/// an icon plus a full day and time, so they need more room than a count.
pub(super) fn column_content_min(id: &str) -> f32 {
    match id {
        "project" => 100.0,
        "tags" => 90.0,
        "due" | "defer" | "planned" => 120.0,
        "estimate" | "checklist" => 56.0,
        "flag" => 36.0,
        _ => COLUMN_MIN,
    }
}

/// Content minimums for a view with no measured rows (or before the first
/// paint), keyed by column id.
pub(super) fn static_column_requirements() -> BTreeMap<String, f32> {
    COLUMN_FIELDS
        .iter()
        .map(|(id, _)| ((*id).to_string(), column_content_min(id)))
        .collect()
}

/// The width a column wants. The user's width wins; a column that has never
/// been resized asks for the width its content needs.
fn wanted_width(
    id: &str,
    requirements: &BTreeMap<String, f32>,
    overrides: &BTreeMap<String, f32>,
) -> f32 {
    overrides
        .get(id)
        .copied()
        .filter(|width| width.is_finite())
        .map(|width| width.max(COLUMN_MIN))
        .unwrap_or_else(|| requirement_for(requirements, id))
}

/// The content floor for one column, capped at the maximum.
pub(super) fn requirement_for<'a>(
    requirements: &'a BTreeMap<String, f32>,
    id: &'a str,
) -> f32 {
    requirements
        .get(id)
        .copied()
        .unwrap_or_else(|| column_content_min(id))
}

/// Trade width across one divider inside the fixed column block. A positive
/// `delta` widens the left column and narrows the right one; a negative one
/// does the reverse. There is no maximum width here: the block keeps its total,
/// so a column can be as wide as its neighbour allows. Only the content floors
/// stop a drag.
pub(super) fn trade_width(
    left: f32,
    right: f32,
    left_min: f32,
    right_min: f32,
    delta: f32,
) -> Option<(f32, f32)> {
    if !delta.is_finite() || delta.abs() < 0.5 {
        return None;
    }
    let moved = if delta > 0.0 {
        delta.min((right - right_min).max(0.0))
    } else {
        delta.max(-(left - left_min).max(0.0))
    };
    if moved.abs() < 0.5 {
        return None;
    }
    Some((left + moved, right - moved))
}

/// The visible columns after dropping unpinned columns until the remaining
/// set can give each one the width its content needs. The rightmost unpinned
/// column is dropped first, and pinned columns are never dropped. This is
/// based on fixed content minimums, not the current widths, so resizing one
/// column cannot make another column appear or disappear mid-drag.
pub(super) fn effective_column_ids<'a>(
    columns: &'a [String],
    hidden: &BTreeSet<String>,
    pinned: &BTreeSet<String>,
    pane_width: f32,
    requirements: &BTreeMap<String, f32>,
    overrides: &BTreeMap<String, f32>,
) -> Vec<&'a str> {
    let usable = column_usable_width(pane_width);
    let mut ids = visible_column_ids(columns);
    // A column the view makes redundant disappears even if it is pinned: the
    // automatic rule wins while the condition holds.
    ids.retain(|id| !hidden.contains(*id));
    // Drop unpinned columns until the rest can give every column the width it
    // wants. A width the user already narrowed by hand counts instead of the
    // content need, so a deliberate small column is not pushed out. Pinned
    // columns are never dropped, even if that leaves them tight.
    while !ids.is_empty() {
        let minimum: f32 = ids
            .iter()
            .map(|id| wanted_width(id, requirements, overrides))
            .sum();
        if minimum <= usable {
            break;
        }
        let Some(index) = ids
            .iter()
            .rposition(|id| !pinned.contains(*id))
        else {
            break;
        };
        ids.remove(index);
    }
    ids
}

/// Move one column before or after the header it was dropped on. The drop
/// side comes from the visible marker, so the result matches what the user
/// saw rather than the direction the pointer happened to travel.
pub(super) fn reordered_columns(
    columns: &[String],
    dragged: &str,
    target: &str,
    after: bool,
) -> Option<Vec<String>> {
    if dragged == target {
        return None;
    }
    let from = columns.iter().position(|column| column == dragged)?;
    let mut reordered = columns.to_vec();
    let column = reordered.remove(from);
    let target_index = reordered.iter().position(|column| column == target)?;
    let insert = (target_index + usize::from(after)).min(reordered.len());
    reordered.insert(insert, column);
    Some(reordered)
}

/// Widths for the visible columns. Every column starts from its saved width,
/// or from a modest default when it has never been resized. The content floor
/// can widen it, and the pane scales the set only when pinned columns cannot
/// be dropped.
pub(super) fn column_widths(
    pane_width: f32,
    ids: &[&str],
    overrides: &BTreeMap<String, f32>,
    _basis: f32,
    _requirements: &BTreeMap<String, f32>,
) -> Vec<f32> {
    if ids.is_empty() {
        return Vec::new();
    }
    let usable = column_usable_width(pane_width);
    let mut widths: Vec<f32> = ids
        .iter()
        .map(|id| {
            let wanted = overrides
                .get(*id)
                .copied()
                .filter(|width| width.is_finite())
                .unwrap_or_else(|| column_default_width(id));
            wanted.max(COLUMN_MIN)
        })
        .collect();
    let sum: f32 = widths.iter().sum();
    if sum > usable && sum > 0.0 {
        // Only pinned columns can remain in a pane this narrow, so shrink the
        // set together. This is the cramped fallback, not the normal path.
        let scale = usable / sum;
        for width in &mut widths {
            *width *= scale;
        }
    }
    widths
}

impl FlowlistApp {
    /// Measure the widest project, tag and date strings the active view will
    /// paint. These become the columns' content floors, so a long project path
    /// widens its column or pushes an unpinned column out instead of clipping.
    fn column_requirements_for(&self, groups: &[Group]) -> BTreeMap<String, f32> {
        let mut requirements = static_column_requirements();
        let db = self.store.db();
        let mut bump = |id: &str, width: f32| {
            let entry = requirements.entry(id.to_string()).or_insert(0.0);
            // No ceiling: a long tag or project path sets the real floor, so
            // the column either fits or is dropped instead of clipping.
            *entry = entry.max(width);
        };
        for group in groups {
            for row in &group.rows {
                let Some(task) = db.tasks.get(&row.id) else {
                    continue;
                };
                if let Some(label) = row_project_label(
                    db,
                    &self.view,
                    self.project_label_suppressed(),
                    row.project.as_ref(),
                ) {
                    bump("project", label.chars().count() as f32 * 6.5 + 10.0);
                }
                let tags: String = task
                    .tags
                    .iter()
                    .filter_map(|tag| db.tags.get(tag).map(|tag| tag.name.clone()))
                    .take(3)
                    .map(|tag| format!("#{tag}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                if !tags.is_empty() {
                    bump("tags", tags.chars().count() as f32 * 6.5 + 8.0);
                }
                for (id, stamp) in [
                    ("due", db.effective_due(&row.id)),
                    (
                        "defer",
                        db.effective_defer(&row.id)
                            .filter(|stamp| stamp.at > now()),
                    ),
                    ("planned", db.effective_planned(&row.id)),
                ] {
                    if let Some(stamp) = stamp {
                        let label = human_date(&stamp, now());
                        bump(id, label.chars().count() as f32 * 6.5 + 22.0);
                    }
                }
            }
        }
        requirements
    }

    pub(super) fn render_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        // Only soften the content when the appearance on screen actually has
        // a wallpaper. A dark-only wallpaper must not make the plain light
        // background translucent.
        let content_bg = if self.active_wallpaper().is_some() {
            theme.bg.opacity(0.80)
        } else {
            theme.bg
        };
        let groups = self.current_groups();
        let requirements = if self.layout == session::RowLayout::Columns {
            self.column_requirements_for(&groups)
        } else {
            self.column_requirements.clone()
        };
        self.column_requirements = requirements.clone();
        // Rebuilt as rows paint, so the test state lists only what is on
        // screen, including the subtasks an expanded parent reveals.
        self.content_rows.borrow_mut().clear();
        self.empty_note.borrow_mut().take();

        // Map snapshots are large. Keep the pane cheap when Nearby is not the
        // current view; returning to Nearby paints a fresh one.
        let has_map = {
            let map = self.nearby_map.borrow();
            map.image.is_some()
                || !map.cache.is_empty()
                || map.pending.is_some()
                || map.snapshotter != 0
        };
        if has_map && !matches!(self.view, View::Builtin(BuiltinPerspective::Nearby)) {
            self.release_nearby_map();
        }

        let mut column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(content_bg)
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.focus != FocusArea::Content {
                        // Clicking away from an inspector field ends that field
                        // session, including a first-time task's draft state.
                        if this.focus == FocusArea::Field {
                            this.editing = None;
                            this.field_error = None;
                            this.draft_task = None;
                        }
                        this.focus = FocusArea::Content;
                        this.checklist_cursor = None;
                        this.vim.reset();
                    }
                    // In a project, the empty pane belongs to the project.
                    // Task rows stop propagation, so this only runs when the
                    // click missed every row.
                    if matches!(this.view, View::Project(_)) && !this.selected.is_empty() {
                        this.selected.clear();
                        this.anchor = None;
                        this.editing = None;
                        this.field_error = None;
                        this.save_session();
                    }
                    cx.notify();
                }),
            )
            // A message dragged from Mail, Thunderbird or Finder becomes a
            // task with its attachments. Other files are left to their own
            // drop targets.
            .on_drop::<gpui::ExternalPaths>(cx.listener(
                |this, paths: &gpui::ExternalPaths, _, cx| {
                    let files: Vec<String> = paths
                        .paths()
                        .iter()
                        .map(|path| path.to_string_lossy().to_string())
                        .collect();
                    this.import_email_paths(files, cx);
                },
            ))
            .child(self.render_content_header(&groups, window, cx))
            .when(self.view.shows_capture(), |this| {
                this.child(self.render_capture_bar(cx))
            });

        if matches!(self.view, View::Builtin(BuiltinPerspective::Forecast))
            && self.forecast_calendar_open
        {
            column = column.child(if self.forecast_calendar_expanded {
                self.render_forecast_calendar(cx).into_any_element()
            } else {
                self.render_forecast_week_strip(cx).into_any_element()
            });
        }


        if let View::Project(id) = self.view.clone() {
            column = column.child(self.render_project_banner(&id, cx));
        }

        // Routines and Pomodoro are panels, not task lists; like Nearby they
        // bring their own scrolling and skip the shared list chrome.
        if matches!(self.view, View::Builtin(BuiltinPerspective::Routines)) {
            return column.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_routines(cx)),
            );
        }
        if matches!(self.view, View::Builtin(BuiltinPerspective::Pomodoro)) {
            return column.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_pomodoro(cx)),
            );
        }

        // Nearby is a split view with its own scrolling list; wrapping it in
        // the shared scroll area would let the map scroll away.
        if matches!(self.view, View::Builtin(BuiltinPerspective::Nearby)) {
            return column.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_nearby(cx)),
            );
        }

        // The Columns header lives outside the scroll area so it stays put
        // while a long list moves underneath it. It only appears when the
        // body really paints task rows.
        let task_rows = !matches!(
            self.view,
            View::Builtin(BuiltinPerspective::Review)
                | View::Builtin(BuiltinPerspective::Nearby)
                | View::Builtin(BuiltinPerspective::Archive)
        ) && groups.iter().any(|group| !group.rows.is_empty());
        if self.layout == session::RowLayout::Columns && task_rows {
            column = column.child(self.render_column_header(&requirements, cx));
        }

        let scrolled = f32::from(self.scroll.offset().y);
        if (scrolled - self.content_scroll_last).abs() > 0.5 {
            self.content_scroll_last = scrolled;
            self.content_scroll_shown_at = Some(std::time::Instant::now());
            if !self.content_scroll_timer {
                self.content_scroll_timer = true;
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(250))
                            .await;
                        let keep = this
                            .update(cx, |this, cx| {
                                let visible = this.content_scroll_shown_at.is_some_and(|at| {
                                    at.elapsed()
                                        < std::time::Duration::from_millis(1200)
                                });
                                if !visible {
                                    this.content_scroll_timer = false;
                                    cx.notify();
                                }
                                visible
                            })
                            .unwrap_or(false);
                        if !keep {
                            break;
                        }
                    }
                })
                .detach();
            }
        }

        let mut list = div()
            .id("content-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll);

        let body = match &self.view {
            View::Builtin(BuiltinPerspective::Review) => self.render_review(cx).into_any_element(),
            View::Builtin(BuiltinPerspective::Nearby) => self.render_nearby(cx).into_any_element(),
            View::Builtin(BuiltinPerspective::Archive) => {
                self.render_archive(cx).into_any_element()
            }
            _ => self.render_groups(&groups, &requirements, cx).into_any_element(),
        };
        list = list.child(body);

        let stack = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .on_drag_move::<DragContentScroll>(cx.listener(
                |this, event: &DragMoveEvent<DragContentScroll>, _, cx| {
                    let Some(grab_offset) = this.content_scroll_grab.get() else {
                        return;
                    };
                    let bounds = this.scroll.bounds();
                    let viewport = f32::from(bounds.size.height);
                    let max_offset = f32::from(this.scroll.max_offset().height);
                    if viewport <= 0.0 || max_offset <= 0.0 {
                        return;
                    }
                    let thumb_height =
                        (viewport * viewport / (viewport + max_offset)).clamp(24.0, viewport);
                    let travel = (viewport - thumb_height).max(1.0);
                    let pointer = f32::from(event.event.position.y - bounds.origin.y);
                    let thumb_top = (pointer - grab_offset).clamp(0.0, travel);
                    let scroll = (thumb_top / travel) * max_offset;
                    this.scroll.set_offset(gpui::point(px(0.), px(-scroll)));
                    this.content_scroll_shown_at = Some(std::time::Instant::now());
                    cx.notify();
                },
            ))
            .child(list)
            .child(self.content_scrollbar(theme, cx));
        if matches!(self.view, View::Builtin(BuiltinPerspective::Review)) {
            let (window_width, window_height) = self.window_size.unwrap_or((1254.0, 1404.0));
            let pane_width = forecast_pane_width(window_width, self.show_inspector);
            let wide = pane_width >= 640.0 && window_height >= 720.0;
            if wide && self.review_calendar_open {
                return column.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(div().flex_1().min_w_0().h_full().child(stack))
                        .child(self.render_review_calendar(cx)),
                );
            }
            return column
                .child(self.render_review_strip(cx, wide))
                .child(div().flex_1().min_h_0().w_full().child(stack));
        }
        column.child(stack)
    }

    /// A macOS-style overlay bar for the task list. It appears after any
    /// scroll, jumps on a track click and drags by its thumb, then retires.
    fn content_scrollbar(&self, theme: super::theme::Theme, cx: &mut Context<Self>) -> AnyElement {
        const THUMB_WIDTH: f32 = 6.0;
        const TRACK_WIDTH: f32 = 12.0;
        const MIN_THUMB: f32 = 24.0;
        const RETIRE: std::time::Duration = std::time::Duration::from_millis(1200);

        if self
            .content_scroll_shown_at
            .is_none_or(|at| at.elapsed() >= RETIRE)
        {
            return div().into_any_element();
        }
        let handle = &self.scroll;
        let bounds = handle.bounds();
        let viewport = f32::from(bounds.size.height);
        let max_offset = f32::from(handle.max_offset().height);
        if viewport <= 0.0 || max_offset <= 1.0 {
            return div().into_any_element();
        }
        let scrolled = (-f32::from(handle.offset().y)).clamp(0.0, max_offset);
        let thumb_height =
            (viewport * viewport / (viewport + max_offset)).clamp(MIN_THUMB, viewport);
        let travel = (viewport - thumb_height).max(1.0);
        let thumb_top = (scrolled / max_offset) * travel;
        let grab = self.content_scroll_grab.clone();
        let thumb = div()
            .id("content-scroll-thumb")
            .absolute()
            .top(px(thumb_top))
            .right(px(3.))
            .w(px(THUMB_WIDTH))
            .h(px(thumb_height))
            .rounded_full()
            .bg(theme.text_faint.opacity(0.55))
            .hover(|style| style.bg(theme.text_faint))
            .child(div().size_full())
            .on_drag(DragContentScroll, move |payload, position, window, cx| {
                // `position` is the grab point inside the thumb, not the
                // window position. Keep it so the thumb does not jump to
                // the pointer when the drag starts.
                let within = f32::from(position.y).clamp(0.0, thumb_height);
                grab.set(Some(within));
                content_scroll_ghost(payload, position, window, cx)
            });
        div()
            .id("content-scroll-track")
            .absolute()
            .top_0()
            .right_0()
            .h_full()
            .w(px(TRACK_WIDTH))
            // Keep clicks and drags from reaching the task rows behind the
            // overlay, but let the wheel keep scrolling the list.
            .block_mouse_except_scroll()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    let bounds = this.scroll.bounds();
                    let viewport = f32::from(bounds.size.height);
                    let max_offset = f32::from(this.scroll.max_offset().height);
                    if viewport <= 0.0 || max_offset <= 0.0 {
                        return;
                    }
                    let thumb_height =
                        (viewport * viewport / (viewport + max_offset)).clamp(MIN_THUMB, viewport);
                    let travel = (viewport - thumb_height).max(1.0);
                    let pointer = f32::from(event.position.y - bounds.origin.y);
                    if pointer >= thumb_top && pointer <= thumb_top + thumb_height {
                        cx.stop_propagation();
                        return;
                    }
                    let top = (pointer - thumb_height / 2.0).clamp(0.0, travel);
                    let scroll = (top / travel) * max_offset;
                    this.scroll.set_offset(gpui::point(px(0.), px(-scroll)));
                    this.content_scroll_shown_at = Some(std::time::Instant::now());
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(div().size_full())
            .child(thumb)
            .into_any_element()
    }

    /// Open tasks with a due date, grouped by the local day they land on.
    /// Completed tasks, trashed tasks and tasks in closed projects are left
    /// out so the grid and the Forecast list agree.
    fn forecast_tasks_by_day(&self) -> BTreeMap<NaiveDate, Vec<TaskId>> {
        let db = self.store.db();
        let mut days: BTreeMap<NaiveDate, Vec<TaskId>> = BTreeMap::new();
        for (id, task) in &db.tasks {
            if task.completed || task.is_trashed() || !self.focus_allows_task(id) {
                continue;
            }
            if let Some(project_id) = &task.project {
                match db.projects.get(project_id).map(|project| project.status) {
                    Some(ProjectStatus::Active) | None => {}
                    _ => continue,
                }
            }
            let mut dates = vec![db.effective_due(id).map(|stamp| stamp.local_date())];
            if !self.forecast_due_only {
                dates.push(db.effective_defer(id).map(|stamp| stamp.local_date()));
                if self.forecast_planned {
                    dates.push(db.effective_planned(id).map(|stamp| stamp.local_date()));
                }
            }
            for date in dates.into_iter().flatten() {
                let ids = days.entry(date).or_default();
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        for ids in days.values_mut() {
            ids.sort_by_cached_key(|id| {
                let task = &db.tasks[id];
                (
                    db.effective_due(id)
                        .or_else(|| db.effective_planned(id))
                        .or_else(|| db.effective_defer(id))
                        .map(|stamp| stamp.at),
                    task.title.to_lowercase(),
                )
            });
        }
        days
    }

    /// Projects with their own due, defer or planned date, grouped by local
    /// day. The calendar and the strip count these alongside tasks.
    fn forecast_projects_by_day(&self) -> BTreeMap<NaiveDate, Vec<ProjectId>> {
        let db = self.store.db();
        let mut days: BTreeMap<NaiveDate, Vec<ProjectId>> = BTreeMap::new();
        for project in db.projects.values() {
            if !project.status.is_open() || !self.focus_allows_project(&project.id) {
                continue;
            }
            let mut dates = vec![project.due.map(|stamp| stamp.local_date())];
            if !self.forecast_due_only {
                dates.push(project.defer.map(|stamp| stamp.local_date()));
                if self.forecast_planned {
                    dates.push(project.planned.map(|stamp| stamp.local_date()));
                }
            }
            for date in dates.into_iter().flatten() {
                let ids = days.entry(date).or_default();
                if !ids.contains(&project.id) {
                    ids.push(project.id.clone());
                }
            }
        }
        for ids in days.values_mut() {
            ids.sort_by_cached_key(|id| {
                let project = &db.projects[id];
                (
                    project
                        .due
                        .or(project.planned)
                        .or(project.defer)
                        .map(|stamp| stamp.at),
                    project.name.to_lowercase(),
                )
            });
        }
        days
    }

    fn forecast_past_project_count(&self, today: NaiveDate) -> usize {
        self.forecast_projects_by_day()
            .into_iter()
            .filter(|(date, _)| *date < today)
            .flat_map(|(_, ids)| ids)
            .collect::<BTreeSet<_>>()
            .len()
    }

    fn forecast_future_project_count(&self, after: NaiveDate) -> usize {
        self.forecast_projects_by_day()
            .into_iter()
            .filter(|(date, _)| *date > after)
            .flat_map(|(_, ids)| ids)
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// Move the selected Forecast day, creating one at today when none is set.
    pub(super) fn forecast_step_date(&mut self, delta: i64) {
        let today = local_date(now());
        let next = self
            .forecast_date
            .unwrap_or(today)
            .checked_add_signed(Duration::days(delta))
            .unwrap_or(today);
        self.forecast_date = Some(next);
        self.forecast_past = false;
        self.forecast_future = false;
        self.forecast_month = NaiveDate::from_ymd_opt(next.year(), next.month(), 1).unwrap_or(next);
        self.forecast_week = week_start(next);
        self.forecast_calendar_open = true;
        self.forecast_calendar_expanded = true;
        self.selected.clear();
        self.anchor = None;
        self.save_session();
    }

    /// Select the Past tile, or clear it when it is already selected.
    pub(super) fn forecast_pick_past(&mut self) {
        let was = self.forecast_past;
        self.forecast_date = None;
        self.forecast_past = !was;
        self.forecast_future = false;
        self.selected.clear();
        self.anchor = None;
    }

    /// Select the Future tile, or clear it when it is already selected.
    pub(super) fn forecast_pick_future(&mut self) {
        let was = self.forecast_future;
        self.forecast_date = None;
        self.forecast_future = !was;
        self.forecast_past = false;
        self.selected.clear();
        self.anchor = None;
    }

    /// Move the Forecast calendar one month forward or back.
    pub(super) fn forecast_shift_month(&mut self, delta: i32) {
        self.forecast_month = add_months(self.forecast_month, delta);
    }

    /// Bring Forecast back to today.
    pub(super) fn forecast_today(&mut self) {
        let today = local_date(now());
        self.forecast_month =
            NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
        self.forecast_date = Some(today);
        self.forecast_past = false;
        self.forecast_future = false;
        self.forecast_week = week_start(today);
        self.forecast_calendar_open = true;
        self.forecast_calendar_expanded = true;
        self.selected.clear();
        self.anchor = None;
        self.save_session();
    }

    /// Show or hide the Forecast calendar. The mode (week strip or full month)
    /// and the week are remembered, so reopening restores the last position
    /// instead of resetting to the strip. Hiding always drops a day filter so
    /// the list returns to the full agenda.
    pub(super) fn toggle_forecast_calendar(&mut self) {
        self.forecast_calendar_open = !self.forecast_calendar_open;
        if !self.forecast_calendar_open {
            self.forecast_date = None;
            self.forecast_past = false;
            self.forecast_future = false;
            self.selected.clear();
            self.anchor = None;
        }
        self.save_session();
    }

    /// Switch the open calendar between the compact week strip and the full
    /// month grid, keeping the selected day and week.
    pub(super) fn set_forecast_calendar_expanded(&mut self, expanded: bool) {
        self.forecast_calendar_open = true;
        self.forecast_calendar_expanded = expanded;
        self.save_session();
    }

    /// Move the collapsed Forecast strip one week forward or back. The strip
    /// never moves before the current week; the full month grid has no such
    /// limit. The selected weekday follows the week.
    pub(super) fn forecast_shift_week(&mut self, delta: i64) {
        let today = local_date(now());
        let base = week_start(today);
        let current = week_start(self.forecast_week).max(base);
        let next = (current + Duration::days(delta * 7)).max(base);
        let anchor = self.forecast_date.unwrap_or(today);
        let offset = anchor.weekday().num_days_from_monday() as i64;
        let date = next + Duration::days(offset);
        self.forecast_week = next;
        if !self.forecast_past && !self.forecast_future {
            self.forecast_date = Some(date);
            self.forecast_month =
                NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);
        }
        self.selected.clear();
        self.anchor = None;
        self.save_session();
    }

    /// Pick a day from the collapsed week strip, or clear the filter when the
    /// same day is clicked again.
    pub(super) fn forecast_pick_day(&mut self, date: NaiveDate) {
        self.forecast_past = false;
        self.forecast_future = false;
        if self.forecast_date == Some(date) {
            self.forecast_date = None;
        } else {
            self.forecast_date = Some(date);
            self.forecast_month =
                NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);
            self.forecast_week = week_start(date).max(week_start(local_date(now())));
        }
        self.selected.clear();
        self.anchor = None;
        self.save_session();
    }

    /// A dragged calendar height is spread across the month's week rows, so a
    /// five-week month and a six-week month keep the same overall block size.
    fn forecast_cell_height(&self, month: NaiveDate) -> f32 {
        let weeks = month_grid(month).2 as f32;
        match self.forecast_calendar_height {
            Some(height) => ((height - FORECAST_CALENDAR_CHROME) / weeks)
                .clamp(FORECAST_CELL_MIN, FORECAST_CELL_MAX),
            None => 68.0,
        }
    }

    /// Keyboard counterpart to the resize grip: step the calendar height by a
    /// row or so, starting from its natural size when the user has not dragged.
    pub(super) fn nudge_forecast_height(&mut self, delta: f32, cx: &mut Context<Self>) {
        let weeks = month_grid(self.forecast_month).2 as f32;
        let current = self
            .forecast_calendar_height
            .unwrap_or(weeks * 68.0 + FORECAST_CALENDAR_CHROME);
        self.set_forecast_calendar_height(current + delta, cx);
    }

    /// Set the calendar height from the resize grip, clamped so a month can
    /// never collapse below readable cells or swallow the whole pane. The
    /// session write is debounced, since a drag produces a move every frame.
    pub(super) fn set_forecast_calendar_height(&mut self, height: f32, cx: &mut Context<Self>) {
        let weeks = month_grid(self.forecast_month).2 as f32;
        let min = weeks * FORECAST_CELL_MIN + FORECAST_CALENDAR_CHROME;
        let max = weeks * FORECAST_CELL_MAX + FORECAST_CALENDAR_CHROME;
        self.forecast_calendar_height = Some(height.clamp(min, max));
        if !self.forecast_height_dirty {
            self.forecast_height_dirty = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(400))
                    .await;
                this.update(cx, |this, _cx| {
                    this.forecast_height_dirty = false;
                    this.save_session();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    /// The Forecast month grid. It reads like macOS Calendar: a quiet,
    /// continuous grid with separators, one accent circle for today and
    /// tinted event pills. One month, always full width, folded away by the
    /// header chip in the content pane when the user wants the list alone.
    fn render_forecast_calendar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let today = local_date(now());
        let first = self.forecast_month;
        let days = self.forecast_tasks_by_day();
        let window_width = self.window_size.map_or(1254.0, |(width, _)| width);
        let pane_width = forecast_pane_width(window_width, self.show_inspector);
        let compact = pane_width < 620.0;
        let calendar_anchor = self.forecast_calendar_anchor.clone();
        let grip_anchor = self.forecast_grip_anchor.clone();
        let collapse_anchor = self.forecast_calendar_collapse_anchor.clone();

        let mut controls = div().flex().flex_shrink_0().items_center().gap_1();
        if let Some(date) = self.forecast_date {
            controls = controls.child(if compact {
                div()
                    .id("forecast-all-dates")
                    .flow_tip(self, cx, theme, "Show all dates")
                    .child(widgets::icon_button(theme, Icon::Close, true))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.forecast_date = None;
                        this.forecast_past = false;
                        this.forecast_future = false;
                        this.selected.clear();
                        this.anchor = None;
                        this.save_session();
                        cx.notify();
                    }))
                    .into_any_element()
            } else {
                div()
                    .id("forecast-all-dates")
                    .child(widgets::button(
                        theme,
                        format!("All dates · {}", date.format("%b %-d")),
                        true,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.forecast_date = None;
                        this.forecast_past = false;
                        this.forecast_future = false;
                        this.selected.clear();
                        this.anchor = None;
                        this.save_session();
                        cx.notify();
                    }))
                    .into_any_element()
            });
        }
        let controls = controls
            .child(
                div()
                    .id("forecast-prev")
                    .flow_tip(self, cx, theme, "Previous month (⇧{ )")
                    .child(widgets::button(theme, "‹", false))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.forecast_shift_month(-1);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("forecast-today")
                    .flow_tip(self, cx, theme, "Jump to today (t)")
                    .child(widgets::button(theme, "Today", false))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.forecast_today();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("forecast-next")
                    .flow_tip(self, cx, theme, "Next month (⇧} )")
                    .child(widgets::button(theme, "›", false))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.forecast_shift_month(1);
                        cx.notify();
                    })),
            );

        let title = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(first.format("%B %Y").to_string()),
            )
            .child(
                div()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            collapse_anchor.set(Some(*bounds));
                        }
                    })
                    .id("forecast-calendar-collapse")
                    .flow_tip(self, cx, theme, "Show the week strip")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(20.))
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.hover))
                            .child(icons::icon(Icon::ChevronUp, 12.0, theme.text_faint)),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_forecast_calendar_expanded(false);
                        cx.notify();
                    })),
            );
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .pb_1()
            .child(title)
            .child(controls);

        div()
            .flex()
            .flex_col()
            .w_full()
            .px_4()
            .pt_2()
            .pb_3()
            .border_b_1()
            .border_color(theme.border_soft)
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(bounds) = bounds.first() {
                    calendar_anchor.set(Some(*bounds));
                }
            })
            // A drag on the bottom grip resizes the month grid. The pointer's
            // offset from the calendar's top edge is the height the user is
            // asking for, so the block tracks the cursor exactly.
            .on_drag_move::<DragForecastResize>(cx.listener(
                |this, event: &DragMoveEvent<DragForecastResize>, _, cx| {
                    let height = f32::from(event.event.position.y - event.bounds.origin.y);
                    this.set_forecast_calendar_height(height, cx);
                },
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap_1()
                    .child(header)
                    .child(self.render_forecast_month(first, today, &days, cx))
                    .child(
                        div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    grip_anchor.set(Some(*bounds));
                                }
                            })
                            .child(
                                div()
                                    .id("forecast-resize")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w_full()
                                    .h(px(10.))
                                    .cursor(CursorStyle::ResizeUpDown)
                                    .hover(|style| style.bg(theme.hover))
                                    .flow_tip(
                                        self,
                                        cx,
                                        theme,
                                        "Drag to resize the calendar (- / =)",
                                    )
                                    .child(
                                        div().w(px(38.)).h(px(3.)).rounded_full().bg(theme.border),
                                    )
                                    .on_drag(DragForecastResize, resize_ghost),
                            ),
                    ),
            )
    }

    /// The collapsed Forecast calendar: a compact week strip under a month
    /// heading, with a bottom pill that opens the full month grid. The full
    /// calendar itself stays exactly as it was.
    fn render_forecast_week_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let today = local_date(now());
        let base = week_start(today);
        let week = week_start(self.forecast_week).max(base);
        let anchor = self.forecast_date.unwrap_or(week);
        let days = self.forecast_tasks_by_day();
        let project_days = self.forecast_projects_by_day();
        let at_base = week <= base;
        let labels = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let title = anchor.format("%B %Y").to_string();
        let strip_boxes = self.forecast_strip_boxes.clone();
        let next_anchor = self.forecast_strip_next_anchor.clone();
        let expand_anchor = self.forecast_strip_expand_anchor.clone();

        let mut header = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            expand_anchor.set(Some(*bounds));
                        }
                    })
                    .id("forecast-week-expand")
                    .flow_tip(self, cx, theme, "Show the full month")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(20.))
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.hover))
                            .child(icons::icon(Icon::ChevronDown, 12.0, theme.text_faint)),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_forecast_calendar_expanded(true);
                        cx.notify();
                    })),
            )
            .child(div().flex_grow());
        header = header.child(
            div()
                .id("forecast-week-prev")
                .flow_tip(self, cx, theme, "Previous week")
                .when(at_base, |this| this.opacity(0.35))
                .child(widgets::icon_button(theme, Icon::ArrowLeft, false))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !at_base {
                        this.forecast_shift_week(-1);
                        cx.notify();
                    }
                })),
        );
        header = header.child(
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        next_anchor.set(Some(*bounds));
                    }
                })
                .id("forecast-week-next")
                .flow_tip(self, cx, theme, "Next week")
                .child(widgets::icon_button(theme, Icon::ArrowRight, false))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.forecast_shift_week(1);
                    cx.notify();
                })),
        );

        let mut row = div().flex().w_full().gap_1().pt_2();
        let past_count = query::forecast_past(
            self.store.db(),
            now(),
            self.forecast_planned && !self.forecast_due_only,
            self.forecast_due_only,
        )
        .into_iter()
        .filter(|id| self.focus_allows_task(id))
        .count()
            + self.forecast_past_project_count(today);
        let future_count = query::forecast_future(
            self.store.db(),
            now(),
            week + Duration::days(6),
            self.forecast_planned && !self.forecast_due_only,
            self.forecast_due_only,
        )
        .into_iter()
        .filter(|id| self.focus_allows_task(id))
        .count()
            + self.forecast_future_project_count(week + Duration::days(6));
        let past_sink = strip_boxes.clone();
        let past_selected = self.forecast_past;
        row = row.child(
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    record_box(&past_sink, "past", bounds.first().copied());
                })
                .id("forecast-week-past")
                .w(px(66.))
                .h(px(80.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .rounded_md()
                .bg(if past_selected {
                    theme.selection
                } else {
                    theme.field
                })
                .cursor_pointer()
                .hover(|style| style.bg(theme.hover))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(if past_selected {
                            theme.accent
                        } else {
                            theme.text_dim
                        })
                        .child("Past"),
                )
                .child(
                    div()
                        .h(px(12.))
                        .text_xs()
                        .text_color(if past_selected {
                            theme.accent
                        } else {
                            theme.text_faint
                        })
                        .child(if past_count > 0 {
                            past_count.to_string()
                        } else {
                            String::new()
                        }),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.forecast_pick_past();
                    cx.notify();
                })),
        );
        for (index, label) in labels.iter().enumerate() {
            let date = week + Duration::days(index as i64);
            let count = days.get(&date).map_or(0, Vec::len)
                + project_days.get(&date).map_or(0, Vec::len)
                + if self.calendar_events_enabled {
                    self.calendar_events_on(date).len()
                } else {
                    0
                };
            let selected =
                !self.forecast_past && !self.forecast_future && self.forecast_date == Some(date);
            let is_today = date == today;
            let drop_date = date;
            let box_sink = strip_boxes.clone();
            let box_key = date.to_string();
            row = row.child(
                div()
                    .on_children_prepainted(move |bounds, _, _| {
                        record_box(&box_sink, &box_key, bounds.first().copied());
                    })
                    .id(super::sid(format!("forecast-week-date:{date}")))
                    .flex_1()
                    .min_w_0()
                    .h(px(80.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .rounded_md()
                    .bg(if selected {
                        theme.selection
                    } else if is_today {
                        theme.field
                    } else {
                        theme.clear
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.hover))
                    .child(div().text_xs().text_color(theme.text_faint).child(*label))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.))
                            .rounded_full()
                            .when(is_today, |this| this.bg(theme.accent))
                            .text_sm()
                            .font_weight(if is_today {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .text_color(if is_today {
                                theme.bg
                            } else if selected {
                                theme.accent
                            } else {
                                theme.text
                            })
                            .child(date.day().to_string()),
                    )
                    .child(
                        div()
                            .h(px(12.))
                            .text_xs()
                            .text_color(if selected {
                                theme.accent
                            } else {
                                theme.text_faint
                            })
                            .child(if count > 0 {
                                count.to_string()
                            } else {
                                String::new()
                            }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.forecast_pick_day(drop_date);
                        cx.notify();
                    }))
                    .on_drop::<DragTask>(cx.listener(move |this, payload: &DragTask, _, cx| {
                        this.drop_on_forecast_day(drop_date, payload, cx)
                    })),
            );
        }
        let future_sink = strip_boxes.clone();
        let future_selected = self.forecast_future;
        row = row.child(
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    record_box(&future_sink, "future", bounds.first().copied());
                })
                .id("forecast-week-future")
                .w(px(66.))
                .h(px(80.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .rounded_md()
                .bg(if future_selected {
                    theme.selection
                } else {
                    theme.field
                })
                .cursor_pointer()
                .hover(|style| style.bg(theme.hover))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(if future_selected {
                            theme.accent
                        } else {
                            theme.text_dim
                        })
                        .child("Future"),
                )
                .child(
                    div()
                        .h(px(12.))
                        .text_xs()
                        .text_color(if future_selected {
                            theme.accent
                        } else {
                            theme.text_faint
                        })
                        .child(if future_count > 0 {
                            future_count.to_string()
                        } else {
                            String::new()
                        }),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.forecast_pick_future();
                    cx.notify();
                })),
        );

        div()
            .flex()
            .flex_col()
            .w_full()
            .px_4()
            .pt_2()
            .pb_1()
            .border_b_1()
            .border_color(theme.border_soft)
            .child(header)
            .child(
                div()
                    .on_scroll_wheel(cx.listener(|this, event: &gpui::ScrollWheelEvent, _, cx| {
                        let dx = match event.delta {
                            ScrollDelta::Pixels(delta) => f32::from(delta.x),
                            ScrollDelta::Lines(delta) => delta.x,
                        };
                        if dx > 0.5 {
                            this.forecast_shift_week(-1);
                            cx.notify();
                        } else if dx < -0.5 {
                            this.forecast_shift_week(1);
                            cx.notify();
                        }
                    }))
                    .child(row),
            )
    }

    /// One month's macOS-style grid. Each day is a cell in a single continuous
    /// surface: separators instead of cards, the day number in the corner, and
    /// up to two event pills.
    fn render_forecast_month(
        &self,
        first: NaiveDate,
        today: NaiveDate,
        days: &BTreeMap<NaiveDate, Vec<TaskId>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let db = self.store.db();
        let cell_height = self.forecast_cell_height(first);
        let project_days = self.forecast_projects_by_day();
        let (grid_start, _, weeks) = month_grid(first);
        let day_boxes = self.forecast_day_boxes.clone();
        let chip_boxes = self.forecast_chip_boxes.clone();

        let weekdays = calendar_weekdays(theme);
        let mut grid = calendar_grid(theme);

        for week in 0..weeks {
            let mut row = div().flex().w_full().when(week + 1 < weeks, |this| {
                this.border_b_1().border_color(theme.border_soft)
            });
            for weekday in 0..7 {
                let date = grid_start + Duration::days((week * 7 + weekday) as i64);
                let in_month = date.month() == first.month() && date.year() == first.year();
                let is_today = date == today;
                let is_selected = self.forecast_date == Some(date);
                let ids = days.get(&date).cloned().unwrap_or_default();
                let project_ids = project_days.get(&date).cloned().unwrap_or_default();
                let events = if self.calendar_events_enabled {
                    self.calendar_events_on(date)
                } else {
                    Vec::new()
                };
                let count = ids.len() + project_ids.len() + events.len();
                let cell_key = date.to_string();
                let box_sink = day_boxes.clone();
                let drop_date = date;
                let select_date = date;
                let select_month =
                    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);

                let mut cell = div()
                    .id(super::sid(format!("forecast-date:{date}")))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h(px(cell_height))
                    .gap_1()
                    .px_1()
                    .py_1()
                    .when(weekday < 6, |this| {
                        this.border_r_1().border_color(theme.border_soft)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.hover))
                    .when(is_selected, |this| this.bg(theme.selection))
                    .when(!in_month, |this| this.opacity(0.42))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.forecast_past = false;
                        this.forecast_future = false;
                        if this.forecast_date == Some(select_date) {
                            this.forecast_date = None;
                        } else {
                            this.forecast_date = Some(select_date);
                            this.forecast_month = select_month;
                            this.forecast_week = week_start(select_date);
                        }
                        this.selected.clear();
                        this.anchor = None;
                        this.save_session();
                        cx.notify();
                    }))
                    .on_drop::<DragTask>(cx.listener(move |this, payload: &DragTask, _, cx| {
                        this.drop_on_forecast_day(drop_date, payload, cx)
                    }));

                cell = cell.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(calendar_day_number(theme, date, in_month, is_today))
                        .when(count > 0, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_faint)
                                    .child(count.to_string()),
                            )
                        }),
                );

                let mut shown = 0;
                for event in events.iter().take(2) {
                    let event_id = event.id.clone();
                    let title = event.chip_label();
                    let color: gpui::Hsla = event
                        .color
                        .map(|color| gpui::rgb(color).into())
                        .unwrap_or(theme.accent);
                    let chip_key = event.id.clone();
                    let chip_sink = self.calendar_chip_boxes.clone();
                    let select_date = date;
                    let select_month =
                        NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);
                    cell = cell.child(
                        div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    chip_sink.borrow_mut().insert(
                                        chip_key.clone(),
                                        [
                                            f32::from(bounds.origin.x),
                                            f32::from(bounds.origin.y),
                                            f32::from(bounds.size.width),
                                            f32::from(bounds.size.height),
                                        ],
                                    );
                                }
                            })
                            .child(
                                div()
                                    .id(super::sid(format!("calendar-chip:{event_id}")))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .h(px(15.))
                                    .w_full()
                                    .min_w_0()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.field)
                                    .text_xs()
                                    .text_color(theme.text_dim)
                                    .truncate()
                                    .text_ellipsis()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.forecast_past = false;
                                        this.forecast_future = false;
                                        this.forecast_date = Some(select_date);
                                        this.forecast_month = select_month;
                                        this.forecast_week = week_start(select_date);
                                        this.selected.clear();
                                        this.anchor = None;
                                        this.save_session();
                                        cx.notify();
                                    }))
                                    .child(div().size(px(5.)).rounded_full().bg(color))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_ellipsis()
                                            .child(title.clone()),
                                    ),
                            ),
                    );
                    shown += 1;
                }
                for project_id in project_ids.iter().take(2 - shown) {
                    let Some(project) = db.projects.get(project_id) else {
                        continue;
                    };
                    let name = project.name.clone();
                    let open_id = project_id.clone();
                    let open_month = select_month;
                    let open_date = date;
                    cell = cell.child(
                        div()
                            .id(super::sid(format!("forecast-project-chip:{project_id}")))
                            .flex()
                            .items_center()
                            .gap_1()
                            .h(px(15.))
                            .w_full()
                            .min_w_0()
                            .px_1()
                            .rounded_sm()
                            .bg(theme.selection)
                            .text_xs()
                            .text_color(theme.text)
                            .cursor_pointer()
                            .child(widgets::icon_spec(&project.icon, 10.0, theme.text_faint))
                            .child(div().min_w_0().truncate().text_ellipsis().child(name))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.forecast_past = false;
                                this.forecast_future = false;
                                this.forecast_date = Some(open_date);
                                this.forecast_month = open_month;
                                this.forecast_week = week_start(open_date);
                                this.open_view(View::Project(open_id.clone()), cx);
                            })),
                    );
                    shown += 1;
                }
                for id in ids.iter().take(2 - shown) {
                    let Some(task) = db.tasks.get(id) else {
                        continue;
                    };
                    let title = task.title.clone();
                    let payload = DragTask::task(id.clone(), title.clone());
                    let click_id = id.clone();
                    let chip_key = id.to_string();
                    let chip_sink = chip_boxes.clone();
                    cell = cell.child(
                        div()
                            .on_children_prepainted(move |bounds, _, _| {
                                record_box(&chip_sink, &chip_key, bounds.first().copied());
                            })
                            .child(
                                div()
                                    .id(super::sid(format!("forecast-chip:{}", click_id)))
                                    .flex()
                                    .items_center()
                                    .h(px(15.))
                                    .w_full()
                                    .min_w_0()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.accent_soft)
                                    .text_xs()
                                    .text_color(theme.text)
                                    .truncate()
                                    .text_ellipsis()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.forecast_past = false;
                                        this.forecast_future = false;
                                        this.forecast_date = Some(date);
                                        this.forecast_month = select_month;
                                        this.forecast_week = week_start(date);
                                        this.select_only(click_id.clone());
                                        this.anchor = Some(click_id.clone());
                                        this.focus = FocusArea::Content;
                                        cx.notify();
                                    }))
                                    .on_drag(payload, move |payload, position, window, cx| {
                                        ghost(payload, position, window, cx, theme)
                                    })
                                    .child(title),
                            ),
                    );
                    shown += 1;
                }
                if count > shown {
                    cell = cell.child(
                        div()
                            .text_xs()
                            .text_color(theme.text_faint)
                            .child(format!("+{} more", count - shown)),
                    );
                }

                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .on_children_prepainted(move |bounds, _, _| {
                            record_box(&box_sink, &cell_key, bounds.first().copied());
                        })
                        .child(cell),
                );
            }
            grid = grid.child(row);
        }

        div()
            .flex()
            .flex_1()
            .min_w_0()
            .flex_col()
            .gap_1()
            .child(weekdays)
            .child(grid)
    }

    fn render_content_header(
        &self,
        groups: &[Group],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        // A library-wide search is its own place: the view name would be a lie
        // when the rows come from everywhere.
        let library_search =
            self.search_library && !self.search.is_empty() && self.view.searches_tasks();
        let title = if library_search {
            "Search".to_string()
        } else {
            self.view_title()
        };
        // The title shares its row with the chips, leaving it no room to wrap.
        // Shape it up front and paint it only when every letter fits: a name
        // clipped to a few characters reads as a bug, so it is left out.
        let shaped = window.text_system().shape_line(
            SharedString::from(title.clone()),
            px(24.),
            &[TextRun {
                len: title.len(),
                font: font(super::theme::UI_FONT).bold(),
                color: theme.text,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        let title_width = f32::from(shaped.width);
        let title_fits = self
            .title_space
            .get()
            .is_none_or(|space| title_width + 1.0 <= space);
        self.title_visible.set(title_fits);
        let title_block = div().min_w_0().flex_1().when(title_fits, |this| {
            this.child(
                div()
                    .text_2xl()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(theme.text)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(title),
            )
        });
        let subtitle = if library_search {
            "Matches from the whole library".to_string()
        } else {
            self.view_subtitle()
        };
        let is_archive = matches!(self.view, View::Builtin(BuiltinPerspective::Archive));
        let is_review = matches!(self.view, View::Builtin(BuiltinPerspective::Review));
        // A Forecast day filter names the day in the header count, so the
        // header reads "1 task for 23 Nov" while a date is picked.
        let forecast_day = if matches!(self.view, View::Builtin(BuiltinPerspective::Forecast))
            && self.forecast_calendar_open
        {
            self.forecast_date
        } else {
            None
        };
        // The caller already ran the query for the list; reuse it instead of
        // running the whole view a second time just to count the rows.
        let count = if is_archive {
            query::archived_projects(self.store.db())
                .into_iter()
                .filter(|project| self.focus_allows_project(project))
                .count()
        } else if is_review {
            self.store
                .db()
                .projects
                .values()
                .filter(|project| project.status.is_open())
                .filter(|project| self.focus_allows_project(&project.id))
                .filter(|project| {
                    self.review_date
                        .is_none_or(|date| project.next_review == date)
                })
                .count()
        } else {
            groups
                .iter()
                .map(|group| group.rows.len() + group.projects.len())
                .sum::<usize>()
        };
        let (review_due, review_total) = if is_review {
            let today = local_date(now());
            let db = self.store.db();
            let mut due = 0;
            let mut total = 0;
            for project in db.projects.values() {
                if !project.status.is_open() || !self.focus_allows_project(&project.id) {
                    continue;
                }
                total += 1;
                if project.next_review <= today {
                    due += 1;
                }
            }
            (due, total)
        } else {
            (0, 0)
        };
        let has_project_rows = groups.iter().any(|group| !group.projects.is_empty());
        let hidden_completed = if let View::Project(id) = &self.view {
            if self.show_completed {
                None
            } else {
                let (done, total) = self.store.db().project_progress(id);
                (total > 0 && done == total).then_some(done)
            }
        } else {
            None
        };
        let is_trash = matches!(self.view, View::Builtin(BuiltinPerspective::Trash));
        let is_nearby = matches!(self.view, View::Builtin(BuiltinPerspective::Nearby));
        // A Priority perspective is already the filter; repeating the
        // dropdown beside View would only offer the same choice back.
        let show_priority_chip = !matches!(self.view, View::Priority(_));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .pt_4()
            .pb_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(title_block)
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .when(is_nearby, |this| {
                                this.child(
                                    div()
                                        .id("nearby-full-map")
                                        .flex_shrink_0()
                                        .child(widgets::toggle_chip(
                                            theme,
                                            "Full map",
                                            self.nearby_map_full,
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.nearby_map_full = !this.nearby_map_full;
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(
                                matches!(self.view, View::Builtin(BuiltinPerspective::Today)),
                                |this| {
                                    let anchor = self.hide_past_anchor.clone();
                                    this.child(
                                        div()
                                            .flex_shrink_0()
                                            .child(
                                                div()
                                                    .id("hide-past")
                                                    .flow_tip(
                                                        self,
                                                        cx,
                                                        theme,
                                                        if self.hide_past {
                                                            "Show past and overdue (⇧H)"
                                                        } else {
                                                            "Hide past (⇧H)"
                                                        },
                                                    )
                                                    .child(widgets::toggle_chip(
                                                        theme,
                                                        "Hide past",
                                                        self.hide_past,
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.hide_past = !this.hide_past;
                                                        this.remember_view_options();
                                                        this.save_session();
                                                        cx.notify();
                                                    })),
                                            )
                                            .on_children_prepainted(move |bounds, _, _| {
                                                if let Some(bounds) = bounds.first() {
                                                    anchor.set(Some(*bounds));
                                                }
                                            }),
                                    )
                                },
                            )
                            .when(
                                matches!(self.view, View::Builtin(BuiltinPerspective::Forecast)),
                                |this| {
                                    let anchor = self.forecast_toggle_anchor.clone();
                                    this.child(
                                        div()
                                            .flex_shrink_0()
                                            .child(
                                                div()
                                                    .id("forecast-calendar-toggle")
                                                    .flow_tip(
                                                        self,
                                                        cx,
                                                        theme,
                                                        "Show or hide the Forecast calendar",
                                                    )
                                                    .child(widgets::toggle_chip(
                                                        theme,
                                                        "Calendar",
                                                        self.forecast_calendar_open,
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_forecast_calendar();
                                                        cx.notify();
                                                    })),
                                            )
                                            .on_children_prepainted(move |bounds, _, _| {
                                                if let Some(bounds) = bounds.first() {
                                                    anchor.set(Some(*bounds));
                                                }
                                            }),
                                    )
                                    .when(
                                        !self.forecast_due_only,
                                        |this| {
                                            this.child(
                                        div()
                                            .flex_shrink_0()
                                            .child(
                                                div()
                                                    .on_children_prepainted(self.theme_probe(
                                                        "forecast-planned-toggle".to_string(),
                                                    ))
                                                    .id("forecast-planned-toggle")
                                                    .flow_tip(
                                                        self,
                                                        cx,
                                                        theme,
                                                        "Show or hide items on their planned date",
                                                    )
                                                    .child(widgets::toggle_chip(
                                                        theme,
                                                        "Planned",
                                                        self.forecast_planned,
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.forecast_planned =
                                                            !this.forecast_planned;
                                                        this.save_session();
                                                        cx.notify();
                                                    })),
                                            ),
                                        )
                                        },
                                    )
                                },
                            )
                            .when(!is_trash && !is_archive && !is_review, |this| {
                                this.child(
                                    div()
                                        .id("only-available")
                                        .flex_shrink_0()
                                        .flow_tip(self, cx, theme, "Show next available task")
                                        .child(widgets::toggle_chip(
                                            theme,
                                            "Available",
                                            self.only_available,
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_only_available(cx)
                                        })),
                                )
                                .child({
                                    let anchor = self.view_anchor.clone();
                                    let boxes = self.header_view_boxes.clone();
                                    // Only an explicit sort or grouping gets
                                    // the glow and the dot. Layout changes
                                    // stay quiet; the View card names them
                                    // when opened.
                                    let order_changed =
                                        self.sort.is_some() || self.group.is_some();
                                    let summary = self.view_summary();
                                    div()
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .id("view-menu")
                                                .flow_tip(
                                                    self,
                                                    cx,
                                                    theme,
                                                    format!(
                                                        "Sort, group and row layout — {summary}"
                                                    ),
                                                )
                                                .child(toolbar_chip(
                                                    theme,
                                                    "View",
                                                    self.view_menu_open || order_changed,
                                                    order_changed,
                                                    64.0,
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let suppress =
                                                        std::mem::take(&mut this.view_closed_on_up);
                                                    this.header_view_boxes
                                                        .borrow_mut()
                                                        .retain(|key, _| key == "chip");
                                                    this.view_menu_open =
                                                        !this.view_menu_open && !suppress;
                                                    this.priority_menu_open = false;
                                                    this.sidebar_menu = None;
                                                    cx.notify();
                                                })),
                                        )
                                        .on_children_prepainted(move |bounds, _, _| {
                                            if let Some(bounds) = bounds.first() {
                                                anchor.set(Some(*bounds));
                                                boxes.borrow_mut().insert(
                                                    "chip".to_string(),
                                                    bounds_box(bounds),
                                                );
                                            }
                                        })
                                })
                                .when(show_priority_chip, |this| {
                                    this.child({
                                    let anchor = self.priority_anchor.clone();
                                    let boxes = self.header_priority_boxes.clone();
                                    let count = self.priority_filters.len();
                                    let active = self.priority_menu_open || count > 0;
                                    let label = if count == 0 {
                                        "Priority".to_string()
                                    } else if count == 1 {
                                        format!(
                                            "Priority · {}",
                                            self.priority_filters
                                                .iter()
                                                .next()
                                                .map(|priority| priority.label())
                                                .unwrap_or("")
                                        )
                                    } else {
                                        format!("Priority · {count}")
                                    };
                                    let summary = if count == 0 {
                                        "All priorities".to_string()
                                    } else {
                                        Priority::ALL
                                            .iter()
                                            .filter(|priority| {
                                                self.priority_filters.contains(priority)
                                            })
                                            .map(|priority| priority.label())
                                            .collect::<Vec<_>>()
                                            .join(" · ")
                                    };
                                    div()
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .id("priority-menu")
                                                .flow_tip(
                                                    self,
                                                    cx,
                                                    theme,
                                                    format!("Priority filter — {summary}"),
                                                )
                                                .child(toolbar_chip(
                                                    theme,
                                                    label,
                                                    active,
                                                    false,
                                                    150.0,
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let suppress = std::mem::take(
                                                        &mut this.priority_closed_on_up,
                                                    );
                                                    this.header_priority_boxes
                                                        .borrow_mut()
                                                        .retain(|key, _| key == "chip");
                                                    this.priority_menu_open =
                                                        !this.priority_menu_open && !suppress;
                                                    this.view_menu_open = false;
                                                    this.sidebar_menu = None;
                                                    cx.notify();
                                                })),
                                        )
                                        .on_children_prepainted(move |bounds, _, _| {
                                            if let Some(bounds) = bounds.first() {
                                                anchor.set(Some(*bounds));
                                                boxes.borrow_mut().insert(
                                                    "chip".to_string(),
                                                    bounds_box(bounds),
                                                );
                                            }
                                        })
                                    })
                                })
                                .when(
                                    self.completed_filter_applies() && !is_trash,
                                    |this| {
                                        this.child(
                                            div()
                                                .id("show-completed")
                                                .flex_shrink_0()
                                                .flow_tip(
                                                    self,
                                                    cx,
                                                    theme,
                                                    "Show or hide completed tasks",
                                                )
                                                .child(widgets::toggle_chip(
                                                    theme,
                                                    "Completed",
                                                    self.show_completed,
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.toggle_show_completed(cx)
                                                })),
                                        )
                                    },
                                )
                            })
                            .when(is_trash, |this| {
                                this.child(
                                    div()
                                        .id("trash-select-all")
                                        .flex_shrink_0()
                                        .flow_tip(self, cx, theme, "Select every task in Trash")
                                        .child(widgets::button(theme, "Select all", false))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.select_all_trash(cx)),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("trash-restore")
                                        .flex_shrink_0()
                                        .flow_tip(self, cx, theme, "Restore selected tasks")
                                        .child(widgets::button(theme, "Restore", false))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.restore_selected(cx)),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("trash-purge")
                                        .flex_shrink_0()
                                        .flow_tip(
                                            self,
                                            cx,
                                            theme,
                                            "Permanently delete selected tasks",
                                        )
                                        .child(widgets::button(theme, "Delete forever", false))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.purge_selected(cx)),
                                        ),
                                )
                            }),
                    )
                    .on_children_prepainted({
                        // The first child is the title slot. Its laid-out width
                        // is exactly what is left beside the chips, so record it
                        // and ask for one more frame when the window or the
                        // labels resize.
                        let title_space = self.title_space.clone();
                        move |bounds, window, _| {
                            if let Some(slot) = bounds.first() {
                                let width = f32::from(slot.size.width);
                                if title_space.get() != Some(width) {
                                    title_space.set(Some(width));
                                    window.request_animation_frame();
                                }
                            }
                        }
                    }),
            )
            .when(!subtitle.is_empty(), |this| {
                this.child(
                    div()
                        .min_w_0()
                        .text_sm()
                        .text_color(theme.text_faint)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(subtitle),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.text_faint)
                    .when(
                        self.view.searches_tasks() && !self.search.is_empty(),
                        |this| {
                            this.child(
                                div()
                                    .id("search-scope")
                                    .flex_shrink_0()
                                    .flow_tip(
                                        self,
                                        cx,
                                        theme,
                                        if self.search_library {
                                            platform_keys("Whole library · ⌘⇧F for this view")
                                        } else {
                                            platform_keys("This view · ⌘⇧F for everything")
                                        },
                                    )
                                    .child(widgets::toggle_chip(
                                        theme,
                                        if self.search_library {
                                            "Library"
                                        } else {
                                            "This view"
                                        },
                                        self.search_library,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search_library = !this.search_library;
                                        cx.notify();
                                    })),
                            )
                        },
                    )
                    .child(if is_review {
                        match self.review_date {
                            Some(date) if count == 0 => {
                                format!("No reviews on {}", date.format("%-d %b"))
                            }
                            Some(date) => format!(
                                "{} for {}",
                                super::plural(count, "project", "projects"),
                                date.format("%-d %b")
                            ),
                            None if review_total == 0 => "No projects".to_string(),
                            None if review_due == 0 => {
                                super::plural(review_total, "project", "projects")
                            }
                            None => format!(
                                "{} due · {}",
                                review_due,
                                super::plural(review_total, "project", "projects")
                            ),
                        }
                    } else {
                        view_count_label(
                            is_archive,
                            count,
                            forecast_day,
                            has_project_rows,
                            hidden_completed,
                        )
                    }),
            )
    }

    /// One View popover holds sorting, grouping and the row layout. The tabs
    /// keep the panel small while every option stays one click away.
    pub(super) fn render_view_popover(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = self.theme;
        let mut menu = div()
            .w(px(360.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .p_1()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.raised)
            .shadow_lg();
        let mut tabs = div()
            .flex()
            .gap(px(1.))
            .p_1()
            .mb_1()
            .rounded_md()
            .bg(theme.field);
        for tab in [
            super::ViewMenuTab::Sort,
            super::ViewMenuTab::Group,
            super::ViewMenuTab::Layout,
        ] {
            let active = self.view_menu_tab == tab;
            let changed = match tab {
                super::ViewMenuTab::Sort => self.sort.is_some(),
                super::ViewMenuTab::Group => self.group.is_some(),
                super::ViewMenuTab::Layout => false,
            };
            let key = format!("tab:{}", tab.slug());
            let sink = self.header_view_boxes.clone();
            tabs = tabs.child(
                div()
                    .flex_1()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .rounded_sm()
                    .bg(if active { theme.selection } else { theme.clear })
                    .border_b_2()
                    .border_color(if active { theme.accent } else { theme.clear })
                    .text_xs()
                    .font_weight(if active {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .text_color(if active { theme.accent } else { theme.text_dim })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.hover))
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            sink.borrow_mut().insert(key.clone(), bounds_box(bounds));
                        }
                    })
                    .id(super::sid(format!("view-tab:{}", tab.slug())))
                    .child(tab.label())
                    .when(changed, |this| {
                        this.child(div().size(px(4.)).rounded_full().bg(theme.accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.view_menu_tab = tab;
                        this.header_view_boxes
                            .borrow_mut()
                            .retain(|key, _| key == "chip");
                        cx.notify();
                    })),
            );
        }
        menu = menu.child(tabs);
        let body = match self.view_menu_tab {
            super::ViewMenuTab::Sort => self.render_sort_tab(cx),
            super::ViewMenuTab::Group => self.render_group_tab(cx),
            super::ViewMenuTab::Layout => self.render_layout_tab(cx),
        };
        menu.child(body)
    }

    /// The Priority dropdown mirrors the sidebar's High / Medium / Low rows
    /// as a multi-select list.
    pub(super) fn render_priority_menu(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = self.theme;
        let boxes = self.header_priority_boxes.clone();
        let mut menu = div()
            .w(px(160.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .p_1()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.raised)
            .shadow_lg();
        let options: [Option<Priority>; 4] = [
            None,
            Some(Priority::High),
            Some(Priority::Medium),
            Some(Priority::Low),
        ];
        for option in options {
            let selected = match option {
                None => self.priority_filters.is_empty(),
                Some(priority) => self.priority_filters.contains(&priority),
            };
            let (slug, label) = match option {
                None => ("all", "All priorities".to_string()),
                Some(priority) => (priority.slug(), priority.label().to_string()),
            };
            let key = format!("priority:{slug}");
            let sink = boxes.clone();
            menu = menu.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(if selected {
                        theme.accent
                    } else {
                        theme.text_dim
                    })
                    .bg(if selected {
                        theme.selection
                    } else {
                        theme.clear
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.hover))
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            sink.borrow_mut().insert(key.clone(), bounds_box(bounds));
                        }
                    })
                    .id(super::sid(format!("priority:{}", slug)))
                    .child(label)
                    // A checkbox on every row makes the multi-select nature
                    // visible even before anything is chosen.
                    .child(layout_check(theme, selected))
                    .on_click(cx.listener(move |this, _, _, cx| match option {
                        Some(priority) => this.toggle_priority_filter(priority, cx),
                        None => this.clear_priority_filters(cx),
                    })),
            );
        }
        menu
    }

    fn render_sort_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let options: Vec<Option<SortBy>> = vec![
            None,
            Some(SortBy::Manual),
            Some(SortBy::Due),
            Some(SortBy::Defer),
            Some(SortBy::Planned),
            Some(SortBy::Name),
            Some(SortBy::Flagged),
            Some(SortBy::Estimate),
            Some(SortBy::Created),
            Some(SortBy::CompletedAt),
            Some(SortBy::DueFlagged),
            Some(SortBy::Tag),
            Some(SortBy::AddedDate),
            Some(SortBy::ChangedDate),
            Some(SortBy::DroppedDate),
            Some(SortBy::NextReview),
        ];
        let mut grid = div().flex().flex_col().gap(px(1.));
        for pair in options.chunks(2) {
            let mut row = div().flex().gap_1();
            for option in pair {
                let option = *option;
                let selected = self.sort == option;
                let slug = option.map(sort_slug).unwrap_or("default");
                let key = format!("sort:{slug}");
                let sink = self.header_view_boxes.clone();
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(if selected {
                            theme.accent
                        } else {
                            theme.text_dim
                        })
                        .bg(if selected {
                            theme.selection
                        } else {
                            theme.clear
                        })
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.hover))
                        .on_children_prepainted(move |bounds, _, _| {
                            if let Some(bounds) = bounds.first() {
                                sink.borrow_mut().insert(key.clone(), bounds_box(bounds));
                            }
                        })
                        .id(super::sid(format!("view-sort:{slug}")))
                        .child(sort_label(option))
                        .when(selected, |this| {
                            this.child(icons::icon(Icon::Check, 11.0, theme.accent))
                        })
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.choose_sort(option, cx)),
                        ),
                );
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1());
            }
            grid = grid.child(row);
        }
        grid.into_any_element()
    }

    fn render_group_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let options: Vec<Option<GroupBy>> = vec![
            None,
            Some(GroupBy::Project),
            Some(GroupBy::Folder),
            Some(GroupBy::Tag),
            Some(GroupBy::TagsCombined),
            Some(GroupBy::DueDate),
            Some(GroupBy::DeferDate),
            Some(GroupBy::PlannedDate),
            Some(GroupBy::CompletedDate),
            Some(GroupBy::DroppedDate),
            Some(GroupBy::AddedDate),
            Some(GroupBy::ChangedDate),
            Some(GroupBy::NextReview),
            Some(GroupBy::Flagged),
            Some(GroupBy::Estimate),
            Some(GroupBy::None),
        ];
        let mut grid = div().flex().flex_col().gap(px(1.));
        for pair in options.chunks(2) {
            let mut row = div().flex().gap_1();
            for option in pair {
                let option = *option;
                // Grouping by the view's own subject only repeats the page
                // title, so the choice is greyed out and does nothing.
                let disabled = self.redundant_grouping(&self.view, option);
                let selected = self.group == option && !disabled;
                let slug = option.map(group_slug).unwrap_or("default");
                let key = format!("group:{slug}");
                let sink = self.header_view_boxes.clone();
                let mut item = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(if disabled {
                        theme.text_faint
                    } else if selected {
                        theme.accent
                    } else {
                        theme.text_dim
                    })
                    .bg(if selected {
                        theme.selection
                    } else {
                        theme.clear
                    })
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            sink.borrow_mut().insert(key.clone(), bounds_box(bounds));
                        }
                    })
                    .id(super::sid(format!("view-group:{slug}")))
                    .child(group_label(option))
                    .when(selected, |this| {
                        this.child(icons::icon(Icon::Check, 11.0, theme.accent))
                    });
                item = if disabled {
                    item.cursor_default()
                } else {
                    item.cursor_pointer()
                        .hover(|style| style.bg(theme.hover))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.choose_group(option, cx)),
                        )
                };
                row = row.child(item);
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1());
            }
            grid = grid.child(row);
        }
        grid.into_any_element()
    }

    /// The Layout tab: mode, density and the checkboxes that were previously
    /// a chip of their own.
    fn render_layout_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let boxes = self.header_view_boxes.clone();
        let section = |label: &'static str| {
            div()
                .px_2()
                .pt_2()
                .pb_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text_faint)
                .child(label)
        };
        let effective_columns = self.visible_columns(&self.column_requirements);
        let mut menu = div().flex().flex_col().gap(px(1.));
        if self.shared_layout_enabled {
            menu = menu.child(
                div()
                    .px_2()
                    .pt_2()
                    .text_xs()
                    .text_color(theme.accent)
                    .child("Layout applies to every view"),
            );
        }
        menu = menu
            .child(section("Layout"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .px_2()
                    .pb_1()
                    .children([session::RowLayout::Fluid, session::RowLayout::Columns].map(
                        |layout| {
                            let active = self.layout == layout;
                            let slug = layout.slug();
                            let key = format!("mode:{slug}");
                            let sink = boxes.clone();
                            div()
                                .flex_1()
                                .on_children_prepainted(move |bounds, _, _| {
                                    if let Some(bounds) = bounds.first() {
                                        sink.borrow_mut()
                                            .insert(key.clone(), bounds_box(bounds));
                                    }
                                })
                                .id(super::sid(format!("layout-mode:{slug}")))
                                .child(widgets::toggle_chip(theme, layout_label(layout), active))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_layout(layout, cx)
                                }))
                        },
                    )),
            )
            .child(section("Density"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .px_2()
                    .pb_2()
                    .children([session::Density::Comfortable, session::Density::Compact].map(
                        |density| {
                            let active = self.density == density;
                            let slug = density.slug();
                            let key = format!("density:{slug}");
                            let sink = boxes.clone();
                            div()
                                .flex_1()
                                .on_children_prepainted(move |bounds, _, _| {
                                    if let Some(bounds) = bounds.first() {
                                        sink.borrow_mut()
                                            .insert(key.clone(), bounds_box(bounds));
                                    }
                                })
                                .id(super::sid(format!("layout-density:{slug}")))
                                .child(widgets::toggle_chip(theme, density_label(density), active))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_density(density, cx)
                                }))
                        },
                    )),
            )
            .child(div().mx_2().h(px(1.)).bg(theme.border_soft));
        let fields = {
            let mut column = div().flex_1().flex().flex_col().gap(px(1.));
            column = column.child(section("Fields · Fluid"));
            for (id, label) in FLUID_FIELDS {
                // A field the view makes redundant is greyed out and inert;
                // switching views brings it back.
                let disabled = self.redundant_fields.borrow().contains(id);
                let visible = !self.hidden_fields.contains(id) && !disabled;
                let key = format!("field:{id}");
                let sink = boxes.clone();
                let mut item = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .mx_1()
                    .px_1()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(if visible {
                        theme.text
                    } else {
                        theme.text_faint
                    })
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            sink.borrow_mut().insert(key.clone(), bounds_box(bounds));
                        }
                    })
                    .id(super::sid(format!("layout-field:{id}")))
                    .child(if disabled {
                        layout_check_disabled(theme).into_any_element()
                    } else {
                        layout_check(theme, visible).into_any_element()
                    })
                    .child(label);
                item = if disabled {
                    item.cursor_default()
                } else {
                    item.cursor_pointer()
                        .hover(|style| style.bg(theme.hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_hidden_field(id, cx)
                        }))
                };
                column = column.child(item);
            }
            column
        };
        let columns = {
            let mut column = div().flex_1().flex().flex_col().gap(px(1.));
            column = column.child(section("Columns"));
            for (id, label) in COLUMN_FIELDS {
                // A column the view makes redundant is greyed out and inert.
                let disabled = self.redundant_fields.borrow().contains(id);
                let visible = self.columns.iter().any(|column| column == id) && !disabled;
                let pinned = self.pinned_columns.contains(id) && !disabled;
                let auto_hidden =
                    visible && !effective_columns.iter().any(|column| *column == id);
                let key = format!("column:{id}");
                let sink = boxes.clone();
                let pin_key = format!("pin:{id}");
                let pin_sink = boxes.clone();
                let pin_id = id.to_string();
                let mut item = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .mx_1()
                    .px_1()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(if visible {
                        theme.text
                    } else {
                        theme.text_faint
                    })
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            sink.borrow_mut().insert(key.clone(), bounds_box(bounds));
                        }
                    })
                    .id(super::sid(format!("layout-column:{id}")))
                    .child(if disabled {
                        layout_check_disabled(theme).into_any_element()
                    } else {
                        layout_check(theme, visible).into_any_element()
                    })
                    .child(label)
                    .when(auto_hidden, |this| {
                        this.child(div().text_color(theme.text_faint).child("auto"))
                    })
                    .child(div().flex_grow());
                if !disabled {
                    item = item.child(
                        div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    pin_sink
                                        .borrow_mut()
                                        .insert(pin_key.clone(), bounds_box(bounds));
                                }
                            })
                            .child(
                                div()
                                    .id(super::sid(format!("layout-pin:{id}")))
                                    .p(px(2.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .when(pinned, |this| this.bg(theme.accent_soft))
                                    .hover(|style| style.bg(theme.hover))
                                    .flow_tip(
                                        self,
                                        cx,
                                        theme,
                                        if pinned {
                                            "Pinned — click to unpin"
                                        } else {
                                            "Always show this column"
                                        },
                                    )
                                    .child(icons::icon(
                                        Icon::Pin,
                                        if pinned { 13.0 } else { 11.0 },
                                        if pinned {
                                            theme.accent
                                        } else {
                                            theme.text_faint
                                        },
                                    ))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_pinned_column(&pin_id, cx);
                                    })),
                            ),
                    );
                }
                item = if disabled {
                    item.cursor_default()
                } else {
                    item.cursor_pointer()
                        .hover(|style| style.bg(theme.hover))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_column(id, cx)))
                };
                column = column.child(item);
            }
            column
        };
        menu.child(
            div()
                .flex()
                .items_start()
                .gap_2()
                .pb_1()
                .child(fields)
                .child(columns),
        )
        .into_any_element()
    }

    fn render_capture_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        div().px_4().pb_2().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex().items_center().child(icons::icon(
                    Icon::Plus,
                    15.0,
                    theme.accent,
                )))
                .child(
                    div()
                        .id("capture-field")
                        .flex_1()
                        .child(widgets::text_field(
                            theme,
                            &self.capture,
                            "Add a task…  #tag  ::Project  due:tomorrow  est:15m",
                            self.focus == super::FocusArea::Capture,
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.focus = super::FocusArea::Capture;
                            this.capture.end(false);
                            cx.notify();
                        })),
                )
                .child(div().text_xs().text_color(theme.text_faint).child("⏎")),
        )
    }

    /// Events shown under a Forecast group. Only real day groups get events;
    /// Past, Future, Flagged and tag buckets do not duplicate them.
    fn forecast_events_for_group(&self, key: &str) -> Vec<&calendar::Event> {
        if !self.calendar_events_enabled {
            return Vec::new();
        }
        let today = local_date(now());
        let date = if key == "forecast:today" {
            Some(today)
        } else if key == "forecast:tomorrow" {
            Some(today + Duration::days(1))
        } else if let Some(value) = key.strip_prefix("forecast-day:") {
            chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
        } else if let Some(value) = key.strip_prefix("forecast:") {
            chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
        } else {
            None
        };
        date.map(|date| self.calendar_events_on(date))
            .unwrap_or_default()
    }

    fn render_calendar_event_row(&self, event: &calendar::Event) -> AnyElement {
        let theme = self.theme;
        let color: gpui::Hsla = event
            .color
            .map(|color| gpui::rgb(color).into())
            .unwrap_or(theme.accent);
        let boxes = self.calendar_event_boxes.clone();
        let key = event.id.clone();
        div()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(bounds) = bounds.first() {
                    boxes.borrow_mut().insert(
                        key.clone(),
                        [
                            f32::from(bounds.origin.x),
                            f32::from(bounds.origin.y),
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        ],
                    );
                }
            })
            .id(super::sid(format!("calendar-event:{}", event.id)))
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .py_1()
            .text_sm()
            .child(div().size(px(6.)).rounded_full().bg(color))
            .child(
                div()
                    .w(px(96.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(theme.text_faint)
                    .child(event.time_label()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_ellipsis()
                    .child(event.title.clone()),
            )
            .when_some(event.location.clone(), |this, location| {
                this.child(
                    div()
                        .max_w(px(110.))
                        .truncate()
                        .text_xs()
                        .text_color(theme.text_faint)
                        .child(location),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.text_faint)
                    .child(event.calendar.clone()),
            )
            .into_any_element()
    }

    fn render_groups(
        &self,
        groups: &[Group],
        requirements: &BTreeMap<String, f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let mut list = div().flex().flex_col().w_full().py_1();
        let project_progress = if let View::Project(id) = &self.view {
            Some(self.store.db().project_progress(id))
        } else {
            None
        };
        let hidden_completed = !self.show_completed
            && project_progress.is_some_and(|(done, total)| total > 0 && done == total);
        let show_calendar = matches!(self.view, View::Builtin(BuiltinPerspective::Forecast))
            && self.calendar_events_enabled;
        let has_group_events = show_calendar
            && groups
                .iter()
                .any(|group| !self.forecast_events_for_group(&group.key).is_empty());
        // A grouping the user picked is always shown, even when the view
        // happens to contain a single group. Otherwise choosing "group by
        // project" on a one-project view would look like it did nothing.
        // "None" still folds into the single "all" group below, and a project
        // view grouped by its own project would only repeat the page title.
        let explicit_grouping = self.group.is_some_and(|group| group != GroupBy::None);
        let show_headers = (groups.len() > 1 && !matches!(self.view, View::Project(_)))
            || has_group_events
            || explicit_grouping
            || matches!(
                self.view,
                View::Builtin(BuiltinPerspective::Projects) | View::Folder(_) | View::Custom(_)
            );
        // Gaps before root rows accept a dragged subtask in any list: the
        // task lands in the same project (or Inbox) as the row below the gap.
        // The end gap only makes sense in a project or Inbox, where "the end"
        // is well defined.
        let end_gap = matches!(
            self.view,
            View::Project(_) | View::Builtin(BuiltinPerspective::Inbox)
        );
        // A view with a single empty group is really an empty view: give it
        // the same illustrated empty state instead of a lonely caption.
        let entirely_empty = groups.len() == 1
            && groups[0].rows.is_empty()
            && groups[0].projects.is_empty()
            && !has_group_events
            && !hidden_completed;
        if groups.is_empty() || entirely_empty {
            if !self.search.is_empty() {
                let (title, detail) = if self.search_library {
                    (
                        "No matches",
                        platform_keys("No match in the library. ⌘⇧F limits search to this view."),
                    )
                } else {
                    (
                        "No matches",
                        platform_keys("No match in this view. ⌘⇧F searches everything."),
                    )
                };
                return self.render_empty(title, detail).into_any_element();
            }
            if let View::Project(id) = &self.view {
                let db = self.store.db();
                let (done, total) = db.project_progress(id);
                let stalled = total > 0 && done == total;
                let detail = if stalled {
                    "Add a new task above"
                } else if db
                    .projects
                    .get(id)
                    .is_some_and(|project| project.status == ProjectStatus::OnHold)
                {
                    "This project is on hold."
                } else {
                    "Add the first task above"
                };
                let title = if stalled {
                    "All caught up — no active tasks."
                } else {
                    "Nothing here"
                };
                let empty = self.render_empty(title, detail).into_any_element();
                if stalled && !self.show_completed {
                    return div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .child(empty)
                        .child(self.render_completed_footer(done, cx))
                        .into_any_element();
                }
                return empty;
            }
            let (title, detail) = match &self.view {
                View::Builtin(BuiltinPerspective::Inbox) => ("Inbox zero", "Nothing captured."),
                View::Builtin(BuiltinPerspective::Today) => (
                    "Nothing planned or due today",
                    if self.hide_past {
                        "Past plans and overdue tasks are hidden."
                    } else {
                        "Nothing scheduled."
                    },
                ),
                View::Builtin(BuiltinPerspective::Flagged) => {
                    ("Nothing flagged", "No flagged tasks.")
                }
                View::Builtin(BuiltinPerspective::Tags) => ("No tags yet", "No tags in use."),
                View::Builtin(BuiltinPerspective::Nearby) => {
                    ("Nothing nearby", "No located tags within range.")
                }
                View::Builtin(BuiltinPerspective::Archive) => (
                    "No archived projects",
                    "Done and dropped projects appear here.",
                ),
                View::Builtin(BuiltinPerspective::Changed) => {
                    ("Nothing changed recently", "No edits in the last few days.")
                }
                View::Builtin(BuiltinPerspective::Attachments) => {
                    ("No attachments", "No files or links attached.")
                }
                View::Builtin(BuiltinPerspective::Trash) => ("Trash is empty", "Nothing deleted."),
                View::Builtin(BuiltinPerspective::Completed) => {
                    ("Nothing completed yet", "No completed tasks.")
                }
                _ => ("Nothing here", "Nothing to show."),
            };
            return self.render_empty(title, detail).into_any_element();
        }
        // The heading a single group would repeat: its own view subject.
        let own_group_key = match &self.view {
            View::Project(id) => Some(format!("project:{id}")),
            View::Tag(id) => Some(format!("tag:{id}")),
            _ => None,
        };
        self.content_group_titles.borrow_mut().clear();
        for group in groups {
            self.content_group_titles
                .borrow_mut()
                .insert(group.key.clone(), group.title.clone());
        }
        let mut first_group = true;
        for group in groups {
            if !first_group {
                list = list.child(div().h(px(12.)));
            }
            first_group = false;
            let open = self.is_open(
                &super::group_state_key(&group.key),
                super::group_default_open(&group.key),
            );
            let completed_group = group.key.starts_with("project-completed:");
            let heading_shown = completed_group
                || (show_headers
                    && !(groups.len() == 1
                        && (group.key == "all"
                            || own_group_key.as_deref() == Some(group.key.as_str()))));
            let indented = heading_shown;
            if heading_shown {
                list = list.child(self.render_group_header(group, open, cx));
            }
            if open {
                let events = self.forecast_events_for_group(&group.key);
                if !events.is_empty() {
                    list = list.child(
                        div()
                            .px_4()
                            .pt_2()
                            .pb_1()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text_faint)
                            .child("Calendar"),
                    );
                    for event in &events {
                        list = list.child(self.render_calendar_event_row(event));
                    }
                    if !group.projects.is_empty() || !group.rows.is_empty() {
                        list = list.child(div().mx_4().mt_1().h(px(1.)).bg(theme.border_soft));
                    }
                }
                if group.key.starts_with("project-nest:") {
                    // A folder or date group: project rows with their matching
                    // actions nested underneath, in project order.
                    let nested_rows = self.expanded_rows(&group.rows);
                    let project_ids: BTreeSet<ProjectId> =
                        group.projects.iter().cloned().collect();
                    for project in &group.projects {
                        list = list.child(self.render_forecast_project_row(project, cx));
                        for row in nested_rows
                            .iter()
                            .filter(|row| row.project.as_ref() == Some(project))
                        {
                            if self.row_is_hidden(&row.id) {
                                continue;
                            }
                            list = list.child(self.render_task_row(row, indented, requirements, cx));
                        }
                    }
                    for row in nested_rows.iter().filter(|row| {
                        row.project
                            .as_ref()
                            .is_none_or(|project| !project_ids.contains(project))
                    }) {
                        if self.row_is_hidden(&row.id) {
                            continue;
                        }
                        list = list.child(self.render_task_row(row, indented, requirements, cx));
                    }
                } else {
                    // Forecast puts a project's own deadline above the day's
                    // actions. Every other view has an empty list here.
                    if !group.projects.is_empty() {
                        if group.key != "projects" {
                            list = list.child(
                                div()
                                    .px_4()
                                    .pt_2()
                                    .pb_1()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_faint)
                                    .child("Projects"),
                            );
                        }
                        for project in &group.projects {
                            list = list.child(self.render_forecast_project_row(project, cx));
                        }
                        if !group.rows.is_empty() {
                            list = list.child(
                                div()
                                    .mt_1()
                                    .mx_4()
                                    .pt_2()
                                    .pb_1()
                                    .border_t_1()
                                    .border_color(theme.border_soft)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_faint)
                                    .child("Tasks"),
                            );
                        }
                    }
                    // One root drop target before the first top-level row. Rows
                    // themselves handle "after this row", so no spacer is needed
                    // between every pair and the rows stay visually joined.
                    let mut first_root = true;
                    for row in self.expanded_rows(&group.rows) {
                        if self.row_is_hidden(&row.id) {
                            continue;
                        }
                        if row.depth == 0 && first_root {
                            list =
                                list.child(self.render_root_drop_zone(Some(row.id.clone()), cx));
                            first_root = false;
                        }
                        list = list.child(self.render_task_row(&row, indented, requirements, cx));
                    }
                    if group.rows.is_empty()
                        && group.projects.is_empty()
                        && events.is_empty()
                        && !(matches!(self.view, View::Project(_))
                            && (groups.len() > 1 || hidden_completed))
                    {
                        list = list.child(
                            div()
                                .pl(px(if indented { 62.0 } else { 16.0 }))
                                .pr_4()
                                .py_2()
                                .text_sm()
                                .text_color(theme.text_faint)
                                .child("No tasks yet"),
                        );
                    }
                }
            }
        }
        if hidden_completed {
            let done = project_progress.map(|(done, _)| done).unwrap_or(0);
            list = list.child(self.render_completed_footer(done, cx));
        }
        if end_gap {
            list = list.child(self.render_root_drop_zone(None, cx));
        }
        list.into_any_element()
    }

    /// The rows a group paints. A parent that matches the view but whose
    /// children do not (Today, Flagged, a search) still reveals those children
    /// when its disclosure is open, so the arrow always does something.
    fn expanded_rows(&self, rows: &[TaskRow]) -> Vec<TaskRow> {
        fn add(
            app: &FlowlistApp,
            db: &Db,
            at: chrono::DateTime<chrono::Utc>,
            id: &TaskId,
            seeded: bool,
            out: &mut Vec<TaskRow>,
            seen: &mut BTreeSet<TaskId>,
        ) {
            if !seen.insert(id.clone()) {
                return;
            }
            let Some(task) = db.tasks.get(id) else {
                return;
            };
            // Rows handed in by the view already passed its filter: the
            // Completed and Trash perspectives put completed or trashed tasks
            // there on purpose. Only children revealed by expanding a branch
            // need the completed-work filter.
            if !seeded {
                let keep_completed = app.show_completed || app.keep_completed_subtasks;
                if task.is_trashed() || (task.completed && !keep_completed) {
                    return;
                }
            }
            out.push(query::row_for(db, id, at));
            if app.is_open(&format!("task:{id}"), false) {
                for child in &task.child_order {
                    add(app, db, at, child, false, out, seen);
                }
            }
        }

        let db = self.store.db();
        let at = now();
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for row in rows {
            add(self, db, at, &row.id, true, &mut out, &mut seen);
        }
        out
    }

    /// A thin root-level gap that accepts a dragged task. It only shows a
    /// line while the pointer is over it, so it costs almost no space.
    fn render_root_drop_zone(&self, before: Option<TaskId>, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let key = match &before {
            Some(id) => format!("root-before:{id}"),
            None => "root-end".to_string(),
        };
        let active = self.content_drop_target.as_deref() == Some(key.as_str());
        let hover_key = key.clone();
        let move_before = before.clone();
        div()
            .id(super::sid(key))
            .h(px(7.))
            .w_full()
            .flex()
            .items_center()
            .child(
                div()
                    .h(px(2.))
                    .w_full()
                    .when(active, |this| this.bg(theme.accent)),
            )
            .on_drag_move::<DragTask>(cx.listener(
                move |this, event: &DragMoveEvent<DragTask>, _, cx| {
                    if event.bounds.contains(&event.event.position) {
                        this.set_content_drop_target(Some(hover_key.clone()), cx);
                    }
                },
            ))
            .on_drop::<DragTask>(cx.listener(move |this, payload: &DragTask, _, cx| {
                this.drop_on_root(move_before.clone(), payload, cx)
            }))
            .into_any_element()
    }

    /// Record where an Archive row or its Reopen button painted, so a probe
    /// can open or revive a finished project without pixel guessing.
    fn archive_probe(
        &self,
        key: String,
    ) -> impl Fn(Vec<gpui::Bounds<gpui::Pixels>>, &mut Window, &mut gpui::App) + 'static {
        let boxes = self.archive_boxes.clone();
        move |bounds, _, _| {
            let Some(bounds) = bounds.first() else {
                return;
            };
            boxes.borrow_mut().insert(
                key.clone(),
                [
                    f32::from(bounds.origin.x),
                    f32::from(bounds.origin.y),
                    f32::from(bounds.size.width),
                    f32::from(bounds.size.height),
                ],
            );
        }
    }

    /// The Archive lists archived projects rather than tasks, grouped by the
    /// folder they lived in. Each row opens the project, and
    /// its Reopen button sets the project back to Active through the normal
    /// command, so the change is undoable.
    fn render_archive(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        if self.archive_sections().is_empty() {
            return self
                .render_empty(
                    "No archived projects",
                    "Archived projects appear here.",
                )
                .into_any_element();
        }
        let mut list = div().flex().flex_col().w_full().py_1();
        for (key, title, projects) in self.archive_sections() {
            let open = self.is_open(&super::group_state_key(&key), true);
            let toggle_key = key.clone();
            let header = div()
                .id(super::sid(format!("archive-group:{key}")))
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .pt_3()
                .pb_1()
                .border_b_1()
                .border_color(theme.border_soft)
                .cursor_pointer()
                .hover(|style| style.bg(theme.hover))
                .child(icons::icon(
                    if open {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    },
                    12.0,
                    theme.text_faint,
                ))
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text_dim)
                        .child(title),
                )
                .child(widgets::count(theme, projects.len()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_group_collapsed(toggle_key.clone(), cx)
                }));
            list = list.child(header);
            if open {
                for id in projects {
                    list = list.child(self.archive_project_row(&id, cx));
                }
            }
        }
        list.into_any_element()
    }

    /// Finished projects grouped by their folder, in library order, with root
    /// projects under "Library". Shared by the Archive surface and the test
    /// state, so what a probe sees is what the pane paints.
    pub(super) fn archive_sections(&self) -> Vec<(String, String, Vec<ProjectId>)> {
        let db = self.store.db();
        let mut groups: Vec<(String, String, Vec<ProjectId>)> = Vec::new();
        for id in query::archived_projects(db) {
            if !self.focus_allows_project(&id) {
                continue;
            }
            let Some(project) = db.projects.get(&id) else {
                continue;
            };
            let (key, title) = match &project.folder {
                Some(folder) => (format!("archive:folder:{folder}"), db.folder_path(folder)),
                None => ("archive:root".to_string(), "Library".to_string()),
            };
            match groups
                .iter_mut()
                .find(|(candidate, _, _)| candidate == &key)
            {
                Some((_, _, projects)) => projects.push(id),
                None => groups.push((key, title, vec![id])),
            }
        }
        groups
    }

    fn archive_project_row(&self, id: &ProjectId, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let db = self.store.db();
        let Some(project) = db.projects.get(id) else {
            return div().into_any_element();
        };
        let (done, total) = db.project_progress(id);
        let status = project.status;
        let status_color = match status {
            ProjectStatus::Done => theme.success,
            _ => theme.text_faint,
        };
        let open_id = id.clone();
        let reopen_id = id.clone();
        let delete_id = id.clone();
        let row_key = format!("project:{id}");
        let reopen_key = format!("reopen:{id}");
        let delete_key = format!("delete:{id}");
        div()
            .on_children_prepainted(self.archive_probe(row_key))
            .child(
                div()
                    .id(super::sid(format!("archive-project:{id}")))
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(px(38.))
                    .mx_2()
                    .px_3()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.hover))
                    .child(widgets::icon_spec(&project.icon, 15.0, theme.text_faint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_sm()
                            .text_color(theme.text)
                            .child(project.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(theme.text_faint)
                            .child(format!("{done} of {total} done")),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(status_color)
                            .child(match status {
                                ProjectStatus::Done => icons::icon(
                                    Icon::Check,
                                    11.0,
                                    theme.success,
                                )
                                .into_any_element(),
                                ProjectStatus::Dropped => icons::icon(
                                    Icon::Close,
                                    11.0,
                                    theme.text_faint,
                                )
                                .into_any_element(),
                                _ => div().into_any_element(),
                            })
                            .child(status.label()),
                    )
                    .child(
                        div()
                            .on_children_prepainted(self.archive_probe(reopen_key))
                            .child(
                                div()
                                    .id(super::sid(format!("archive-reopen:{id}")))
                                    .flex_shrink_0()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .text_xs()
                                    .text_color(theme.accent)
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme.selection))
                                    .flow_tip(self, cx, theme, "Reopen this project (undoable)")
                                    .child("Reopen")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        // Reopen sits inside the row's click
                                        // target; keep it from also opening
                                        // the project.
                                        cx.stop_propagation();
                                        this.execute(Command::SetProjectStatus {
                                            id: reopen_id.clone(),
                                            status: ProjectStatus::Active,
                                        });
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .on_children_prepainted(self.archive_probe(delete_key))
                            .child(
                                div()
                                    .id(super::sid(format!("archive-delete:{id}")))
                                    .flex_shrink_0()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .text_xs()
                                    .text_color(theme.text_faint)
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(theme.danger).bg(theme.hover))
                                    .flow_tip(
                                        self,
                                        cx,
                                        theme,
                                        "Delete this project and its tasks (undoable)",
                                    )
                                    .child("Delete")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        // Reopen and Delete sit inside the row's
                                        // click target; keep them from also
                                        // opening the project.
                                        cx.stop_propagation();
                                        let modal = super::modals::Modal::delete_project(
                                            this,
                                            delete_id.clone(),
                                        );
                                        this.open_modal(modal, cx);
                                    })),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_view(View::Project(open_id.clone()), cx)
                    })),
            )
            .into_any_element()
    }

    fn row_is_hidden(&self, id: &TaskId) -> bool {
        let db = self.store.db();
        for ancestor in db.task_ancestors(id) {
            if !self.is_open(&format!("task:{ancestor}"), false) {
                return true;
            }
        }
        false
    }

    /// A project's own Forecast row. It has no checkbox: the project is a
    /// container and clicking the row opens it. Progress and status sit on the
    /// right so the project reads differently from an action.
    fn render_forecast_project_row(
        &self,
        project: &ProjectId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let db = self.store.db();
        let Some(entity) = db.projects.get(project) else {
            return div().into_any_element();
        };
        let (done, total) = db.project_progress(project);
        let mut dates = Vec::new();
        if entity.due.is_some() {
            dates.push("Due");
        }
        if entity.defer.is_some() {
            dates.push("Deferred");
        }
        if entity.planned.is_some() {
            dates.push("Planned");
        }
        let meta = if dates.is_empty() {
            format!("{done} of {total} done")
        } else {
            format!("{} · {done} of {total} done", dates.join(" · "))
        };
        let id = project.clone();
        let row = div()
            .id(super::sid(format!("forecast-project:{project}")))
            .flex()
            .items_center()
            .gap_2()
            .h(px(34.))
            .px_4()
            .cursor_pointer()
            .hover(|style| style.bg(theme.hover))
            .child(widgets::icon_spec(&entity.icon, 14.0, theme.text_faint))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(theme.text)
                    .child(entity.name.clone()),
            )
            .when(entity.status != ProjectStatus::Active, |this| {
                this.child(widgets::chip(
                    theme,
                    entity.status.label(),
                    if entity.status == ProjectStatus::OnHold {
                        theme.warning
                    } else {
                        theme.text_faint
                    },
                ))
            })
            .child(div().flex_grow())
            .child(div().text_xs().text_color(theme.text_faint).child(meta))
            .child(
                div()
                    .w(px(70.))
                    .child(widgets::progress(theme, done, total)),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_view(View::Project(id.clone()), cx);
                this.focus = FocusArea::Content;
            }));
        let box_id = project.to_string();
        let boxes = self.content_project_boxes.clone();
        div()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(bounds) = bounds.first() {
                    boxes.borrow_mut().insert(
                        box_id.clone(),
                        [
                            f32::from(bounds.origin.x),
                            f32::from(bounds.origin.y),
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        ],
                    );
                }
            })
            .child(row)
            .into_any_element()
    }

    fn render_completed_footer(&self, done: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        div()
            .id("project-show-completed")
            .flex()
            .items_center()
            .gap_2()
            .mx_4()
            .mt_1()
            .pt_2()
            .pb_2()
            .border_t_1()
            .border_color(theme.border_soft)
            .cursor_pointer()
            .hover(|style| style.bg(theme.hover))
            .child(icons::icon(Icon::ChevronRight, 12.0, theme.text_faint))
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_dim)
                    .child(format!("Completed ({done})")),
            )
            .on_click(cx.listener(|this, _, _, cx| this.toggle_show_completed(cx)))
            .into_any_element()
    }

    /// One header strip above the Columns rows. Its cells share the row
    /// column widths and are the drag handles for reordering. While a header
    /// is dragged, the hovered cell shows which side of it will receive the
    /// column.
    fn render_column_header(
        &self,
        requirements: &BTreeMap<String, f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let ids = self.visible_columns(requirements);
        if ids.is_empty() {
            return div().into_any_element();
        }
        let widths: Vec<f32> = column_widths(
            self.content_pane_width(),
            &ids,
            &self.column_widths,
            self.column_width_basis,
            requirements,
        )
        .into_iter()
        .map(|width| width.round())
        .collect();
        let dragging = cx.has_active_drag();
        let header_align = self.store.db().settings.column_header_align;
        let mut line = div().flex().items_center().child(div().flex_grow());
        for (index, id) in ids.iter().enumerate() {
            let column = *id;
            let label = column_label(column);
            let drop_after = dragging
                .then_some(self.column_drop_target.as_ref())
                .flatten()
                .filter(|(target, _)| target == column)
                .map(|(_, after)| *after);
            let key = format!("header:{column}");
            let sink = self.column_boxes.clone();
            let drag_id = column.to_string();
            let click_id = column.to_string();
            let highlighted = self.highlighted_column.as_deref() == Some(column);
            let mut cell = div()
                .relative()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        sink.borrow_mut().insert(key.clone(), bounds_box(bounds));
                    }
                })
                .id(super::sid(format!("column-header:{column}")))
                .w(px(widths.get(index).copied().unwrap_or(COLUMN_MIN)))
                .h(px(22.))
                .flex_shrink_0()
                .when(index == 0, |this| this.ml(px(12.)))
                .flex()
                .items_center()
                .when(header_align == flowlist_core::model::ColumnAlign::Left, |this| {
                    this.justify_start()
                })
                .when(header_align == flowlist_core::model::ColumnAlign::Center, |this| {
                    this.justify_center()
                })
                .when(header_align == flowlist_core::model::ColumnAlign::Right, |this| {
                    this.justify_end()
                })
                .text_align(match header_align {
                    flowlist_core::model::ColumnAlign::Left => TextAlign::Left,
                    flowlist_core::model::ColumnAlign::Center => TextAlign::Center,
                    flowlist_core::model::ColumnAlign::Right => TextAlign::Right,
                })
                .overflow_hidden()
                .whitespace_nowrap()
                .rounded_sm()
                .text_xs()
                .text_color(theme.text_faint)
                .cursor(CursorStyle::OpenHand)
                .hover(|style| style.bg(theme.hover))
                .when(highlighted, |this| {
                    this.bg(theme.accent_soft).text_color(theme.accent)
                })
                .when(drop_after.is_some(), |this| {
                    this.bg(theme.selection).text_color(theme.accent)
                })
                .child(label);
            if let Some(after) = drop_after {
                let marker = div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(px(2.))
                    .bg(theme.accent);
                cell = cell.child(if after {
                    marker.right_0()
                } else {
                    marker.left_0()
                });
            }
            line = line.child(
                cell.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if this.column_drop_target.take().is_some() {
                            cx.notify();
                        }
                    }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_column_highlight(&click_id, cx);
                }))
                .on_drag(
                    DragColumn {
                        id: drag_id,
                        label: label.to_string(),
                    },
                    move |payload, position, window, cx| {
                        column_ghost(payload, position, window, cx, theme)
                    },
                ),
            );
        }
        let strip = div()
            .w_full()
            .h(px(22.))
            .pl(px(26.))
            .pr_4()
            .border_b_1()
            .border_color(theme.border_soft)
            .child(line);
        let drop_ids: Vec<String> = ids.iter().map(|id| (*id).to_string()).collect();
        let drop_widths = widths.clone();
        let total: f32 = widths.iter().sum();
        // The whole header, including the little gap above it, is the drop
        // zone. The pointer's x decides the landing side, so releasing over a
        // gap or the empty edge still reorders instead of silently rejecting.
        div()
            .id("column-header-strip")
            .pt_2()
            .on_drag_move::<DragColumn>(cx.listener(
                move |this, event: &DragMoveEvent<DragColumn>, _, cx| {
                    let pointer = event.event.position;
                    let bounds = event.bounds;
                    let inside = pointer.y >= bounds.origin.y
                        && pointer.y <= bounds.origin.y + bounds.size.height;
                    if !inside {
                        if this.column_drop_target.take().is_some() {
                            cx.notify();
                        }
                        return;
                    }
                    let dragged = event.drag(cx).id.clone();
                    let right =
                        f32::from(bounds.origin.x + bounds.size.width) - 16.0;
                    let left = right - total;
                    let x = f32::from(pointer.x);
                    let target = if x < left {
                        drop_ids.first().map(|id| (id.clone(), false))
                    } else if x >= right {
                        drop_ids.last().map(|id| (id.clone(), true))
                    } else {
                        let mut edge = left;
                        let mut found = None;
                        for (index, id) in drop_ids.iter().enumerate() {
                            let end = edge + drop_widths[index];
                            if x < end {
                                let after = x >= edge + drop_widths[index] / 2.0;
                                found = Some((id.clone(), after));
                                break;
                            }
                            edge = end;
                        }
                        found.or_else(|| drop_ids.last().map(|id| (id.clone(), true)))
                    };
                    let target = target.filter(|(id, _)| id != &dragged);
                    if this.column_drop_target != target {
                        this.column_drop_target = target;
                        cx.notify();
                    }
                },
            ))
            .on_drop::<DragColumn>(cx.listener(
                |this, payload: &DragColumn, _, cx| {
                    if let Some((target, after)) = this.column_drop_target.clone() {
                        this.move_column(&payload.id, &target, after, cx);
                    }
                },
            ))
            .child(strip)
            .into_any_element()
    }

    fn render_group_header(
        &self,
        group: &Group,
        open: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let key = group.key.clone();
        let open_key = key.clone();
        let project = project_id_from_key(&key);
        let event_count = if matches!(self.view, View::Builtin(BuiltinPerspective::Forecast)) {
            self.forecast_events_for_group(&key).len()
        } else {
            0
        };
        let group_boxes = self.content_group_boxes.clone();
        let group_key = group.key.clone();
        let header_project = project.clone();
        let overlay_key = open_key.clone();
        let mut row =
            div()
                .relative()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        group_boxes.borrow_mut().insert(
                            group_key.clone(),
                            [
                                f32::from(bounds.origin.x),
                                f32::from(bounds.origin.y),
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            ],
                        );
                    }
                })
                .id(super::sid(format!("group:{}", group.key)))
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .pt_3()
                .pb_1()
                .border_b_1()
                .border_color(theme.border_soft)
                .cursor_pointer()
                .hover(|style| style.bg(theme.hover))
                .child({
                    let chevron_key = open_key.clone();
                    // The wrapper leaves the row as the heading target; only
                    // the small inner square folds the section.
                    div()
                        .w(px(16.))
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .id(super::sid(format!("group-toggle:{}", group.key)))
                                .w(px(10.))
                                .h(px(10.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(theme.text_faint)
                                .cursor_pointer()
                                .child(icons::icon(
                                    if open {
                                        Icon::ChevronDown
                                    } else {
                                        Icon::ChevronRight
                                    },
                                    10.0,
                                    theme.text_faint,
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_group_collapsed(chevron_key.clone(), cx);
                                })),
                        )
                })
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text_dim)
                        .child(group.title.clone()),
                )
                .child(widgets::count(
                    theme,
                    group.rows.len() + group.projects.len() + event_count,
                ))
                .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                    let Some(project) = header_project.clone() else {
                        this.toggle_group_collapsed(open_key.clone(), cx);
                        return;
                    };
                    if event.modifiers().platform {
                        this.open_view(View::Project(project), cx);
                        return;
                    }
                    this.inspector_project = Some(project);
                    this.selected.clear();
                    this.anchor = None;
                    this.show_inspector = true;
                    this.save_session();
                    cx.notify();
                }));
        if let Some(project) = project {
            let db = self.store.db();
            if let Some(entity) = db.projects.get(&project) {
                if entity.status != ProjectStatus::Active {
                    row = row.child(widgets::chip(
                        theme,
                        entity.status.label(),
                        if entity.status == ProjectStatus::OnHold {
                            theme.warning
                        } else {
                            theme.text_faint
                        },
                    ));
                }
                if let Some(due) = entity.due {
                    row = row.child(widgets::chip(
                        theme,
                        format!("due {}", human_date(&due, now())),
                        theme.text_dim,
                    ));
                }
            }
        }
        row = row.child(
            div()
                .id(super::sid(format!("group-hit:{}", group.key)))
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(40.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_group_collapsed(overlay_key.clone(), cx);
                })),
        );
        row
    }

    /// True when a fluid metadata field is switched on. The hidable set is
    /// `FLUID_FIELDS`; the title, circle, chevron and drag targets never ask.
    fn fluid_field_visible(&self, id: &str) -> bool {
        !self.hidden_fields.contains(id) && !self.redundant_fields.borrow().contains(id)
    }

    /// The columns on screen. While a divider is being dragged this is the set
    /// frozen at drag start, so a column cannot appear or disappear between two
    /// mouse moves and move the grip out from under the pointer.
    /// The columns on screen for the current pane.
    fn visible_columns<'a>(&'a self, requirements: &BTreeMap<String, f32>) -> Vec<&'a str> {
        let hidden = self.redundant_fields.borrow();
        effective_column_ids(
            &self.columns,
            &hidden,
            &self.pinned_columns,
            self.content_pane_width(),
            requirements,
            &self.column_widths,
        )
    }

    /// Widths the Columns rows paint with right now, after any pane scaling.
    pub(super) fn rendered_column_widths(&self) -> BTreeMap<String, f32> {
        let ids = self.visible_columns(&self.column_requirements);
        let widths = column_widths(
            self.content_pane_width(),
            &ids,
            &self.column_widths,
            self.column_width_basis,
            &self.column_requirements,
        );
        ids.iter()
            .zip(widths)
            .map(|(id, width)| ((*id).to_string(), width.round()))
            .collect()
    }

    /// Width of the middle pane, used to fit the Columns layout.
    pub(super) fn content_pane_width(&self) -> f32 {
        let window = self.window_size.map(|(width, _)| width).unwrap_or(1254.0);
        (window - 240.0 - if self.show_inspector { 320.0 } else { 0.0 }).max(320.0)
    }

    fn render_task_row(
        &self,
        row: &TaskRow,
        indented: bool,
        requirements: &BTreeMap<String, f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let db = self.store.db();
        let Some(task) = db.tasks.get(&row.id) else {
            return div().into_any_element();
        };
        let id = row.id.clone();
        let selected = self.selected.contains(&id);
        let completed = task.completed;
        let flagged = task.flagged;
        let title = task.title.clone();
        let painted_title = title.clone();
        // The columns layout gives the title a known width; cut the display
        // string there so a clipped title ends in an ellipsis instead of a
        // chopped word. The stored title is untouched.
        let display_title = if self.layout == session::RowLayout::Columns {
            let ids = self.visible_columns(requirements);
            let widths = column_widths(
                self.content_pane_width(),
                &ids,
                &self.column_widths,
                self.column_width_basis,
                requirements,
            );
            let budget = (self.content_pane_width()
                - 56.0
                - widths.iter().sum::<f32>()
                - 12.0
                - 34.0)
                .max(0.0);
            elide_title(&task.title, budget)
        } else {
            title.clone()
        };
        let subtask_total = task
            .child_order
            .iter()
            .filter(|child| db.tasks.get(*child).is_some_and(|task| !task.is_trashed()))
            .count();
        let subtask_completed = task
            .child_order
            .iter()
            .filter(|child| {
                db.tasks
                    .get(*child)
                    .is_some_and(|task| !task.is_trashed() && task.completed)
            })
            .count();
        // The badge only counts children the list will actually paint. Done
        // subtasks count once they are kept visible; while they are filtered
        // out they must not turn an empty branch into "[2/0]".
        let shows_done = self.show_completed || self.keep_completed_subtasks;
        let subtask_done = if shows_done { subtask_completed } else { 0 };
        let subtask_open = subtask_total - subtask_completed;
        // [done/total] over the rows that are actually shown, so two visible
        // finished subtasks read "[2/2]", never "[2/0]".
        let subtask_visible = subtask_done + subtask_open;
        let has_children = subtask_visible > 0;
        // Subtasks start collapsed; the disclosure opens a branch. Expanding
        // stays view state, so sorting or grouping never changes it.
        let expanded = self.is_open(&format!("task:{id}"), false);
        let estimate = task.estimate_min;
        let attachment_count = task.attachments.len();
        // A task whose attachments are all links reads better with a chain
        // than a paperclip; a mixed list keeps the paperclip as the umbrella.
        let attachment_links = attachment_count > 0
            && task
                .attachments
                .iter()
                .all(|value| flowlist_core::model::attachment::is_web_link(value));
        let due = db.effective_due(&id);
        let defer = db.effective_defer(&id);
        let planned = db.effective_planned(&id);
        // A nested tag reads as its child name; the parent path is context,
        // not something every row needs to repeat.
        let tags: Vec<String> = task
            .tags
            .iter()
            .filter_map(|tag| db.tags.get(tag).map(|tag| tag.name.clone()))
            .take(3)
            .collect();
        let project = row_project_label(
            db,
            &self.view,
            self.project_label_suppressed(),
            task.project.as_ref(),
        );
        let availability = row.availability.clone();
        let on_hold = db
            .effective_project(&id)
            .and_then(|project| db.projects.get(&project))
            .is_some_and(|project| project.status == ProjectStatus::OnHold);
        let title_id = id.clone();
        let checkbox_id = id.clone();
        let flag_id = id.clone();
        let drop_id = id.clone();
        let disclosure_id = id.clone();
        let drag_payload = DragTask::task(id.clone(), title.clone());
        let disclosure_anchor = self.task_disclosures.clone();
        let disclosure_key = id.to_string();
        let due_color = due
            .map(|stamp| due_color(stamp, &theme))
            .unwrap_or(theme.text_faint);
        // Hover reveals the quiet row actions without leaving a ghost icon
        // in every line of the list.
        let row_group = format!("task-row:{id}");
        let title_color = if completed {
            theme.text_faint
        } else if availability.is_available() {
            theme.text
        } else {
            theme.text_dim
        };

        let root_key = format!("root-after:{id}");
        let root_after = self.content_drop_target.as_deref() == Some(root_key.as_str());
        let root_id = id.clone();
        let drop_root_id = id.clone();
        let row_depth = row.depth;
        // A compact row trims the air, not the content. Nothing here changes
        // the title, circle, chevron or drag targets.
        let compact = self.density == session::Density::Compact;
        let fluid = self.layout == session::RowLayout::Fluid;
        let show_project = self.fluid_field_visible("project");
        let show_dates = self.fluid_field_visible("dates");
        let show_tags = self.fluid_field_visible("tags");
        let show_estimate = self.fluid_field_visible("estimate");
        let show_checklist = self.fluid_field_visible("checklist");
        let show_attachments = self.fluid_field_visible("attachments");
        let show_flag = self.fluid_field_visible("flag");
        let project_meta = show_project.then(|| project.clone()).flatten();
        let tags_meta = if show_tags { tags.clone() } else { Vec::new() };
        let estimate_meta = show_estimate.then_some(estimate).flatten();
        let planned_meta = show_dates.then_some(planned).flatten();
        let due_meta = show_dates.then_some(due).flatten();
        let defer_meta = show_dates
            .then_some(defer)
            .flatten()
            .filter(|stamp| stamp.at > now());
        let show_repeat = self.fluid_field_visible("repeat");
        let repeat_meta = show_repeat
            .then(|| repeat_label(db, &id))
            .flatten();
        let title_line = div()
            .flex()
            .items_center()
            .flex_shrink()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_color(title_color)
            .when(completed, |this| this.line_through())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_ellipsis()
                    .child(display_title),
            );
        let meta_sink = self.task_meta_boxes.clone();
        let meta_probe = id.to_string();
        let meta_line = div()
            .on_children_prepainted(move |bounds, _, _| {
                if bounds.is_empty() {
                    return;
                }
                let mut left = f32::MAX;
                let mut top = f32::MAX;
                let mut right = f32::MIN;
                let mut bottom = f32::MIN;
                for bounds in bounds {
                    left = left.min(f32::from(bounds.origin.x));
                    top = top.min(f32::from(bounds.origin.y));
                    right = right.max(f32::from(bounds.origin.x + bounds.size.width));
                    bottom = bottom.max(f32::from(bounds.origin.y + bounds.size.height));
                }
                meta_sink.borrow_mut().insert(
                    meta_probe.clone(),
                    [left, top, right - left, bottom - top],
                );
            })
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            // Right-edge metadata reads in a fixed order: what is
            // attached, where it lives, what it is tagged, how long it
            // takes, when it is due, then the softer signals.
            .when(subtask_visible > 0 && show_checklist, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme.text_faint)
                        .child(format!("[{subtask_done}/{subtask_visible}]")),
                )
            })
            .when(attachment_count > 0 && show_attachments, |this| {
                this.child(
                    div()
                        .id(super::sid(format!("attachments:{}", row.id)))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(theme.text_faint)
                        .flow_tip(
                            self,
                            cx,
                            theme,
                            format!(
                                "{attachment_count} {}{}",
                                if attachment_links {
                                    "link"
                                } else {
                                    "attachment"
                                },
                                if attachment_count == 1 { "" } else { "s" }
                            ),
                        )
                        .child(icons::icon(
                            if attachment_links {
                                Icon::Link
                            } else {
                                Icon::Paperclip
                            },
                            11.0,
                            theme.text_faint,
                        ))
                        .child(attachment_count.to_string()),
                )
            })
            .when_some(project_meta, |this, project| {
                this.child(div().text_xs().text_color(theme.text_faint).child(project))
            })
            .children(tags_meta.into_iter().map(|tag| widgets::tag_chip(theme, tag)))
            .when_some(estimate_meta, |this, minutes| {
                this.child(widgets::chip(
                    theme,
                    format_duration(minutes),
                    theme.text_faint,
                ))
            })
            .when_some(planned_meta, |this, stamp| {
                let label = human_date(&stamp, now());
                this.child(
                    div()
                        .id(super::sid(format!("planned:{}", row.id)))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(theme.text_faint)
                        .flow_tip(self, cx, theme, format!("Planned {label}"))
                        .child(date_icon(Icon::PlannedDate, theme.text_faint))
                        .child(label),
                )
            })
            .when_some(due_meta, |this, stamp| {
                let label = human_date(&stamp, now());
                this.child(
                    div()
                        .id(super::sid(format!("due:{}", row.id)))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(due_color)
                        .flow_tip(self, cx, theme, format!("Due {label}"))
                        .child(date_icon(Icon::DueDate, due_color))
                        .child(label),
                )
            })
            .when_some(defer_meta, |this, stamp| {
                this.child(widgets::chip_with_icon(
                    theme,
                    Icon::DeferDate,
                    human_date(&stamp, now()),
                    theme.text_faint,
                ))
            })
            .when_some(repeat_meta, |this, label| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(theme.text_faint)
                        .child(icons::icon(Icon::Repeat, 11.0, theme.text_faint))
                        .child(label),
                )
            })
            .when(!availability.is_available() && !completed, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(availability.label()),
                )
            });
        let flag_color = if flagged {
            super::theme::priority_color(theme, Priority::High)
        } else {
            theme.text_faint
        };
        let flag_sink = self.task_flag_boxes.clone();
        let flag_probe = flag_id.to_string();
        let flag = div()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(bounds) = bounds.first() {
                    flag_sink.borrow_mut().insert(
                        flag_probe.clone(),
                        [
                            f32::from(bounds.origin.x),
                            f32::from(bounds.origin.y),
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        ],
                    );
                }
            })
            .id(super::sid(format!("flag:{}", flag_id)))
            .w(px(12.))
            .text_color(flag_color)
            .opacity(if flagged { 1.0 } else { 0.0 })
            .cursor_pointer()
            .group_hover(row_group.clone(), |style| style.opacity(1.0))
            .hover(|style| style.opacity(1.0))
            .flow_tip(
                self,
                cx,
                theme,
                if flagged {
                    "Unflag task (!)"
                } else {
                    "Flag task (!)"
                },
            )
            .child(icons::icon(Icon::Flagged, 12.0, flag_color))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_flag(flag_id.clone(), cx);
            }));
        let disclosure = has_children.then(|| {
            div()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        disclosure_anchor.borrow_mut().insert(
                            disclosure_key.clone(),
                            [
                                f32::from(bounds.origin.x),
                                f32::from(bounds.origin.y),
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            ],
                        );
                    }
                })
                .child(
                    div()
                        .id(super::sid(format!("disclosure:{}", disclosure_id)))
                        .flex()
                        .items_center()
                        .h_full()
                        .gap_1()
                        // The gaps either side of the chevron are toggle
                        // targets, so a small chevron is not a pixel hunt.
                        // The right pad is one task circle (16px), which is
                        // also the gap before the flag.
                        .pl(px(8.))
                        .pr(px(16.))
                        .text_color(theme.text_faint)
                        .flow_tip(
                            self,
                            cx,
                            theme,
                            if expanded {
                                "Collapse subtasks"
                            } else {
                                "Expand subtasks"
                            },
                        )
                        .child(icons::icon(
                            if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            12.0,
                            theme.text_faint,
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_branch_open(format!("task:{}", disclosure_id), !expanded);
                            cx.notify();
                        })),
                )
                .into_any_element()
        });
        let hold_message = if completed {
            "Project on hold. Set it active to edit the task."
        } else {
            "Project on hold. Set it active before completing tasks."
        };
        let checkbox = {
            let check = div()
                .id(super::sid(format!("check:{}", checkbox_id)))
                .flow_tip(
                    self,
                    cx,
                    theme,
                    if on_hold {
                        "Project on hold — set it active first"
                    } else if completed {
                        "Reopen task (x)"
                    } else {
                        "Complete task (x)"
                    },
                )
                .child(widgets::checkbox(
                    theme,
                    completed,
                    theme.accent,
                    task.priority
                        .map(|priority| super::theme::priority_color(theme, priority)),
                ));
            if on_hold {
                check
                    .opacity(0.6)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toast = Some(hold_message.to_string());
                        cx.notify();
                    }))
            } else {
                check.on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_complete(checkbox_id.clone(), cx);
                }))
            }
        };
        // The circle, title and chevron are shared by both layouts. The
        // chevron belongs to the title, so it comes first; the fluid flag
        // follows it before the row's spare space.
        let leading = div()
            .flex()
            .items_center()
            .flex_shrink()
            .min_w_0()
            .overflow_hidden()
            .child(checkbox)
            .child(title_line.pl(px(8.)))
            .when_some(disclosure, |this, disclosure| this.child(disclosure));
        let content = if fluid {
            // Title and flag stay together on the left. The metadata is the
            // other end of the row: right-aligned when it fits, on its own
            // line under the title when the pane is too narrow.
            let first_line = leading.when(show_flag, |this| {
                // With a chevron, its hit area carries the one-circle gap.
                // Without one, keep the same one-circle gap before the flag.
                this.child(flag.when(!has_children, |this| this.ml(px(16.))))
            });
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .pl_2()
                .pr_4()
                .bg(if root_after {
                    theme.accent_soft
                } else if selected {
                    theme.selection
                } else {
                    theme.clear
                })
                .cursor_pointer()
                .hover(|style| style.bg(theme.hover))
                .border_b_1()
                .border_color(theme.border_soft)
                .child(first_line)
                .child(meta_line)
        } else {
            let ids = self.visible_columns(requirements);
            let widths: Vec<f32> = column_widths(
                self.content_pane_width(),
                &ids,
                &self.column_widths,
                self.column_width_basis,
                requirements,
            )
            .into_iter()
            .map(|width| width.round())
            .collect();
            let total: f32 = widths.iter().sum();
            let value_align = self.store.db().settings.column_value_align;
            // A definite title width lets the text ellipsize instead of being
            // clipped mid-word by the next column.
            let titles_width =
                (self.content_pane_width() - 56.0 - total - 12.0).max(0.0);
            let leading = leading.w(px(titles_width));
            // A separate flex line keeps the cells tight against each other:
            // reusing `leading` would put its 8px gap between every column.
            let mut line = div()
                .flex()
                .items_center()
                .flex_1()
                .min_w_0()
                .child(leading)
                .child(div().flex_grow());
            let mut flag = Some(flag);
            let mut prefix = 0.0;
            for (index, column) in ids.iter().enumerate() {
                let width = widths.get(index).copied().unwrap_or(COLUMN_MIN);
                let cell_id = id.clone();
                let cell_key = format!("cell:{id}:{column}");
                let cell_sink = self.column_boxes.clone();
                let highlighted = self.highlighted_column.as_deref() == Some(*column);
                let value_key = format!("value:{id}:{column}");
                let anchor_key_base = value_key.clone();
                let value_sink = self.column_boxes.clone();
                let mut cell = div()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            value_sink
                                .borrow_mut()
                                .insert(value_key.clone(), bounds_box(bounds));
                        }
                    })
                    .relative()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .when(value_align == flowlist_core::model::ColumnAlign::Left, |this| {
                        this.justify_start()
                    })
                    .when(value_align == flowlist_core::model::ColumnAlign::Center, |this| {
                        this.justify_center()
                    })
                    .when(value_align == flowlist_core::model::ColumnAlign::Right, |this| {
                        this.justify_end()
                    })
                    .text_align(match value_align {
                        flowlist_core::model::ColumnAlign::Left => TextAlign::Left,
                        flowlist_core::model::ColumnAlign::Center => TextAlign::Center,
                        flowlist_core::model::ColumnAlign::Right => TextAlign::Right,
                    })
                    .w(px(width))
                    .flex_shrink_0()
                    .when(index == 0, |this| this.ml(px(12.)))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .text_ellipsis()
                    .px_1()
                    .text_xs()
                    .text_color(theme.text_faint)
                    .when(highlighted, |this| {
                        this.bg(theme.accent_soft).text_color(theme.text)
                    });
                cell = match *column {
                    "project" => cell.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_ellipsis()
                            .child(project.clone().unwrap_or_default()),
                    ),
                    "tags" => {
                        let text = tags
                            .iter()
                            .map(|tag| format!("#{tag}"))
                            .collect::<Vec<_>>()
                            .join(" ");
                        cell.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_ellipsis()
                                .child(text),
                        )
                    }
                    "due" => {
                        let sink = cell_sink.clone();
                        let key = cell_key.clone();
                        let anchor_key = anchor_key_base.clone();
                        let anchor_boxes = self.column_boxes.clone();
                        let mut content = div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    sink.borrow_mut()
                                        .insert(key.clone(), bounds_box(bounds));
                                }
                            })
                            .id(super::sid(format!("cell:{id}:due")))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .w_full()
                            .h_full()
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.hover))
                            .on_click(cx.listener(
                                move |this, event: &gpui::ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    let gpui::ClickEvent::Mouse(mouse) = event else {
                                        return;
                                    };
                                    let position = anchor_boxes
                                        .borrow()
                                        .get(&anchor_key)
                                        .map(|[x, y, width, height]| {
                                            gpui::point(
                                                px(x + width / 2.0),
                                                px(y + height),
                                            )
                                        })
                                        .unwrap_or(mouse.up.position);
                                    this.open_inline_date(
                                        cell_id.clone(),
                                        super::DateField::Due,
                                        position,
                                        cx,
                                    );
                                },
                            ));
                        if let Some(stamp) = due {
                            let label = human_date(&stamp, now());
                            content = content
                                .text_color(due_color)
                                .child(date_icon(Icon::DueDate, due_color))
                                .child(label);
                        }
                        cell.child(content)
                    }
                    "defer" => {
                        let sink = cell_sink.clone();
                        let key = cell_key.clone();
                        let anchor_key = anchor_key_base.clone();
                        let anchor_boxes = self.column_boxes.clone();
                        let mut content = div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    sink.borrow_mut()
                                        .insert(key.clone(), bounds_box(bounds));
                                }
                            })
                            .id(super::sid(format!("cell:{id}:defer")))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .w_full()
                            .h_full()
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.hover))
                            .on_click(cx.listener(
                                move |this, event: &gpui::ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    let gpui::ClickEvent::Mouse(mouse) = event else {
                                        return;
                                    };
                                    let position = anchor_boxes
                                        .borrow()
                                        .get(&anchor_key)
                                        .map(|[x, y, width, height]| {
                                            gpui::point(
                                                px(x + width / 2.0),
                                                px(y + height),
                                            )
                                        })
                                        .unwrap_or(mouse.up.position);
                                    this.open_inline_date(
                                        cell_id.clone(),
                                        super::DateField::Defer,
                                        position,
                                        cx,
                                    );
                                },
                            ));
                        if let Some(stamp) = defer.filter(|stamp| stamp.at > now()) {
                            let label = human_date(&stamp, now());
                            content = content
                                .child(date_icon(Icon::DeferDate, theme.text_faint))
                                .child(label);
                        }
                        cell.child(content)
                    }
                    "planned" => {
                        let sink = cell_sink.clone();
                        let key = cell_key.clone();
                        let anchor_key = anchor_key_base.clone();
                        let anchor_boxes = self.column_boxes.clone();
                        let mut content = div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    sink.borrow_mut()
                                        .insert(key.clone(), bounds_box(bounds));
                                }
                            })
                            .id(super::sid(format!("cell:{id}:planned")))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .w_full()
                            .h_full()
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.hover))
                            .on_click(cx.listener(
                                move |this, event: &gpui::ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    let gpui::ClickEvent::Mouse(mouse) = event else {
                                        return;
                                    };
                                    let position = anchor_boxes
                                        .borrow()
                                        .get(&anchor_key)
                                        .map(|[x, y, width, height]| {
                                            gpui::point(
                                                px(x + width / 2.0),
                                                px(y + height),
                                            )
                                        })
                                        .unwrap_or(mouse.up.position);
                                    this.open_inline_date(
                                        cell_id.clone(),
                                        super::DateField::Planned,
                                        position,
                                        cx,
                                    );
                                },
                            ));
                        if let Some(stamp) = planned {
                            let label = human_date(&stamp, now());
                            content = content
                                .child(date_icon(Icon::PlannedDate, theme.text_faint))
                                .child(label);
                        }
                        cell.child(content)
                    }
                    "estimate" => match estimate {
                        Some(minutes) => cell.child(format_duration(minutes)),
                        None => cell,
                    },
                    "checklist" => {
                        let cell_id = id.clone();
                        cell.child(
                            div()
                                .id(super::sid(format!("cell:{id}:checklist")))
                                .flex()
                                .items_center()
                                .justify_center()
                                .w_full()
                                .h_full()
                                .cursor_pointer()
                                .hover(|style| style.bg(theme.hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.select_only(cell_id.clone());
                                    if this.show_inspector {
                                        this.inspector_tab = super::InspectorTab::Subtasks;
                                    }
                                    cx.notify();
                                }))
                                .when(subtask_visible > 0, |this| {
                                    this.child(format!("[{subtask_done}/{subtask_visible}]"))
                                }),
                        )
                    }
                    "flag" => {
                        let cell_id = id.clone();
                        cell.child(
                            div()
                                .id(super::sid(format!("cell:{id}:flag")))
                                .flex()
                                .items_center()
                                .justify_center()
                                .w_full()
                                .h_full()
                                .cursor_pointer()
                                .hover(|style| style.bg(theme.hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_flag(cell_id.clone(), cx);
                                }))
                                .when_some(flag.take(), |this, flag| this.child(flag)),
                        )
                    }
                    _ => cell,
                };
                let drag = DragColumnResize {
                    id: column.to_string(),
                    index,
                    widths: widths.clone(),
                    prefix,
                    total,
                    from_left: false,
                };
                if index == 0 {
                    // The leading divider is a full resize handle: dragging
                    // it changes the first column and lets the title take the
                    // difference.
                    let lead_key = format!("lead:{column}");
                    let lead_sink = self.column_boxes.clone();
                    cell = cell.child(
                        div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    lead_sink
                                        .borrow_mut()
                                        .insert(lead_key.clone(), bounds_box(bounds));
                                }
                            })
                            .id(super::sid(format!("column-lead:{column}")))
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(px(5.))
                            .flex()
                            .items_center()
                            .justify_start()
                            .cursor(CursorStyle::ResizeLeftRight)
                            .hover(|style| style.bg(theme.border))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| cx.stop_propagation()),
                            )
                            .on_drag(
                                DragColumnResize {
                                    id: column.to_string(),
                                    index: 0,
                                    widths: widths.clone(),
                                    prefix: 0.0,
                                    total,
                                    from_left: true,
                                },
                                column_resize_ghost,
                            )
                            .child(div().w(px(1.)).h_full().bg(theme.separator())),
                    );
                }
                // The divider sits between two columns. The last column has
                // no trailing edge, so it cannot look like another column is
                // waiting to the right. Its width still changes from the
                // divider to its left.
                if index + 1 < ids.len() {
                    let grip_key = format!("resize:{column}");
                    let grip_sink = self.column_boxes.clone();
                    cell = cell.child(
                        div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    grip_sink
                                        .borrow_mut()
                                        .insert(grip_key.clone(), bounds_box(bounds));
                                }
                            })
                            .id(super::sid(format!("column-grip:{column}")))
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom_0()
                            .w(px(5.))
                            .flex()
                            .items_center()
                            .justify_end()
                            .cursor(CursorStyle::ResizeLeftRight)
                            .hover(|style| style.bg(theme.border))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| cx.stop_propagation()),
                            )
                            .on_drag(drag, column_resize_ghost)
                            .child(div().w(px(1.)).h_full().bg(theme.separator())),
                    );
                }
                prefix += width;
                line = line.child(cell);
            }
            // The columns sit at the right edge, so the pointer's distance
            // from that edge minus the trailing widths gives the dragged
            // column's new width without any accumulated drift.
            line = line
                .on_drag_move::<DragColumnResize>(cx.listener(
                    |this, event: &DragMoveEvent<DragColumnResize>, _, cx| {
                        let drag = {
                            let drag = event.drag(cx);
                            (
                                drag.id.clone(),
                                drag.widths.clone(),
                                drag.prefix,
                                drag.total,
                                drag.from_left,
                            )
                        };
                        let (id, widths, prefix, total, from_left) = drag;
                        let right = f32::from(event.bounds.origin.x + event.bounds.size.width);
                        let pointer = f32::from(event.event.position.x);
                        let desired = if from_left {
                            let usable = column_usable_width(this.content_pane_width());
                            let first_right = (right - total) + widths[0];
                            let max = (usable - (total - widths[0])).max(COLUMN_MIN);
                            (first_right - pointer).clamp(COLUMN_MIN, max)
                        } else {
                            (pointer + 2.5 - (right - total) - prefix).max(COLUMN_MIN)
                        };
                        this.resize_column_drag(&id, &widths, desired, from_left, cx);
                    },
                ))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.finish_column_resize(cx)),
                );
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .pl_2()
                .pr_4()
                .bg(if root_after {
                    theme.accent_soft
                } else if selected {
                    theme.selection
                } else {
                    theme.clear
                })
                .cursor_pointer()
                .hover(|style| style.bg(theme.hover))
                .border_b_1()
                .border_color(theme.border_soft)
                .child(line)
        };
        // A highlighted row reads as a bar. Both the selected and hover
        // fills use the sidebar's leading-corner curve.
        let content = content.rounded_l_md();
        let base = div()
            .id(super::sid(format!("task:{}", id)))
            .group(row_group.clone())
            .flex()
            .items_start()
            .gap_2()
            .min_h(px(if compact { 24. } else { 32. }))
            .w_full()
            .pl(px(18.0 + if indented { 36.0 } else { 0.0 } + row.depth as f32 * 18.0))
            .py(px(if compact { 1. } else { 4. }))
            .text_sm()
            .cursor_pointer()
            .when(on_hold, |this| this.opacity(0.55))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus_handle);
                    if this.focus != FocusArea::Content {
                        if this.focus == FocusArea::Field {
                            this.editing = None;
                            this.field_error = None;
                            this.draft_task = None;
                        }
                        this.focus = FocusArea::Content;
                        this.checklist_cursor = None;
                        this.vim.reset();
                        cx.notify();
                    }
                }),
            )
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                let mods = event.modifiers();
                let double = match event {
                    gpui::ClickEvent::Mouse(mouse) => mouse.down.click_count >= 2,
                    _ => false,
                };
                if mods.shift {
                    this.select_range_to(title_id.clone());
                } else if mods.platform {
                    this.toggle_selection(title_id.clone());
                } else {
                    this.select_only(title_id.clone());
                    this.anchor = Some(title_id.clone());
                }
                if double {
                    this.show_inspector = true;
                    this.begin_edit(EditField::Title, cx);
                } else {
                    this.save_session();
                }
                cx.notify();
            }))
            .on_drag(drag_payload, move |payload, position, window, cx| {
                ghost(payload, position, window, cx, theme)
            })
            .on_drag_move::<DragTask>(cx.listener(
                move |this, event: &DragMoveEvent<DragTask>, _, cx| {
                    // The bottom of a root row is a large, forgiving zone for
                    // moving a subtask back out to the project root.
                    let bottom = event.bounds.origin.y + event.bounds.size.height;
                    let near_bottom = row_depth == 0
                        && event.event.position.y > bottom - event.bounds.size.height * 0.30;
                    let target = near_bottom.then(|| format!("root-after:{root_id}"));
                    this.set_content_drop_target(target, cx);
                },
            ))
            .on_drop::<DragTask>(cx.listener(move |this, payload: &DragTask, _, cx| {
                let key = format!("root-after:{drop_root_id}");
                if this.content_drop_target.as_deref() == Some(key.as_str()) {
                    this.drop_on_root(Some(drop_root_id.clone()), payload, cx);
                } else {
                    this.drop_on_task(drop_id.clone(), payload, cx);
                }
            }))
            .child(content);
        self.content_rows.borrow_mut().push((
            id.to_string(),
            row.depth,
            painted_title,
            has_children,
        ));
        let boxes = self.content_row_boxes.clone();
        let key = id.to_string();
        div()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(bounds) = bounds.first() {
                    boxes.borrow_mut().insert(
                        key.clone(),
                        [
                            f32::from(bounds.origin.x),
                            f32::from(bounds.origin.y),
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        ],
                    );
                }
            })
            .child(base)
            .into_any_element()
    }

    fn render_project_banner(&self, id: &ProjectId, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let db = self.store.db();
        let Some(project) = db.projects.get(id) else {
            return div();
        };
        let (done, total) = db.project_progress(id);
        let project_id = id.clone();
        let next_status = match project.status {
            ProjectStatus::Active => ProjectStatus::OnHold,
            ProjectStatus::OnHold => ProjectStatus::Active,
            ProjectStatus::Done => ProjectStatus::Active,
            ProjectStatus::Dropped => ProjectStatus::Active,
        };
        let notes = project.notes.clone();
        let next_review = project.next_review;
        let interval = project.review_interval_days;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .mx_4()
            .mb_2()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.raised)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(widgets::icon_spec(&project.icon, 15.0, theme.text_dim))
                            .child(widgets::progress(theme, done, total))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_faint)
                                    .child(format!("{done}/{total}")),
                            ),
                    )
                    .child({
                        let edit_id = id.clone();
                        div()
                            .id("banner-review-interval")
                            .flex()
                            .flex_1()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(theme.text_dim)
                            .cursor_pointer()
                            .hover(|style| style.text_color(theme.text))
                            .flow_tip(self, cx, theme, "Change how often this project is reviewed")
                            .child(format!(
                                "Review {} · every {} day(s)",
                                next_review.format("%b %-d"),
                                interval
                            ))
                            .child(icons::icon(Icon::ChevronRight, 10.0, theme.text_faint))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let modal =
                                    super::modals::Modal::review_interval(this, edit_id.clone());
                                this.open_modal(modal, cx);
                            }))
                    })
                    .child(
                        div()
                            .id("project-status")
                            .cursor_pointer()
                            .child(widgets::chip(
                                theme,
                                project.status.label(),
                                if project.status == ProjectStatus::Active {
                                    theme.success
                                } else {
                                    theme.warning
                                },
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.execute(Command::SetProjectStatus {
                                    id: project_id.clone(),
                                    status: next_status,
                                });
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("project-kind")
                            .cursor_pointer()
                            .flow_tip(self, cx, theme, "Click to change the project type")
                            .child(widgets::chip(
                                theme,
                                project.effective_kind().label(),
                                theme.text_dim,
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let View::Project(id) = this.view.clone() {
                                    if let Some(project) = this.store.db().projects.get(&id) {
                                        let kind = project.effective_kind().next();
                                        this.execute(Command::UpdateProject {
                                            id: id.clone(),
                                            patch: ProjectPatch {
                                                kind: Some(kind),
                                                ..Default::default()
                                            },
                                        });
                                    }
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("review-now")
                            .cursor_pointer()
                            .text_xs()
                            .text_color(theme.accent)
                            .child("Review now")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let View::Project(id) = this.view.clone() {
                                    this.execute(Command::CompleteReview {
                                        id,
                                        reviewed_on: local_date(now()),
                                    });
                                }
                                cx.notify();
                            })),
                    ),
            )
            .when(!notes.is_empty(), |this| {
                this.child(div().text_sm().text_color(theme.text_dim).child(notes))
            })
    }

    /// Projects grouped by the day their review comes due. The Review
    /// calendar and the list both read this, so completing a review moves the
    /// marker in one place.
    fn review_projects_by_day(&self) -> BTreeMap<NaiveDate, Vec<ProjectId>> {
        let db = self.store.db();
        let mut days: BTreeMap<NaiveDate, Vec<ProjectId>> = BTreeMap::new();
        for project in db.projects.values() {
            if !project.status.is_open() || !self.focus_allows_project(&project.id) {
                continue;
            }
            days.entry(project.next_review)
                .or_default()
                .push(project.id.clone());
        }
        for ids in days.values_mut() {
            ids.sort_by_cached_key(|id| db.projects[id].name.to_lowercase());
        }
        days
    }

    /// The compact Review calendar that sits beside the queue. Project icons
    /// keep it readable in a narrow pane; the queue is the detail view.
    fn render_review_calendar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let db = self.store.db();
        let today = local_date(now());
        let first = self.review_month;
        let days = self.review_projects_by_day();
        let (grid_start, _, weeks) = month_grid(first);
        let cell_height = 58.0;
        let selected = self.review_date;
        let width = self.review_calendar_width.clamp(260.0, 420.0);
        let max_chips = if width < 300.0 { 1 } else { 2 };

        let month_count = days
            .iter()
            .filter(|(date, _)| date.month() == first.month() && date.year() == first.year())
            .map(|(_, ids)| ids.len())
            .sum::<usize>();

        let header = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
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
                                    .child("Reviews"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_faint)
                                    .child(format!("{month_count} this month")),
                            ),
                    )
                    .child(
                        div()
                            .id("review-hide")
                            .flow_tip(self, cx, theme, "Hide the review calendar")
                            .child(widgets::icon_button(theme, Icon::ChevronRight, false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.review_calendar_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(first.format("%B %Y").to_string()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("review-prev")
                                    .flow_tip(self, cx, theme, "Previous month")
                                    .child(widgets::button(theme, "‹", false))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.review_month = add_months(this.review_month, -1);
                                        this.review_date = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("review-today")
                                    .flow_tip(self, cx, theme, "Jump to today")
                                    .child(widgets::button(theme, "Today", false))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let today = local_date(now());
                                        this.review_month =
                                            NaiveDate::from_ymd_opt(today.year(), today.month(), 1)
                                                .unwrap_or(today);
                                        this.review_date = Some(today);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("review-next")
                                    .flow_tip(self, cx, theme, "Next month")
                                    .child(widgets::button(theme, "›", false))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.review_month = add_months(this.review_month, 1);
                                        this.review_date = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );

        let mut grid = calendar_grid(theme);
        for week in 0..weeks {
            let mut row = div().flex().w_full().when(week + 1 < weeks, |this| {
                this.border_b_1().border_color(theme.border_soft)
            });
            for weekday in 0..7 {
                let date = grid_start + Duration::days((week * 7 + weekday) as i64);
                let in_month = date.month() == first.month() && date.year() == first.year();
                let is_today = date == today;
                let is_selected = selected == Some(date);
                let ids = days.get(&date).cloned().unwrap_or_default();
                let count = ids.len();
                let select_month =
                    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);
                let mut cell = div()
                    .id(super::sid(format!("review-date:{date}")))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h(px(cell_height))
                    .gap_1()
                    .px_1()
                    .py_1()
                    .when(weekday < 6, |this| {
                        this.border_r_1().border_color(theme.border_soft)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.hover))
                    .when(is_selected, |this| this.bg(theme.selection))
                    .when(!in_month, |this| this.opacity(0.42))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.review_date == Some(date) {
                            this.review_date = None;
                        } else {
                            this.review_date = Some(date);
                            this.review_month = select_month;
                        }
                        cx.notify();
                    }))
                    .on_drop::<DragReviewProject>(
                        cx.listener(move |this, payload: &DragReviewProject, _, cx| {
                            this.reschedule_review(payload.id.clone(), date, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(calendar_day_number(theme, date, in_month, is_today))
                            .when(count > 0, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.text_faint)
                                        .child(count.to_string()),
                                )
                            }),
                    );

                if count > 0 {
                    let mut chips = div().flex().items_center().gap(px(2.));
                    for project_id in ids.iter().take(max_chips) {
                        let Some(project) = db.projects.get(project_id) else {
                            continue;
                        };
                        let open_id = project_id.clone();
                        let drag_id = project_id.clone();
                        let project_name = project.name.clone();
                        let drag_label = project_name.clone();
                        let project_icon = project.icon.clone();
                        let open_date = date;
                        let open_month = select_month;
                        chips = chips.child(
                            div()
                                .id(super::sid(format!("review-chip:{project_id}")))
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(16.))
                                .rounded_sm()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.raised)
                                .cursor_pointer()
                                .flow_tip(
                                    self,
                                    cx,
                                    theme,
                                    format!("{project_name} · drag to reschedule"),
                                )
                                .child(widgets::icon_spec(&project_icon, 10.0, theme.text_dim))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.review_date = Some(open_date);
                                    this.review_month = open_month;
                                    this.open_view(View::Project(open_id.clone()), cx);
                                }))
                                .on_drag(
                                    DragReviewProject::project(drag_id, drag_label),
                                    move |payload, position, window, cx| {
                                        review_project_ghost(payload, position, window, cx, theme)
                                    },
                                ),
                        );
                    }
                    cell = cell.child(chips);
                }

                row = row.child(div().flex_1().min_w_0().h_full().child(cell));
            }
            grid = grid.child(row);
        }

        div()
            .relative()
            .flex()
            .flex_col()
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .overflow_hidden()
            .border_l_1()
            .border_color(theme.border_soft)
            .bg(theme.bg)
            .on_drag_move::<DragReviewResize>(cx.listener(
                |this, event: &DragMoveEvent<DragReviewResize>, _, cx| {
                    let right = f32::from(event.bounds.origin.x + event.bounds.size.width);
                    let width = right - f32::from(event.event.position.x);
                    this.review_calendar_width = width.clamp(260.0, 420.0);
                    cx.notify();
                },
            ))
            .child(
                div()
                    .id("review-resize")
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(5.))
                    .cursor(CursorStyle::ResizeLeftRight)
                    .flow_tip(self, cx, theme, "Drag to resize the review calendar")
                    .hover(|style| style.bg(theme.hover))
                    .on_drag(DragReviewResize, review_resize_ghost),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .gap_2()
                    .px_3()
                    .pt_2()
                    .pb_3()
                    .child(header)
                    .child(calendar_weekdays(theme))
                    .child(grid),
            )
    }

    /// The collapsed Review calendar: a slim strip that keeps the next review
    /// visible while the queue gets the whole width.
    fn render_review_strip(&self, cx: &mut Context<Self>, wide: bool) -> impl IntoElement {
        let theme = self.theme;
        let db = self.store.db();
        let today = local_date(now());
        let mut due = 0;
        let mut total = 0;
        let mut next: Option<NaiveDate> = None;
        for project in db.projects.values() {
            if !project.status.is_open() || !self.focus_allows_project(&project.id) {
                continue;
            }
            total += 1;
            if project.next_review <= today {
                due += 1;
            } else {
                next = Some(next.map_or(project.next_review, |date| date.min(project.next_review)));
            }
        }
        let text = if total == 0 {
            "Reviews · no projects".to_string()
        } else {
            let next = next
                .map(|date| date.format("%b %-d").to_string())
                .unwrap_or_else(|| "none".to_string());
            format!("Reviews · {} due · next {}", due, next)
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(theme.border_soft)
            .text_xs()
            .text_color(theme.text_dim)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icons::icon(Icon::Calendar, 12.0, theme.text_faint))
                    .child(text),
            )
            .when(wide, |this| {
                this.child(
                    div()
                        .id("review-show")
                        .child(widgets::button(theme, "Show calendar", false))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.review_calendar_open = true;
                            cx.notify();
                        })),
                )
            })
    }

    /// Move a project's next review to a day dropped on the calendar. This
    /// goes through the command layer, so it is one undo step.
    fn reschedule_review(&mut self, id: ProjectId, date: NaiveDate, cx: &mut Context<Self>) {
        self.execute(Command::UpdateProject {
            id,
            patch: ProjectPatch {
                next_review: Some(date),
                ..Default::default()
            },
        });
        self.review_date = Some(date);
        self.review_month = NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);
        cx.notify();
    }

    fn render_review(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let db = self.store.db();
        let at = now();
        let today = local_date(at);
        let selected = self.review_date;
        let mut projects: Vec<ProjectId> = db
            .projects
            .values()
            .filter(|project| project.status.is_open())
            .map(|project| project.id.clone())
            .filter(|project| self.focus_allows_project(project))
            .filter(|id| selected.is_none_or(|date| db.projects[id].next_review == date))
            .collect();
        projects.sort_by(|a, b| {
            let left = &db.projects[a];
            let right = &db.projects[b];
            left.next_review
                .cmp(&right.next_review)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });

        let mut list = div().flex().flex_col().gap_2().p_4();
        if let Some(date) = selected {
            list = list.child(
                div()
                    .id("review-all-dates")
                    .child(widgets::button(
                        theme,
                        format!("All reviews · {}", date.format("%b %-d")),
                        true,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.review_date = None;
                        cx.notify();
                    })),
            );
        }
        if projects.is_empty() {
            let (title, detail) = match selected {
                Some(date) => (
                    format!("No reviews on {}", date.format("%-d %b")),
                    "Pick another day, or clear the day filter.".to_string(),
                ),
                None => (
                    "No projects to review".to_string(),
                    "Projects appear here on their review date.".to_string(),
                ),
            };
            return list.child(self.render_empty(title, detail));
        }
        for id in projects {
            let project = &db.projects[&id];
            let due = project.next_review <= today;
            let (done, total) = db.project_progress(&id);
            let open_id = id.clone();
            let review_id = id.clone();
            let drop_id = id.clone();
            let drag_id = id.clone();
            let drag_label = project.name.clone();
            list = list.child(
                div()
                    .id(super::sid(format!("review:{}", id)))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(if due { theme.warning } else { theme.border })
                    .bg(theme.raised)
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_view(View::Project(open_id.clone()), cx)
                    }))
                    .on_drop::<DragTask>(cx.listener(move |this, payload: &DragTask, _, cx| {
                        this.drop_on_project(drop_id.clone(), payload, cx)
                    }))
                    .on_drag(
                        DragReviewProject::project(drag_id, drag_label),
                        move |payload, position, window, cx| {
                            review_project_ghost(payload, position, window, cx, theme)
                        },
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(project.name.clone()),
                            )
                            .child(widgets::chip(
                                theme,
                                if due {
                                    "Review due".to_string()
                                } else {
                                    format!("Review {}", project.next_review.format("%b %-d"))
                                },
                                if due { theme.warning } else { theme.text_faint },
                            ))
                            .child(
                                div()
                                    .id("review-now")
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(theme.accent)
                                    .text_xs()
                                    .text_color(theme.accent)
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme.selection))
                                    .child("Mark reviewed")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.execute(Command::CompleteReview {
                                            id: review_id.clone(),
                                            reviewed_on: local_date(now()),
                                        });
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w(px(160.))
                                    .child(widgets::progress(theme, done, total)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_faint)
                                    .child(format!("{done}/{total} complete")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.success)
                                    .child(project.status.label()),
                            ),
                    ),
            );
        }
        list
    }

    fn render_nearby(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let db = self.store.db();
        let at = now();
        let home = db.settings.home_tag.clone();
        let view = self
            .nearby_view
            .clone()
            .filter(|_| self.nearby_view_home == home);
        let origin = view
            .as_ref()
            .map(|(geo, _)| *geo)
            .or_else(|| db.nearby_origin());
        if origin.is_none() && !self.nearby_all {
            let mut empty = div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .p_8()
                .child(self.render_empty(
                    "Set where Nearby measures from",
                    "Find a place, or create a geotag. Flowlist does not read your device location.",
                ));
            empty = empty.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("find-place")
                            .child(widgets::button(theme, "Find a place", true))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_modal(super::modals::Modal::place_search(this), cx)
                            })),
                    )
                    .child(
                        div()
                            .id("new-geotag")
                            .child(widgets::button(theme, "New geotag", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_modal(super::modals::Modal::new_tag(this), cx)
                            })),
                    )
                    .child(
                        div()
                            .id("all-geotags-empty")
                            .child(widgets::button(theme, "All places", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.nearby_all = true;
                                this.nearby_center = None;
                                this.nearby_map.borrow_mut().zoom = 1.0;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("set-location")
                            .child(widgets::button(theme, "Advanced coordinates", false))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_modal(super::modals::Modal::location(this), cx)
                            })),
                    ),
            );
            return empty.into_any_element();
        }

        let all = self.nearby_all;
        let home_name = db.nearby_origin_name();
        let origin_name = view
            .as_ref()
            .map(|(_, name)| name.clone())
            .or_else(|| home_name.clone());
        let (mut hits, mut places) = if all {
            let mut places = query::located_places(db, origin, at);
            for place in &mut places {
                place.tasks.retain(|id| self.focus_allows_task(id));
            }
            places.retain(|place| !place.tasks.is_empty());
            (Vec::new(), places)
        } else {
            let origin = origin.expect("an origin was checked above");
            let mut hits = query::nearby_from(db, origin, at);
            hits.retain(|hit| self.focus_allows_task(&hit.task));
            let mut places = query::nearby_places_from(db, origin, at);
            for place in &mut places {
                place.tasks.retain(|id| self.focus_allows_task(id));
            }
            places.retain(|place| !place.tasks.is_empty());
            (hits, places)
        };
        let task_count: usize = places.iter().map(|place| place.tasks.len()).sum();

        let pane = self.content_pane_width();
        let map_width = (pane - 32.0).max(240.0);
        let full = self.nearby_map_full;
        let fills = full;
        let map_height = if fills {
            (self.window_size.map_or(760.0, |(_, height)| height) - 170.0).clamp(360.0, 1280.0)
        } else {
            (self.window_size.map_or(760.0, |(_, height)| height) * 0.46).clamp(300.0, 640.0)
        };

        let zoom = self.nearby_map.borrow().zoom;
        let locations: Vec<Geo> = places.iter().map(|place| place.location).collect();
        let fit = places_fit(&locations);
        let map_center = self
            .nearby_center
            .or_else(|| fit.as_ref().map(|(center, _)| *center))
            .or(origin)
            .unwrap_or(Geo { lat: 0.0, lon: 0.0 });
        let mut span_deg = None;
        let map_span = if all {
            if let Some((lat, lon)) = fit_spans(&locations, map_width, map_height) {
                span_deg = Some((lat * zoom.max(0.05) as f64, lon * zoom.max(0.05) as f64));
            }
            fit.as_ref()
                .map(|(_, span)| *span)
                .unwrap_or(db.settings.nearby_radius_km * 2.0)
        } else {
            nearby_span(
                origin.unwrap_or(map_center),
                &places,
                db.settings.nearby_radius_km,
                zoom,
            )
        } * zoom.max(0.05) as f64;
        if origin.is_some() || !places.is_empty() {
            let key = nearby_map::MapKey {
                center: map_center,
                span_km: map_span,
                span_deg,
                width: map_width.round(),
                height: map_height.round(),
                dark: matches!(theme.appearance, super::theme::Appearance::Dark),
                places: places_fingerprint(&places),
            };
            self.ensure_nearby_map(
                key,
                places
                    .iter()
                    .map(|place| (place.tag.clone(), place.location))
                    .collect(),
                cx,
            );
        }

        let counts = format!(
            "{} place{} · {} task{}",
            places.len(),
            if places.len() == 1 { "" } else { "s" },
            task_count,
            if task_count == 1 { "" } else { "s" }
        );
        let status = if all {
            format!("All places · {counts}")
        } else {
            match (&view, &home_name) {
                (Some((_, name)), Some(home_name)) if home.is_some() => {
                    format!("{counts} · viewing {name} · home {home_name}")
                }
                (Some((_, name)), _) => format!("{counts} · viewing {name}"),
                (None, Some(name)) => {
                    format!("{counts} within {} km of {name}", db.settings.nearby_radius_km)
                }
                (None, None) => {
                    format!("{counts} within {} km", db.settings.nearby_radius_km)
                }
            }
        };

        let mut rows = div()
            .id("nearby-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        if places.is_empty() {
            rows = rows.child(self.render_empty(
                if all {
                    "No geotagged tasks"
                } else {
                    "Nothing nearby"
                },
                if all {
                    "Tag an open task with a located tag to see it here."
                } else {
                    "No located tags within your radius."
                },
            ));
        }
        for place in &places {
            let selected_tag = self.nearby_tag.as_ref() == Some(&place.tag);
            let key_tag = place.tag.clone();
            let location = place.location;
            rows = rows.child(
                div()
                    .id(super::sid(format!("nearby-place:{}", place.tag)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .w_full()
                    .px_1()
                    .pt_2()
                    .pb_1()
                    .rounded_md()
                    .when(selected_tag, |row| row.bg(theme.selection))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.nearby_tag = Some(key_tag.clone());
                        this.nearby_center = Some(location);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(origin.is_some(), |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.success)
                                        .child(if place.distance_km < 0.05 {
                                            if db.settings.home_tag.as_ref() == Some(&place.tag) {
                                                "home".to_string()
                                            } else {
                                                "here".to_string()
                                            }
                                        } else {
                                            format!("{:.1} km", place.distance_km)
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.text)
                                    .child(format!("{} ({})", place.name, place.tasks.len())),
                            ),
                    ),
            );
            for id in &place.tasks {
                let row = query::row_for(db, id, at);
                rows = rows.child(
                    div()
                        .id(super::sid(format!("nearby:{}", id)))
                        .w_full()
                        .pl(px(12.))
                        .child(self.render_task_row(
                            &row,
                            false,
                            &self.column_requirements,
                            cx,
                        )),
                );
            }
        }

        let map = self.render_nearby_map(&places, map_center, map_span, map_width, map_height, cx);
        let search_open = matches!(
            self.modal,
            Some(super::modals::Modal::PlaceSearch { .. })
        );

        let search_bar = div()
            .id("nearby-search")
            .absolute()
            .left(px(12.))
            .top(px(12.))
            .w(px((map_width - 90.0).clamp(220.0, 380.0)))
            .h(px(40.))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .rounded(px(12.))
            .bg(theme.raised.opacity(0.96))
            .border_1()
            .border_color(theme.border_soft)
            .shadow_md()
            .cursor_pointer()
            .hover(|style| style.border_color(theme.accent))
            .child(icons::icon(Icon::Search, 15.0, theme.text_dim))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.text_faint)
                    .child("Search for a place or address"),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.nearby_all = false;
                this.nearby_center = None;
                this.nearby_tag = None;
                let modal = if this.store.db().settings.home_tag.is_some() {
                    super::modals::Modal::view_place_search(this)
                } else {
                    super::modals::Modal::place_search(this)
                };
                this.open_modal(modal, cx);
            }));

        let geotags = div()
            .on_children_prepainted({
                let sink = self.nearby_action_boxes.clone();
                move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        sink.borrow_mut().insert(
                            "all_places".to_string(),
                            [
                                f32::from(bounds.origin.x),
                                f32::from(bounds.origin.y),
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            ],
                        );
                    }
                }
            })
            .id("nearby-geotags")
            .child(widgets::dialog_button(theme, "All places", all))
            .on_click(cx.listener(|this, _, _, cx| {
                this.nearby_all = !this.nearby_all;
                this.nearby_center = None;
                this.nearby_tag = None;
                this.nearby_map.borrow_mut().zoom = 1.0;
                cx.notify();
            }));

        let bottom = div()
            .absolute()
            .left(px(10.))
            .right(px(10.))
            .bottom(px(10.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .pl_4()
            .pr_2()
            .py(px(7.))
            .rounded(px(14.))
            .bg(theme.raised.opacity(0.95))
            .border_1()
            .border_color(theme.border_soft)
            .shadow_lg()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(theme.text_dim)
                    .child(status),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(geotags)
                    .when(!all && view.is_some(), |this| {
                        this.child(
                            div()
                                .id("nearby-home")
                                .child(widgets::dialog_button(theme, "Back to home", false))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.nearby_view = None;
                                    this.nearby_center = None;
                                    this.nearby_tag = None;
                                    cx.notify();
                                })),
                        )
                    }),
            );

        let mut map_stack = div().relative().w_full().child(map);
        if !search_open {
            map_stack = map_stack.child(search_bar);
        }
        map_stack = map_stack.child(bottom);

        if full {
            div()
                .flex()
                .flex_col()
                .p_4()
                .w_full()
                .h_full()
                .child(map_stack)
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .w_full()
                .h_full()
                .child(map_stack)
                .child(rows)
                .into_any_element()
        }
    }

    /// Drop the painted snapshots and any pending request. The next Nearby
    /// visit asks MapKit for a fresh view.
    fn release_nearby_map(&mut self) {
        let mut map = self.nearby_map.borrow_mut();
        map.request = map.request.wrapping_add(1);
        if map.snapshotter != 0 {
            nearby_map::cancel(map.snapshotter);
            map.snapshotter = 0;
        }
        map.pending = None;
        map.image = None;
        map.key = None;
        map.cache.clear();
        map.offset = None;
        map.drag_start = None;
        map.zoom = 1.0;
    }

    fn ensure_nearby_map(
        &self,
        key: nearby_map::MapKey,
        pins: Vec<(TagId, Geo)>,
        cx: &mut Context<Self>,
    ) {
        let state = self.nearby_map.clone();
        let mut current = state.borrow_mut();
        if current.zoom_settle.is_some_and(|at| at > std::time::Instant::now()) {
            return;
        }
        current.zoom_settle = None;
        if let Some(image) = current
            .cache
            .iter()
            .find(|(cached, _)| *cached == key)
            .map(|(_, image)| image.clone())
        {
            current.image = Some(image);
            current.key = Some(key);
            current.offset = None;
            current.drag_start = None;
            current.failed = false;
            return;
        }
        if current.key == Some(key) || current.pending == Some(key) {
            return;
        }
        if current.snapshotter != 0 {
            nearby_map::cancel(current.snapshotter);
            current.snapshotter = 0;
        }
        current.request += 1;
        let request = current.request;
        current.pending = Some(key);
        current.failed = false;
        drop(current);

        let started = std::time::Instant::now();
        state.borrow_mut().requests += 1;
        let base_overscan = if key.span_deg.is_some() {
            1.0
        } else {
            state.borrow().overscan
        };
        // A full-width pane turns 2.2x overscan into a 30 MB snapshot before
        // the GPU copy. Keep big panes near 1.2x instead.
        let overscan = snapshot_overscan(key.width * key.height, base_overscan);
        let Some((snapshotter, receiver)) = nearby_map::start(key, pins, overscan) else {
            let mut current = state.borrow_mut();
            current.pending = None;
            current.failed = true;
            return;
        };
        state.borrow_mut().snapshotter = snapshotter;

        cx.spawn(async move |this, cx| {
            let payload = receiver.await.ok().flatten();
            nearby_map::release(snapshotter);
            this.update(cx, |_app, cx| {
                let mut current = state.borrow_mut();
                if current.request != request {
                    return;
                }
                current.pending = None;
                current.snapshotter = 0;
                let elapsed = started.elapsed();
                current.overscan = if elapsed < std::time::Duration::from_millis(650) {
                    (current.overscan + 0.1).min(2.2)
                } else if elapsed > std::time::Duration::from_millis(1500) {
                    (current.overscan - 0.1).max(1.2)
                } else {
                    current.overscan
                };
                match payload {
                    Some(payload) => {
                        current.image = Some(std::sync::Arc::new(nearby_map::MapImage {
                            image: std::sync::Arc::new(nearby_map::image(payload.bytes)),
                            width: payload.width,
                            height: payload.height,
                            pins: payload.pins,
                            center: key.center,
                            span_km: key.span_km,
                        }));
                        current.key = Some(key);
                        current.offset = None;
                        current.drag_start = None;
                        let cacheable = key.span_deg.is_none()
                            && key.span_km < 1500.0
                            && key.width * key.height <= 1_000_000.0;
                        if cacheable {
                            let painted =
                                current.image.clone().expect("the image was just set");
                            current.cache.retain(|(cached, _)| *cached != key);
                            current.cache.push((key, painted));
                            if current.cache.len() > 3 {
                                current.cache.remove(0);
                            }
                        }
                    }
                    None => current.failed = true,
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_nearby_map(
        &self,
        places: &[query::NearbyPlace],
        center: Geo,
        span_km: f64,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let (image, pending, failed, stored_offset) = {
            let state = self.nearby_map.borrow();
            (
                state.image.clone(),
                state.pending.is_some(),
                state.failed,
                state.offset,
            )
        };
        let display_w = image.as_ref().map_or(width, |image| image.width);
        let display_h = image.as_ref().map_or(height, |image| image.height);
        let centered = ((width - display_w) / 2.0, (height - display_h) / 2.0);
        let offset = stored_offset.unwrap_or(centered);
        let selected = self.nearby_tag.clone().or_else(|| {
            places
                .iter()
                .find(|place| place.tasks.iter().any(|id| self.selected.contains(id)))
                .map(|place| place.tag.clone())
        });

        let mut placed = Vec::new();
        for place in places {
            let (x, y) = if let Some(image) = &image {
                image
                    .pins
                    .iter()
                    .find(|pin| pin.tag == place.tag)
                    .map(|pin| {
                        (
                            pin.x * display_w / image.width.max(1.0) + offset.0,
                            pin.y * display_h / image.height.max(1.0) + offset.1,
                        )
                    })
                    .unwrap_or_else(|| {
                        nearby_map::project(center, place.location, span_km, width, height)
                    })
            } else {
                nearby_map::project(center, place.location, span_km, width, height)
            };
            // A fitted view on a tall pane can place the furthest pins a few
            // pixels outside the snapshot. Keep them on the map in All
            // geotags, where the promise is that every place is visible.
            let (x, y) = if self.nearby_all {
                (
                    x.clamp(16.0, width - 16.0),
                    y.clamp(20.0, height - 78.0),
                )
            } else {
                (x, y)
            };
            if x.is_finite()
                && y.is_finite()
                && x > -24.0
                && y > -24.0
                && x < width + 24.0
                && y < height + 24.0
            {
                placed.push((place, x, y));
            }
        }

        let mut map = div()
            .id("nearby-map")
            .relative()
            .w_full()
            .h(px(height))
            .rounded_lg()
            .overflow_hidden()
            .border_1()
            .border_color(theme.border)
            .bg(theme.field)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, _| {
                    let mut state = this.nearby_map.borrow_mut();
                    if state.image.is_none() {
                        return;
                    }
                    let offset = state.offset.unwrap_or(centered);
                    state.offset = Some(offset);
                    state.drag_start = Some((
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        offset.0,
                        offset.1,
                    ));
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                let mut state = this.nearby_map.borrow_mut();
                let Some((start_x, start_y, origin_x, origin_y)) = state.drag_start else {
                    return;
                };
                if state.image.is_none() {
                    return;
                }
                let dx = f32::from(event.position.x) - start_x;
                let dy = f32::from(event.position.y) - start_y;
                let next = (
                    (origin_x + dx).clamp(width - display_w, 0.0),
                    (origin_y + dy).clamp(height - display_h, 0.0),
                );
                if state.offset != Some(next) {
                    state.offset = Some(next);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    let mut state = this.nearby_map.borrow_mut();
                    if state.drag_start.take().is_none() {
                        return;
                    }
                    let Some(offset) = state.offset else {
                        return;
                    };
                    let Some(image) = state.image.clone() else {
                        state.offset = None;
                        return;
                    };
                    let dx = offset.0 - centered.0;
                    let dy = offset.1 - centered.1;
                    if dx.abs() < 4.0 && dy.abs() < 4.0 {
                        state.offset = None;
                        return;
                    }
                    let span = image.span_km * nearby_map::OVERSCAN as f64;
                    let lon_km = 111.32 * image.center.lat.to_radians().cos().max(0.1);
                    let lon = image.center.lon
                        + (centered.0 - offset.0) as f64 / display_w as f64 * span / lon_km;
                    let lat = image.center.lat
                        - (centered.1 - offset.1) as f64 / display_h as f64 * span / 110.57;
                    state.offset = None;
                    drop(state);
                    this.nearby_center = Some(Geo { lat, lon });
                    this.nearby_tag = None;
                    cx.notify();
                }),
            );
        if let Some(image) = &image {
            map = map.child(
                gpui::img(image.image.clone())
                    .absolute()
                    .left(px(offset.0))
                    .top(px(offset.1))
                    .w(px(display_w))
                    .h(px(display_h)),
            );
        } else {
            map = map.child(self.render_map_rings(width, height));
        }

        for (place, x, y) in placed {
            let count = place.tasks.len();
            let is_selected = selected.as_ref() == Some(&place.tag);
            let tag = place.tag.clone();
            let location = place.location;
            let pin_sink = self.nearby_pin_boxes.clone();
            let pin_key = format!("{}", place.tag);
            let pin = div()
                    .id(super::sid(format!("nearby-pin:{}", place.tag)))
                    .w(px(28.))
                    .h(px(28.))
                    .rounded_full()
                    .border_2()
                    .border_color(if is_selected { theme.text } else { theme.border })
                    .bg(if is_selected { theme.accent } else { theme.raised })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(if is_selected { theme.bg } else { theme.text })
                    .cursor_pointer()
                    .flow_tip(
                        self,
                        cx,
                        theme,
                        format!(
                            "{} · {} nearby task{}",
                            place.name,
                            count,
                            if count == 1 { "" } else { "s" }
                        ),
                    )
                    .child(count.to_string())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.nearby_tag = Some(tag.clone());
                        this.nearby_center = Some(location);
                        cx.notify();
                    }));
            map = map.child(
                div()
                    .absolute()
                    .left(px(x - 14.0))
                    .top(px(y - 28.0))
                    .w(px(28.))
                    .h(px(28.))
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            pin_sink.borrow_mut().insert(
                                pin_key.clone(),
                                [
                                    f32::from(bounds.origin.x),
                                    f32::from(bounds.origin.y),
                                    f32::from(bounds.size.width),
                                    f32::from(bounds.size.height),
                                ],
                            );
                        }
                    })
                    .child(pin),
            );
        }

        if pending && image.is_none() {
            map = map.child(
                div()
                    .absolute()
                    .top(px(8.))
                    .left(px(width / 2.0 - 40.0))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme.raised)
                    .text_xs()
                    .text_color(theme.text_dim)
                    .child("Loading map…"),
            );
        }
        if failed && image.is_none() {
            map = map.child(
                div()
                    .absolute()
                    .bottom(px(8.))
                    .left(px(8.))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme.raised)
                    .text_xs()
                    .text_color(theme.warning)
                    .child("Map needs a connection"),
            );
        }
        let zoom_in = self.nearby_map.clone();
        let zoom_out = self.nearby_map.clone();
        map = map.child(
            div()
                .absolute()
                .right(px(8.))
                .top(px(8.))
                .flex()
                .flex_col()
                .gap_1()
                .child({
                    let sink = self.nearby_action_boxes.clone();
                    div()
                        .on_children_prepainted(move |bounds, _, _| {
                            if let Some(bounds) = bounds.first() {
                                sink.borrow_mut().insert(
                                    "zoom_in".to_string(),
                                    [
                                        f32::from(bounds.origin.x),
                                        f32::from(bounds.origin.y),
                                        f32::from(bounds.size.width),
                                        f32::from(bounds.size.height),
                                    ],
                                );
                            }
                        })
                        .child(
                    div()
                        .id("nearby-zoom-in")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme.raised)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .text_color(theme.text)
                        .cursor_pointer()
                        .flow_tip(self, cx, theme, "Zoom in")
                        .child("+")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            {
                                let mut map = zoom_in.borrow_mut();
                                map.zoom = (map.zoom * 0.5).max(0.125);
                                map.zoom_settle = Some(
                                    std::time::Instant::now() + std::time::Duration::from_millis(300),
                                );
                            }
                            schedule_zoom_settle(cx);
                        })),
                )})
                .child({
                    let sink = self.nearby_action_boxes.clone();
                    div()
                        .on_children_prepainted(move |bounds, _, _| {
                            if let Some(bounds) = bounds.first() {
                                sink.borrow_mut().insert(
                                    "zoom_out".to_string(),
                                    [
                                        f32::from(bounds.origin.x),
                                        f32::from(bounds.origin.y),
                                        f32::from(bounds.size.width),
                                        f32::from(bounds.size.height),
                                    ],
                                );
                            }
                        })
                        .child(
                    div()
                        .id("nearby-zoom-out")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme.raised)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .text_color(theme.text)
                        .cursor_pointer()
                        .flow_tip(self, cx, theme, "Zoom out")
                        .child("−")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            {
                                let mut map = zoom_out.borrow_mut();
                                map.zoom = (map.zoom * 2.0).min(8.0);
                                map.zoom_settle = Some(
                                    std::time::Instant::now() + std::time::Duration::from_millis(300),
                                );
                            }
                            schedule_zoom_settle(cx);
                        })),
                )}),
        );
        map = map.child(
            div()
                .absolute()
                .right(px(10.))
                .bottom(px(74.))
                .text_xs()
                .text_color(theme.text_faint)
                .child(if image.is_some() {
                    "© Apple Maps"
                } else {
                    "Distance view"
                }),
        );
        map.into_any_element()
    }

    fn render_map_rings(&self, width: f32, height: f32) -> AnyElement {
        let theme = self.theme;
        let mut rings = div()
            .absolute()
            .left(px(0.))
            .top(px(0.))
            .w(px(width))
            .h(px(height));
        let side = width.min(height);
        for (index, fraction) in [0.35_f32, 0.65, 0.95].into_iter().enumerate() {
            let size = side * fraction;
            rings = rings.child(
                div()
                    .absolute()
                    .left(px((width - size) / 2.0))
                    .top(px((height - size) / 2.0))
                    .w(px(size))
                    .h(px(size))
                    .rounded_full()
                    .border_1()
                    .border_color(if index == 2 {
                        theme.border
                    } else {
                        theme.border_soft
                    }),
            );
        }
        rings
            .child(
                div()
                    .absolute()
                    .left(px(width / 2.0 - 3.0))
                    .top(px(height / 2.0 - 3.0))
                    .w(px(6.))
                    .h(px(6.))
                    .rounded_full()
                    .bg(theme.accent),
            )
            .into_any_element()
    }

}

/// Let a burst of zoom clicks settle into one snapshot request.
fn schedule_zoom_settle(cx: &mut Context<FlowlistApp>) {
    cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(320))
            .await;
        this.update(cx, |_this, cx| cx.notify()).ok();
    })
    .detach();
}

/// Latitude, longitude and the shortest longitude arc that hold every place.
struct PlaceBounds {
    center: Geo,
    lat_span: f64,
    lon_span: f64,
}

fn place_bounds(locations: &[Geo]) -> Option<PlaceBounds> {
    let first = *locations.first()?;
    let mut min_lat = first.lat;
    let mut max_lat = first.lat;
    let mut lons: Vec<f64> = locations.iter().map(|location| location.lon).collect();
    for location in locations {
        min_lat = min_lat.min(location.lat);
        max_lat = max_lat.max(location.lat);
    }
    lons.sort_by(f64::total_cmp);

    // Take the shortest arc that holds every longitude, so a place in the
    // Americas and a place in India do not produce a strip over the Atlantic
    // and a region wider than the world.
    let (arc_start, arc_width) = if lons.len() == 1 {
        (lons[0], 0.0)
    } else {
        let mut gap = lons[0] + 360.0 - lons[lons.len() - 1];
        let mut after = lons[0];
        for pair in lons.windows(2) {
            let step = pair[1] - pair[0];
            if step > gap {
                gap = step;
                after = pair[1];
            }
        }
        (after, 360.0 - gap)
    };
    let lon_center = ((arc_start + arc_width / 2.0 + 180.0).rem_euclid(360.0)) - 180.0;
    Some(PlaceBounds {
        center: Geo {
            lat: (min_lat + max_lat) / 2.0,
            lon: lon_center,
        },
        lat_span: max_lat - min_lat,
        lon_span: arc_width,
    })
}

/// Latitude and longitude deltas that hold every pin in the pane with a
/// margin, expanded so the region's ground aspect matches the pane.
fn fit_spans(locations: &[Geo], width: f32, height: f32) -> Option<(f64, f64)> {
    let bounds = place_bounds(locations)?;
    let mut lat = (bounds.lat_span * 1.4).max(0.004);
    let mut lon = (bounds.lon_span * 1.4).max(0.004);
    let ground_aspect = (f64::from(width) / f64::from(height.max(1.0)))
        / bounds.center.lat.to_radians().cos().abs().max(0.15);
    if lon < lat * ground_aspect {
        lon = lat * ground_aspect;
    } else {
        lat = lon / ground_aspect;
    }
    Some((lat.min(165.0), lon.min(340.0)))
}

/// Centre and diameter that hold every pin with a little breathing room.
fn places_fit(locations: &[Geo]) -> Option<(Geo, f64)> {
    let bounds = place_bounds(locations)?;
    let lat_km = bounds.lat_span * 110.57;
    let lon_km = bounds.lon_span
        * 111.32
        * bounds.center.lat.to_radians().cos().max(0.05);
    Some((
        bounds.center,
        (lat_km.max(lon_km) * 1.35).max(2.0),
    ))
}

/// Cap the preload margin once a snapshot gets large. Zooming back into a
/// full-width map is not worth a 30 MB texture.
fn snapshot_overscan(area: f32, base: f32) -> f32 {
    let cap = if area > 1_200_000.0 {
        1.2
    } else if area > 800_000.0 {
        1.4
    } else {
        base
    };
    base.min(cap)
}

/// Diameter of the map view: fit the pins, never exceed the radius setting,
/// then apply the zoom control.
fn nearby_span(
    center: Geo,
    places: &[query::NearbyPlace],
    radius_km: f64,
    zoom: f32,
) -> f64 {
    let farthest = places
        .iter()
        .map(|place| center.distance_km(place.location))
        .fold(0.0_f64, f64::max);
    (farthest * 2.6)
        .max(1.0)
        .min(radius_km * 2.0)
        * zoom.max(0.125) as f64
}

/// A cheap identity for the pins the map should show.
fn places_fingerprint(places: &[query::NearbyPlace]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for place in places {
        format!("{:?}", place.tag).hash(&mut hasher);
        place.location.lat.to_bits().hash(&mut hasher);
        place.location.lon.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

/// The content pane's width in logical pixels. The Forecast calendar uses it
/// to choose between one and two month grids.
/// Record a painted box for the GUI probe, keyed by the thing it represents.
fn record_box(
    sink: &Rc<RefCell<BTreeMap<String, [f32; 4]>>>,
    key: &str,
    bounds: Option<gpui::Bounds<gpui::Pixels>>,
) {
    let Some(bounds) = bounds else {
        return;
    };
    sink.borrow_mut().insert(
        key.to_string(),
        [
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ],
    );
}

/// Everything a month grid paints around its week rows: the heading, the
/// weekday labels and the resize grip. Used to turn a dragged block height into
/// a per-row height.
const FORECAST_CALENDAR_CHROME: f32 = 62.0;
const FORECAST_CELL_MIN: f32 = 44.0;
const FORECAST_CELL_MAX: f32 = 160.0;

fn forecast_pane_width(window_width: f32, show_inspector: bool) -> f32 {
    (window_width
        - super::SIDEBAR_WIDTH
        - if show_inspector {
            super::INSPECTOR_WIDTH
        } else {
            0.0
        })
    .max(0.0)
}

/// The Monday-first weekday header shared by the Forecast and Review
/// calendars.
fn calendar_weekdays(theme: super::theme::Theme) -> gpui::Div {
    let mut weekdays = div().flex().w_full();
    for label in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"] {
        weekdays = weekdays.child(
            div()
                .flex_1()
                .h(px(18.))
                .text_center()
                .text_xs()
                .text_color(theme.text_faint)
                .child(label),
        );
    }
    weekdays
}

/// The bordered month shell shared by the Forecast and Review calendars.
fn calendar_grid(theme: super::theme::Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(theme.border_soft)
        .overflow_hidden()
}

/// One day's number, with the today marker, shared by both calendars.
fn calendar_day_number(
    theme: super::theme::Theme,
    date: NaiveDate,
    in_month: bool,
    is_today: bool,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(20.))
        .rounded_full()
        .when(is_today, |this| this.bg(theme.accent))
        .text_xs()
        .font_weight(if is_today {
            gpui::FontWeight::SEMIBOLD
        } else {
            gpui::FontWeight::NORMAL
        })
        .text_color(if is_today {
            theme.bg
        } else if in_month {
            theme.text
        } else {
            theme.text_dim
        })
        .child(date.day().to_string())
}

/// The geometry shared by the Forecast and Review calendar pills.
fn calendar_pill(
    theme: super::theme::Theme,
    bg: gpui::Hsla,
    text: gpui::Hsla,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .h(px(15.))
        .w_full()
        .min_w_0()
        .px_1()
        .rounded_sm()
        .bg(bg)
        .text_xs()
        .text_color(text)
        .cursor_pointer()
}

/// The count under a view title. A picked Forecast day names the day, so the
/// label reads "1 task for 23 Nov"; with no day picked it stays "3 tasks".
fn view_count_label(
    is_archive: bool,
    count: usize,
    forecast_day: Option<NaiveDate>,
    has_project_rows: bool,
    hidden_completed: Option<usize>,
) -> String {
    if is_archive {
        if count == 0 {
            "No projects".to_string()
        } else {
            super::plural(count, "project", "projects")
        }
    } else if let Some(date) = forecast_day {
        if count == 0 {
            format!("No tasks for {}", date.format("%-d %b"))
        } else {
            format!(
                "{} for {}",
                super::plural(count, "task", "tasks"),
                date.format("%-d %b")
            )
        }
    } else if let Some(done) = hidden_completed {
        format!("{done} completed")
    } else if has_project_rows {
        if count == 0 {
            "No items".to_string()
        } else {
            super::plural(count, "item", "items")
        }
    } else if count == 0 {
        "No tasks".to_string()
    } else {
        super::plural(count, "task", "tasks")
    }
}

/// The first day of the month `delta` months after `month`. The Forecast month
/// is always the first of a month, so this only needs to wrap the year.
pub(super) fn add_months(month: NaiveDate, delta: i32) -> NaiveDate {
    let mut year = month.year();
    let mut month_number = month.month() as i32 + delta;
    while month_number < 1 {
        month_number += 12;
        year -= 1;
    }
    while month_number > 12 {
        month_number -= 12;
        year += 1;
    }
    NaiveDate::from_ymd_opt(year, month_number as u32, 1).unwrap_or(month)
}

/// Monday of the week containing `date`. Forecast's strip and month grid both
/// use a Monday-first week.
pub(super) fn week_start(date: NaiveDate) -> NaiveDate {
    date - Duration::days(date.weekday().num_days_from_monday() as i64)
}

/// The Monday-first grid for a month: the first visible date, how many days
/// the month has, and how many week rows the grid needs.
pub(super) fn month_grid(month: NaiveDate) -> (NaiveDate, i64, usize) {
    let first = NaiveDate::from_ymd_opt(month.year(), month.month(), 1).unwrap_or(month);
    let offset = i64::from(first.weekday().num_days_from_monday());
    let days_in_month = if first.month() == 12 {
        NaiveDate::from_ymd_opt(first.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(first.year(), first.month() + 1, 1)
    }
    .and_then(|next| next.pred_opt())
    .map(|last| i64::from(last.day()))
    .unwrap_or(31);
    let grid_start = first - Duration::days(offset);
    let weeks = ((offset + days_in_month + 6) / 7) as usize;
    (grid_start, days_in_month, weeks)
}

fn due_color(stamp: Stamp, theme: &super::theme::Theme) -> gpui::Hsla {
    let today = local_date(now());
    let date = stamp.local_date();
    if date < today {
        theme.danger
    } else if date == today {
        theme.warning
    } else {
        theme.text_faint
    }
}

fn project_id_from_key(key: &str) -> Option<ProjectId> {
    key.strip_prefix("project:").map(ProjectId::from_string)
}

fn repeat_label(db: &flowlist_core::db::Db, id: &TaskId) -> Option<String> {
    let task = db.tasks.get(id)?;
    let rule: &RepeatRule = task.repeat.as_ref()?;
    Some(rule.description())
}

/// The project label a row shows. A project view already names its project,
/// and a folder view already names its folder, so only the remaining path is
/// worth repeating there.
/// Convert a painted bounds into the `[x, y, width, height]` arrays the test
/// state publishes for GUI probes.
fn bounds_box(bounds: &gpui::Bounds<gpui::Pixels>) -> [f32; 4] {
    [
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    ]
}

/// A header menu trigger with the same shape as `toggle_chip`, plus an accent
/// dot when the view or filter differs from its defaults.
fn toolbar_chip(
    theme: super::theme::Theme,
    label: impl Into<String>,
    active: bool,
    dot: bool,
    width: f32,
) -> impl IntoElement {
    div()
        .h(px(26.))
        .w(px(width))
        .px_2()
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(if active { theme.accent } else { theme.border })
        .bg(if active { theme.selection } else { theme.field })
        .text_xs()
        .text_color(if active { theme.accent } else { theme.text_dim })
        .cursor_pointer()
        .hover(|style| style.bg(theme.hover))
        .when(dot, |this| {
            this.child(div().size(px(4.)).rounded_full().bg(theme.accent))
        })
        .child(label.into())
        .child(icons::icon(
            Icon::ChevronDown,
            10.0,
            if active { theme.accent } else { theme.text_dim },
        ))
}

/// The small checked square used by the Layout menu's field and column rows.
/// A greyed-out option: an empty box with a dash instead of a check, the
/// usual convention for "not available here".
fn layout_check_disabled(theme: super::theme::Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(13.))
        .rounded_sm()
        .border_1()
        .border_color(theme.border)
        .child(div().w(px(7.)).h(px(1.)).bg(theme.text_faint))
}

fn layout_check(theme: super::theme::Theme, checked: bool) -> impl IntoElement {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(13.))
        .rounded_sm()
        .border_1()
        .border_color(if checked { theme.accent } else { theme.border })
        .bg(if checked { theme.accent } else { theme.clear })
        .when(checked, |this| {
            this.child(icons::icon(Icon::Check, 9.0, theme.raised))
        })
}

/// Whether the row should carry its project name. The Projects dashboard and
/// any view that already paints the project (a project view, a folder's
/// project sections, a project grouping) leave it to the heading.
fn row_project_label(
    db: &Db,
    view: &View,
    suppressed: bool,
    project: Option<&ProjectId>,
) -> Option<String> {
    let project = project?;
    if suppressed {
        return None;
    }
    // A folder view already names the folder, so the row only needs the
    // project itself.
    if matches!(view, View::Folder(_)) {
        return Some(
            db.projects
                .get(project)
                .map(|project| project.name.clone())
                .unwrap_or_else(|| db.project_path(project)),
        );
    }
    Some(db.project_path(project))
}

/// Date marks sit a hair high so their optical center matches the x-height
/// of the label beside them.
fn date_icon(icon: Icon, color: gpui::Hsla) -> AnyElement {
    div()
        .relative()
        .bottom(px(0.5))
        .flex()
        .items_center()
        .child(icons::icon(icon, 11.0, color))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fit_the_pane_and_keep_the_title_room() {
        // Default four columns at the working window (no inspector).
        let widths = column_widths(
            694.0,
            &["project", "tags", "due", "flag"],
            &BTreeMap::new(),
            0.0,
            &static_column_requirements(),
        );
        assert_eq!(widths.len(), 4);
        assert!(widths.iter().all(|width| *width > 0.0));
        // The title keeps its minimum before the columns share the rest.
        assert!(widths.iter().sum::<f32>() <= 694.0 - 56.0 - 190.0 + 0.01);

        // Turning on every column still fits; the whole set scales rather
        // than pushing the title off screen.
        let all: Vec<&str> = COLUMN_FIELDS.iter().map(|(id, _)| *id).collect();
        let widths = column_widths(694.0, &all, &BTreeMap::new(), 0.0, &static_column_requirements());
        assert_eq!(widths.len(), all.len());
        assert!(widths.iter().all(|width| *width > 0.0));
        assert!(widths.iter().sum::<f32>() <= 694.0 - 56.0 - 190.0 + 0.01);

        // A narrow inspector-width pane stays finite and never negative.
        let widths = column_widths(
            320.0,
            &["project", "tags", "due", "flag"],
            &BTreeMap::new(),
            0.0,
            &static_column_requirements(),
        );
        assert!(widths.iter().all(|width| *width >= 0.0));
        assert!(widths.iter().sum::<f32>() <= 74.0 + 0.01);

        // No columns means the title gets the whole line.
        assert!(column_widths(694.0, &[], &BTreeMap::new(), 0.0, &static_column_requirements()).is_empty());
    }

    #[test]
    fn resized_columns_keep_their_width_and_still_fit() {
        let ids = ["project", "tags", "due", "flag"];
        let mut overrides = BTreeMap::new();
        overrides.insert("due".to_string(), 150.0);
        let widths = column_widths(900.0, &ids, &overrides, 0.0, &static_column_requirements());
        assert_eq!(widths[2], 150.0);
        assert!(widths.iter().sum::<f32>() <= 900.0 - 56.0 - 190.0 + 0.01);

        // A narrow pane scales the whole set instead of clipping a column.
        let widths = column_widths(320.0, &ids, &overrides, 0.0, &static_column_requirements());
        assert!(widths.iter().all(|width| *width >= 0.0));
        assert!(widths.iter().sum::<f32>() <= 74.0 + 0.01);

        // A hand-edited NaN never reaches layout.
        overrides.insert("due".to_string(), f32::NAN);
        let widths = column_widths(900.0, &ids, &overrides, 0.0, &static_column_requirements());
        assert!(widths.iter().all(|width| width.is_finite()));
    }

    #[test]
    fn unpinned_columns_drop_first_and_pins_survive_a_narrow_pane() {
        let columns: Vec<String> = ["project", "tags", "due", "flag", "defer", "checklist"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        let none = BTreeSet::new();
        let wide = effective_column_ids(&columns, &BTreeSet::new(), &none, 1254.0, &static_column_requirements(), &BTreeMap::new());
        assert_eq!(wide.len(), 6);
        let narrow = effective_column_ids(&columns, &BTreeSet::new(), &none, 694.0, &static_column_requirements(), &BTreeMap::new());
        assert!(narrow.contains(&"due"), "{narrow:?}");
        assert!(narrow.contains(&"flag"), "{narrow:?}");
        assert!(!narrow.contains(&"defer"), "{narrow:?}");
        assert!(!narrow.contains(&"checklist"), "{narrow:?}");

        let pinned = BTreeSet::from(["tags".to_string(), "due".to_string()]);
        let narrow = effective_column_ids(&columns, &BTreeSet::new(), &pinned, 694.0, &static_column_requirements(), &BTreeMap::new());
        assert!(narrow.contains(&"tags"), "{narrow:?}");
        assert!(narrow.contains(&"due"), "{narrow:?}");
        assert!(narrow.len() < 6, "{narrow:?}");
        // Widening brings the dropped column back.
        let wide = effective_column_ids(&columns, &BTreeSet::new(), &pinned, 1254.0, &static_column_requirements(), &BTreeMap::new());
        assert_eq!(wide.len(), 6);
    }

    #[test]
    fn saved_widths_return_when_space_comes_back() {
        let ids = ["project", "tags", "due", "flag", "defer"];
        let saved = [100.0, 95.0, 130.0, 60.0, 143.0];
        let mut overrides = BTreeMap::new();
        for (id, width) in ids.iter().zip(saved) {
            overrides.insert((*id).to_string(), width);
        }
        // A narrow pane shrinks the painted set without touching the saved
        // pixels.
        let narrow = column_widths(740.0, &ids, &overrides, 448.0, &static_column_requirements());
        assert!(narrow.iter().sum::<f32>() <= 494.0 + 0.01);
        assert!(narrow.iter().all(|width| *width > 0.0));
        // With room again, every column is exactly where the user left it,
        // whatever basis the pane changes recorded.
        let wide = column_widths(1014.0, &ids, &overrides, 448.0, &static_column_requirements());
        assert_eq!(wide, saved);
        let back = column_widths(1014.0, &ids, &overrides, 694.0, &static_column_requirements());
        assert_eq!(back, saved);
    }

    #[test]
    fn a_redundant_column_disappears_even_when_pinned() {
        let columns: Vec<String> = ["project", "tags", "due"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        let pinned = BTreeSet::from(["project".to_string(), "due".to_string()]);
        let hidden = BTreeSet::from(["project".to_string()]);
        let ids = effective_column_ids(
            &columns,
            &hidden,
            &pinned,
            1254.0,
            &static_column_requirements(),
            &BTreeMap::new(),
        );
        assert_eq!(ids, ["tags", "due"]);
    }

    #[test]
    fn a_column_that_would_clip_is_dropped_even_when_it_is_first() {
        let columns: Vec<String> = ["tags", "due", "flag"].iter().map(|id| id.to_string()).collect();
        let pinned = BTreeSet::from(["due".to_string(), "flag".to_string()]);
        // Tags needs 300px of real text; the pane can seat Due and Flag but
        // not Tags, so the unpinned first column goes instead of clipping.
        let mut requirements = static_column_requirements();
        requirements.insert("tags".to_string(), 300.0);
        let ids = effective_column_ids(&columns, &BTreeSet::new(), &pinned, 694.0, &requirements, &BTreeMap::new());
        assert_eq!(ids, ["due", "flag"]);
        // Pinned columns are never dropped, even when they have to be tight.
        let pinned_all = BTreeSet::from(["tags".to_string(), "due".to_string(), "flag".to_string()]);
        let ids = effective_column_ids(&columns, &BTreeSet::new(), &pinned_all, 400.0, &requirements, &BTreeMap::new());
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn a_hand_narrowed_column_stays_visible() {
        let columns: Vec<String> = ["tags", "due", "flag"].iter().map(|id| id.to_string()).collect();
        let pinned = BTreeSet::from(["due".to_string(), "flag".to_string()]);
        let mut requirements = static_column_requirements();
        requirements.insert("tags".to_string(), 300.0);
        // The user narrowed Tags by hand, so its floor is that width, not the
        // 300px the text would like. It stays and ellipsizes.
        let overrides = BTreeMap::from([("tags".to_string(), 120.0)]);
        let ids = effective_column_ids(&columns, &BTreeSet::new(), &pinned, 694.0, &requirements, &overrides);
        assert!(ids.contains(&"tags"), "{ids:?}");
    }

    #[test]
    fn a_divider_trades_freely_until_a_content_floor() {
        // No fixed ceiling: a column grows as long as its neighbour has width
        // to give. 240 is just a size, not a wall.
        assert_eq!(
            trade_width(150.0, 120.0, 60.0, 60.0, 30.0),
            Some((180.0, 90.0))
        );
        assert_eq!(
            trade_width(240.0, 120.0, 60.0, 60.0, 100.0),
            Some((300.0, 60.0))
        );
        // The divider moves back the same way.
        assert_eq!(
            trade_width(150.0, 120.0, 60.0, 60.0, -30.0),
            Some((120.0, 150.0))
        );
        // The neighbour stops the drag at its own content floor.
        assert_eq!(
            trade_width(150.0, 70.0, 60.0, 60.0, 30.0),
            Some((160.0, 60.0))
        );
        // The dragged column stops at its floor when shrinking.
        assert_eq!(
            trade_width(70.0, 100.0, 60.0, 60.0, -40.0),
            Some((60.0, 110.0))
        );
        // Nothing to give in either direction: the drag is ignored.
        assert!(trade_width(150.0, 48.0, 60.0, 48.0, 30.0).is_none());
        assert!(trade_width(48.0, 150.0, 48.0, 60.0, -30.0).is_none());
        // A drag that rounds to nothing, or a bad number, is ignored.
        assert!(trade_width(150.0, 120.0, 60.0, 60.0, 0.2).is_none());
        assert!(trade_width(150.0, 120.0, 60.0, 60.0, f32::NAN).is_none());
    }

    #[test]
    fn widths_that_fit_are_painted_exactly() {
        // Absolute widths, no remembered-pane scaling: with room, every
        // column paints at the size the user set.
        let ids = ["project", "tags", "due", "flag", "defer"];
        let saved = [100.0, 95.0, 130.0, 60.0, 143.0];
        let mut overrides = BTreeMap::new();
        for (id, width) in ids.iter().zip(saved) {
            overrides.insert((*id).to_string(), width);
        }
        for pane in [1014.0, 1254.0] {
            let widths = column_widths(pane, &ids, &overrides, 0.0, &static_column_requirements());
            assert_eq!(widths, saved, "pane {pane}");
        }
        // A pane too small to seat them scales the set, never overflowing.
        let tight = column_widths(600.0, &ids, &overrides, 0.0, &static_column_requirements());
        assert!(tight.iter().sum::<f32>() <= column_usable_width(600.0) + 0.01);
    }

    #[test]
    fn dropping_a_header_moves_it_to_the_marked_side() {
        let columns: Vec<String> = ["project", "tags", "due", "flag"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        // The drop side drives the result, whichever way the pointer moved.
        let reordered = reordered_columns(&columns, "flag", "tags", false).unwrap();
        assert_eq!(reordered, ["project", "flag", "tags", "due"]);
        let reordered = reordered_columns(&columns, "project", "due", true).unwrap();
        assert_eq!(reordered, ["tags", "due", "project", "flag"]);
        // Dropping on the same header is a no-op.
        assert!(reordered_columns(&columns, "due", "due", false).is_none());
    }

    #[test]
    fn project_labels_follow_the_column_rule() {
        let mut db = Db::new();
        let project = db.ensure_project_path("Personal/Shopping").unwrap();
        let folder = db.ensure_folder_path("Personal").unwrap();
        assert_eq!(
            row_project_label(&db, &View::Folder(folder.clone()), true, Some(&project)),
            None
        );
        assert_eq!(
            row_project_label(
                &db,
                &View::Builtin(BuiltinPerspective::Today),
                false,
                Some(&project),
            )
            .as_deref(),
            Some("Personal / Shopping")
        );
        // The folder is already the view title, so only the project is left.
        assert_eq!(
            row_project_label(&db, &View::Folder(folder), false, Some(&project)).as_deref(),
            Some("Shopping")
        );
    }

    #[test]
    fn month_grid_starts_on_monday_and_covers_the_month() {
        // February 2026 begins on a Sunday, so the grid opens on 26 January.
        let (start, days, weeks) = month_grid(NaiveDate::from_ymd_opt(2026, 2, 1).unwrap());
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 1, 26).unwrap());
        assert_eq!(days, 28);
        assert_eq!(weeks, 5);

        // January 2026 begins on a Thursday.
        let (start, days, weeks) = month_grid(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        assert_eq!(start, NaiveDate::from_ymd_opt(2025, 12, 29).unwrap());
        assert_eq!(days, 31);
        assert_eq!(weeks, 5);

        // August 2026 begins on a Saturday and needs six rows.
        let (start, days, weeks) = month_grid(NaiveDate::from_ymd_opt(2026, 8, 15).unwrap());
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 7, 27).unwrap());
        assert_eq!(days, 31);
        assert_eq!(weeks, 6);

        // December rolls the year over for the last day and the next grid.
        let (start, days, weeks) = month_grid(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 11, 30).unwrap());
        assert_eq!(days, 31);
        assert_eq!(weeks, 5);
    }

    #[test]
    fn month_grid_never_loses_a_day() {
        for year in 2024..=2028 {
            for month in 1..=12 {
                let (start, days, weeks) =
                    month_grid(NaiveDate::from_ymd_opt(year, month, 1).expect("valid month"));
                assert_eq!(start.weekday().num_days_from_monday(), 0);
                assert!(weeks >= 4 && weeks <= 6);
                let last = start + Duration::days((weeks * 7 - 1) as i64);
                let first = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month");
                assert!(last >= first + Duration::days(days - 1));
                assert!(start <= first);
                assert!((first - start).num_days() < 7);
            }
        }
    }

    #[test]
    fn add_months_wraps_the_year() {
        let november = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        assert_eq!(
            add_months(november, 1),
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
        );
        assert_eq!(
            add_months(november, 3),
            NaiveDate::from_ymd_opt(2027, 2, 1).unwrap()
        );
        assert_eq!(
            add_months(november, -11),
            NaiveDate::from_ymd_opt(2025, 12, 1).unwrap()
        );
        assert_eq!(
            add_months(november, 0),
            NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()
        );
    }

    #[test]
    fn big_map_panes_do_not_preload_a_second_copy() {
        assert_eq!(snapshot_overscan(600_000.0, 2.2), 2.2);
        assert_eq!(snapshot_overscan(900_000.0, 2.2), 1.4);
        assert_eq!(snapshot_overscan(2_000_000.0, 2.2), 1.2);
        assert_eq!(snapshot_overscan(600_000.0, 1.1), 1.1);
    }

    #[test]
    fn map_fit_takes_the_short_way_round_the_dateline() {
        let places = [
            Geo {
                lat: 0.0,
                lon: 179.8,
            },
            Geo {
                lat: 0.0,
                lon: -179.8,
            },
        ];
        let (lat, lon) = fit_spans(&places, 800.0, 600.0).unwrap();
        assert!(lon < 2.0, "the arc across the dateline is short: {lon}");
        assert!(lat < 2.0, "a short arc needs little height: {lat}");
        let (center, _) = places_fit(&places).unwrap();
        assert!(
            center.lon.abs() > 179.5,
            "the centre stays on the dateline: {}",
            center.lon
        );
    }

    #[test]
    fn map_fit_holds_continental_places_inside_the_world() {
        let seattle = Geo {
            lat: 47.6062,
            lon: -122.3321,
        };
        let guntur = Geo {
            lat: 16.30665,
            lon: 80.43654,
        };
        let places = [seattle, guntur];
        let (lat, lon) = fit_spans(&places, 982.0, 1234.0).unwrap();
        assert!(lon > 200.0 && lon < 230.0, "short arc across the Pacific: {lon}");
        assert!(lat <= 165.0, "height stays inside the map's limit: {lat}");
        let (center, span) = places_fit(&places).unwrap();
        assert!((center.lon - 159.05).abs() < 0.1, "{}", center.lon);
        assert!(
            (18_000.0..=21_000.0).contains(&span),
            "both continents fit in one view: {span}"
        );
    }

    #[test]
    fn map_fit_handles_a_single_place() {
        let one = Geo {
            lat: 16.17,
            lon: 80.23,
        };
        let (center, span) = places_fit(&[one]).unwrap();
        assert!((center.lat - one.lat).abs() < 1e-9);
        assert!((center.lon - one.lon).abs() < 1e-9);
        assert!(span >= 2.0, "a lone place still has a view: {span}");
        let (lat, lon) = fit_spans(&[one], 800.0, 600.0).unwrap();
        assert!(lat > 0.0 && lon > 0.0);
        assert!(lat < 1.0 && lon < 1.0);
    }

    #[test]
    fn view_count_label_names_a_picked_forecast_day() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 23).unwrap();
        assert_eq!(
            view_count_label(false, 1, Some(day), false, None),
            "1 task for 23 Nov"
        );
        assert_eq!(
            view_count_label(false, 3, Some(day), false, None),
            "3 tasks for 23 Nov"
        );
        assert_eq!(
            view_count_label(false, 0, Some(day), false, None),
            "No tasks for 23 Nov"
        );
        assert_eq!(view_count_label(false, 3, None, false, None), "3 tasks");
        assert_eq!(view_count_label(false, 0, None, false, None), "No tasks");
        assert_eq!(view_count_label(false, 5, None, true, None), "5 items");
        assert_eq!(view_count_label(false, 0, None, false, Some(2)), "2 completed");
        assert_eq!(view_count_label(true, 2, Some(day), false, None), "2 projects");
    }
}
