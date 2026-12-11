//! Which list the window is showing, and the small amount of state that
//! survives a quit (view, selection, theme, inspector, window size).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use flowlist_core::db::Db;
use flowlist_core::ids::{FolderId, PerspectiveId, ProjectId, TagId, TaskId};
use flowlist_core::model::{BuiltinPerspective, Priority};

use super::theme::{Appearance, ThemeKind, parse_hex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Builtin(BuiltinPerspective),
    Project(ProjectId),
    Folder(FolderId),
    Tag(TagId),
    Custom(PerspectiveId),
    Priority(Priority),
}

impl View {
    pub fn key(&self) -> String {
        match self {
            View::Builtin(perspective) => perspective.slug().to_string(),
            View::Project(id) => format!("project:{id}"),
            View::Folder(id) => format!("folder:{id}"),
            View::Tag(id) => format!("tag:{id}"),
            View::Custom(id) => format!("custom:{id}"),
            View::Priority(priority) => format!("priority:{}", priority.slug()),
        }
    }

    pub fn from_key(db: &Db, key: &str) -> Option<Self> {
        if let Some(perspective) = BuiltinPerspective::from_slug(key) {
            return Some(View::Builtin(perspective));
        }
        let (kind, id) = key.split_once(':')?;
        match kind {
            "project" => db.resolve_project(id).ok().map(View::Project),
            "folder" => db.resolve_folder(id).ok().map(View::Folder),
            "tag" => db.resolve_tag(id).ok().map(View::Tag),
            "custom" => db.resolve_perspective(id).ok().map(View::Custom),
            "priority" => Priority::from_slug(id).map(View::Priority),
            _ => None,
        }
    }

    pub fn title(&self, db: &Db) -> String {
        match self {
            View::Builtin(perspective) => perspective.label().to_string(),
            View::Project(id) => db
                .projects
                .get(id)
                .map(|project| project.name.clone())
                .unwrap_or_else(|| "Project".to_string()),
            View::Folder(id) => db
                .folders
                .get(id)
                .map(|folder| db.folder_path(&folder.id))
                .unwrap_or_else(|| "Folder".to_string()),
            View::Tag(id) => db
                .tags
                .get(id)
                .map(|tag| db.tag_path(&tag.id))
                .unwrap_or_else(|| "Tag".to_string()),
            View::Custom(id) => db
                .perspectives
                .get(id)
                .map(|perspective| perspective.name.clone())
                .unwrap_or_else(|| "Perspective".to_string()),
            View::Priority(priority) => format!("{} priority", priority.label()),
        }
    }

    pub fn subtitle(&self) -> &'static str {
        match self {
            View::Builtin(BuiltinPerspective::Inbox) => "",
            View::Builtin(BuiltinPerspective::Today) => "",
            View::Builtin(BuiltinPerspective::Routines) => "",
            View::Builtin(BuiltinPerspective::Pomodoro) => "",
            View::Builtin(BuiltinPerspective::Projects) => "",
            View::Builtin(BuiltinPerspective::Forecast) => "",
            View::Builtin(BuiltinPerspective::Flagged) => "",
            View::Builtin(BuiltinPerspective::Review) => "",
            View::Builtin(BuiltinPerspective::Tags) => "",
            View::Builtin(BuiltinPerspective::Completed) => "",
            View::Builtin(BuiltinPerspective::Archive) => "",
            View::Builtin(BuiltinPerspective::Changed) => "",
            View::Builtin(BuiltinPerspective::Attachments) => "",
            View::Builtin(BuiltinPerspective::Fullscreen) => "",
            View::Builtin(BuiltinPerspective::Nearby) => "",
            View::Builtin(BuiltinPerspective::Trash) => "",
            View::Project(_) => "",
            View::Folder(_) => "",
            View::Tag(_) => "",
            View::Custom(_) => "",
            View::Priority(_) => "",
        }
    }

    /// Views whose body is a list of tasks. Search filters that list; the
    /// Archive, Review and Nearby bodies are built on projects and context, so
    /// they do not take the task scope switch.
    pub fn searches_tasks(&self) -> bool {
        !matches!(
            self,
            View::Builtin(
                BuiltinPerspective::Archive
                    | BuiltinPerspective::Review
                    | BuiltinPerspective::Nearby
                    | BuiltinPerspective::Routines
                    | BuiltinPerspective::Pomodoro
            )
        )
    }

    pub fn shows_capture(&self) -> bool {
        match self {
            View::Builtin(BuiltinPerspective::Inbox) => true,
            View::Project(_) => true,
            View::Folder(_) | View::Tag(_) | View::Custom(_) | View::Priority(_) => true,
            _ => false,
        }
    }
}

/// A folder or project that temporarily scopes every perspective. Focus is a
/// session choice, never part of the library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Project(ProjectId),
    Folder(FolderId),
}

impl FocusTarget {
    pub fn key(&self) -> String {
        match self {
            FocusTarget::Project(id) => format!("project:{id}"),
            FocusTarget::Folder(id) => format!("folder:{id}"),
        }
    }

    pub fn from_key(db: &Db, key: &str) -> Option<Self> {
        match View::from_key(db, key) {
            Some(View::Project(id)) => Some(FocusTarget::Project(id)),
            Some(View::Folder(id)) => Some(FocusTarget::Folder(id)),
            _ => None,
        }
    }

    pub fn view(&self) -> View {
        match self {
            FocusTarget::Project(id) => View::Project(id.clone()),
            FocusTarget::Folder(id) => View::Folder(id.clone()),
        }
    }

    pub fn label(&self, db: &Db) -> String {
        match self {
            FocusTarget::Project(id) => db
                .projects
                .get(id)
                .map(|project| db.project_path(&project.id))
                .unwrap_or_else(|| "Missing project".to_string()),
            FocusTarget::Folder(id) => db
                .folders
                .get(id)
                .map(|folder| db.folder_path(&folder.id))
                .unwrap_or_else(|| "Missing folder".to_string()),
        }
    }

    pub fn allows_project(&self, db: &Db, project: &ProjectId) -> bool {
        match self {
            FocusTarget::Project(id) => id == project,
            FocusTarget::Folder(id) => db.project_is_in_folder(project, id, true),
        }
    }

    pub fn allows_task(&self, db: &Db, task: &TaskId) -> bool {
        db.effective_project(task)
            .is_some_and(|project| self.allows_project(db, &project))
    }

    /// True for the focused folder, its descendants, and the folders that
    /// contain them. Project focus also keeps the project's parent path lit.
    pub fn allows_folder(&self, db: &Db, folder: &FolderId) -> bool {
        match self {
            FocusTarget::Folder(id) => {
                folder_is_ancestor(db, folder, id) || db.folder_descendants(id).contains(folder)
            }
            FocusTarget::Project(id) => db
                .projects
                .get(id)
                .and_then(|project| project.folder.as_ref())
                .is_some_and(|parent| folder_is_ancestor(db, folder, parent)),
        }
    }

    pub fn allows_view(&self, db: &Db, view: &View) -> bool {
        match view {
            View::Project(id) => self.allows_project(db, id),
            View::Folder(id) => self.allows_folder(db, id),
            _ => true,
        }
    }
}

fn folder_is_ancestor(db: &Db, folder: &FolderId, descendant: &FolderId) -> bool {
    let mut current = Some(descendant.clone());
    let mut guard = 0;
    while let Some(id) = current {
        guard += 1;
        if guard > 64 {
            break;
        }
        if &id == folder {
            return true;
        }
        current = db.folders.get(&id).and_then(|folder| folder.parent.clone());
    }
    false
}

/// How a view lays out its task rows. Fluid keeps today's wrapped rows;
/// Columns puts every task on one line with fitted metadata columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowLayout {
    #[default]
    Fluid,
    Columns,
}

impl RowLayout {
    pub fn slug(self) -> &'static str {
        match self {
            RowLayout::Fluid => "fluid",
            RowLayout::Columns => "columns",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug {
            "fluid" => Some(RowLayout::Fluid),
            "columns" => Some(RowLayout::Columns),
            _ => None,
        }
    }
}

/// Row spacing inside a view. Comfortable is the original list; compact trims
/// the vertical air without changing the content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

impl Density {
    pub fn slug(self) -> &'static str {
        match self {
            Density::Comfortable => "comfortable",
            Density::Compact => "compact",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug {
            "comfortable" => Some(Density::Comfortable),
            "compact" => Some(Density::Compact),
            _ => None,
        }
    }
}

/// The columns a view shows when nothing else is chosen. Kept here so the
/// session defaults and the GUI's column menu cannot drift apart.
pub const DEFAULT_COLUMNS: &[&str] = &["project", "tags", "due", "flag"];

pub fn default_columns() -> Vec<String> {
    DEFAULT_COLUMNS.iter().map(|id| id.to_string()).collect()
}

/// Sorting, grouping and filters remembered per perspective. The choice lives
/// in the session so built-in and saved views behave alike.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewOptions {
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub show_completed: Option<bool>,
    #[serde(default)]
    pub only_available: Option<bool>,
    /// The legacy single header priority filter, still read for older
    /// sessions. New writes use `priorities`.
    #[serde(default)]
    pub priority: Option<String>,
    /// The header priority filters, kept per view so a Priority row in the
    /// sidebar does not leave its filters on the next perspective.
    #[serde(default)]
    pub priorities: Vec<String>,
    /// Today's header toggle: leave past plans and overdue work out of the
    /// list.
    #[serde(default, alias = "hide_overdue")]
    pub hide_past: Option<bool>,
    /// Fluid or one-line columns, remembered for this view.
    #[serde(default)]
    pub layout: RowLayout,
    #[serde(default)]
    pub density: Density,
    /// Fluid metadata fields the user has checked off. Title, completion,
    /// the subtask chevron and drag targets are never hidden.
    #[serde(default)]
    pub hidden_fields: BTreeSet<String>,
    /// Visible column ids in the Columns layout, in paint order. Missing
    /// means the original Project / Tags / Due / Flag set.
    #[serde(default = "default_columns")]
    pub columns: Vec<String>,
    /// Pixel widths the user dragged a column to, measured when the content
    /// pane was `column_width_basis` wide. They scale with the pane so opening
    /// or closing the inspector keeps the same proportions.
    #[serde(default)]
    pub column_widths: BTreeMap<String, f32>,
    #[serde(default)]
    pub column_width_basis: f32,
    /// Columns that stay visible when the pane narrows and unpinned columns
    /// hide. Pinning a hidden column also makes it visible.
    #[serde(default)]
    pub pinned_columns: BTreeSet<String>,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            sort: None,
            group: None,
            show_completed: None,
            only_available: None,
            priority: None,
            priorities: Vec::new(),
            hide_past: None,
            layout: RowLayout::Fluid,
            density: Density::Comfortable,
            hidden_fields: BTreeSet::new(),
            columns: default_columns(),
            column_widths: BTreeMap::new(),
            column_width_basis: 0.0,
            pinned_columns: BTreeSet::new(),
        }
    }
}

/// The layout fields a view owns, or the shared layout when one layout is
/// used everywhere. Kept separate from filters and sorting.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutOptions {
    #[serde(default)]
    pub layout: RowLayout,
    #[serde(default)]
    pub density: Density,
    #[serde(default)]
    pub hidden_fields: BTreeSet<String>,
    #[serde(default = "default_columns")]
    pub columns: Vec<String>,
    #[serde(default)]
    pub column_widths: BTreeMap<String, f32>,
    #[serde(default)]
    pub column_width_basis: f32,
    #[serde(default)]
    pub pinned_columns: BTreeSet<String>,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            layout: RowLayout::Fluid,
            density: Density::Comfortable,
            hidden_fields: BTreeSet::new(),
            columns: default_columns(),
            column_widths: BTreeMap::new(),
            column_width_basis: 0.0,
            pinned_columns: BTreeSet::new(),
        }
    }
}

impl LayoutOptions {
    pub fn from_view(options: &ViewOptions) -> Self {
        Self {
            layout: options.layout,
            density: options.density,
            hidden_fields: options.hidden_fields.clone(),
            columns: options.columns.clone(),
            column_widths: options.column_widths.clone(),
            column_width_basis: options.column_width_basis,
            pinned_columns: options.pinned_columns.clone(),
        }
    }

    pub fn apply_to(&self, options: &mut ViewOptions) {
        options.layout = self.layout;
        options.density = self.density;
        options.hidden_fields = self.hidden_fields.clone();
        options.columns = self.columns.clone();
        options.column_widths = self.column_widths.clone();
        options.column_width_basis = self.column_width_basis;
        options.pinned_columns = self.pinned_columns.clone();
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub inspector: Option<bool>,
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub appearance: Option<String>,
    /// Plain's custom accent, saved separately per appearance so the chosen
    /// tone stays readable in both light and dark. Absent means the family ink.
    #[serde(default)]
    pub plain_accent_light: Option<String>,
    #[serde(default)]
    pub plain_accent_dark: Option<String>,
    #[serde(default)]
    pub window: Option<(f32, f32)>,
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub show_completed: Option<bool>,
    /// Keep finished subtasks under their parent even when the list is
    /// hiding completed work. Per device, like the Android app's setting.
    #[serde(default)]
    pub keep_completed_subtasks: Option<bool>,
    /// Keep saved views out of the rail while their filter matches nothing.
    #[serde(default)]
    pub hide_empty_views: Option<bool>,
    #[serde(default)]
    pub vim_mode: Option<bool>,
    /// Whether the expanded Notes reader opens in read mode. Per device, so a
    /// note you only read keeps opening as a document.
    #[serde(default)]
    pub notes_read_mode: Option<bool>,
    /// Close the capture panel after ⌘⇧V files a pasted outline. Per device.
    #[serde(default)]
    pub close_capture_after_paste: Option<bool>,
    /// Whether the floating side island is open. Per device, like the
    /// capture panel: it is a window, not library content.
    #[serde(default)]
    pub island_open: Option<bool>,
    /// Which screen edge the island hugs: `left` or `right`. Per device.
    #[serde(default)]
    pub island_side: Option<String>,
    /// Due-date reminders on this machine. Per device, not per library.
    #[serde(default)]
    pub notifications: Option<bool>,
    /// Minimize instead of quitting on close so reminders keep firing. Per
    /// device, Windows only.
    #[serde(default)]
    pub keep_running_for_reminders: Option<bool>,
    /// Show read-only macOS Calendar events in Forecast. Per device.
    #[serde(default)]
    pub calendar_events: Option<bool>,
    /// Calendar identifiers hidden from Forecast; empty means every calendar.
    #[serde(default)]
    pub calendar_hidden: BTreeSet<String>,
    /// Show only due dates in Forecast. Per device.
    #[serde(default)]
    pub forecast_due_only: Option<bool>,
    /// Last size of the Settings sheet.
    #[serde(default)]
    pub settings_size: Option<(f32, f32)>,
    /// Last size of the perspective editor sheet.
    pub perspective_size: Option<(f32, f32)>,
    /// Take over the screen with a due reminder while Flowlist is running.
    #[serde(default)]
    pub fullscreen_reminders: Option<bool>,
    /// Pause system media while a full-screen reminder is on screen.
    #[serde(default)]
    pub pause_media_on_reminder: Option<bool>,
    /// Abstract style used by full-screen reminders, or `None`.
    #[serde(default)]
    pub reminder_background: Option<String>,
    /// Use the abstract style that belongs to the current theme.
    #[serde(default)]
    pub reminder_match_theme: Option<bool>,
    /// Keep a different reminder wallpaper for light and dark appearances.
    #[serde(default)]
    pub reminder_wallpaper_separate: Option<bool>,
    /// Legacy reminder wallpaper, migrated into the per-appearance slots.
    #[serde(default)]
    pub reminder_wallpaper: Option<String>,
    /// Reminder wallpaper used while the app is light.
    #[serde(default)]
    pub reminder_wallpaper_light: Option<String>,
    /// Reminder wallpaper used while the app is dark.
    #[serde(default)]
    pub reminder_wallpaper_dark: Option<String>,
    /// Show the reminder wallpaper instead of the abstract style.
    #[serde(default)]
    pub reminder_use_wallpaper: Option<bool>,
    /// A user-picked image behind the main window.
    /// Legacy single wallpaper, migrated into the per-appearance slots.
    #[serde(default)]
    pub wallpaper: Option<String>,
    /// Keep a different wallpaper for light and dark appearances.
    #[serde(default)]
    pub wallpaper_separate: Option<bool>,
    /// Wallpaper used while the app is light.
    #[serde(default)]
    pub wallpaper_light: Option<String>,
    /// Wallpaper used while the app is dark.
    #[serde(default)]
    pub wallpaper_dark: Option<String>,
    /// Show the main-window wallpaper.
    #[serde(default)]
    pub use_wallpaper: Option<bool>,
    /// How strongly the main-window wallpaper shows.
    #[serde(default)]
    pub wallpaper_opacity: Option<f32>,
    /// How strongly the reminder wallpaper shows.
    #[serde(default)]
    pub reminder_wallpaper_opacity: Option<f32>,
    /// Minutes the full-screen reminder snoozes for.
    #[serde(default)]
    pub fullscreen_snooze_minutes: Option<u32>,
    /// Legacy global priority filter, `high`, `medium`, `low`, or absent for
    /// all. New writes use `priorities`.
    #[serde(default)]
    pub priority_filter: Option<String>,
    /// Global priority filters, any of `high`, `medium` and `low`.
    #[serde(default)]
    pub priorities: Vec<String>,
    /// Show only the next available task instead of everything that is blocked.
    #[serde(default)]
    pub only_available: Option<bool>,
    /// Keep the theme family but take light/dark from the OS.
    #[serde(default)]
    pub follow_system: Option<bool>,
    /// Alternate Dock icon, e.g. `red`. Absent means the blue artwork.
    #[serde(default)]
    pub app_icon: Option<String>,
    /// Show the macOS close, minimise and zoom buttons over the header.
    /// Absent means visible, including for sessions written before the
    /// setting existed.
    #[serde(default)]
    pub traffic_lights: Option<bool>,
    /// Whether the Forecast calendar is showing at all.
    #[serde(default)]
    pub forecast_calendar_open: Option<bool>,
    /// Whether Forecast lists items on their planned date. Absent means yes.
    #[serde(default)]
    pub forecast_planned: Option<bool>,
    /// Whether the open Forecast calendar is the full month grid rather than
    /// the week strip. Absent means expanded.
    #[serde(default)]
    pub forecast_calendar_expanded: Option<bool>,
    /// The height the user dragged the Forecast calendar to, in pixels. Absent
    /// means the calendar sizes itself to the month's week count.
    #[serde(default)]
    pub forecast_calendar_height: Option<f32>,
    /// Projects and folders scoped by Focus, stored as `project:` / `folder:`
    /// keys. `focus` is the older single-target field and is still read.
    #[serde(default)]
    pub focus_targets: Vec<String>,
    #[serde(default)]
    pub focus: Option<String>,
    /// Remember the last focused projects/folders so the eye can restore them.
    #[serde(default)]
    pub last_focus_targets: Vec<String>,
    /// Keep the focus banner visible while a focus is active.
    #[serde(default)]
    pub focus_banner: Option<bool>,
    /// Show the small button titles under the header's icon controls.
    #[serde(default)]
    pub toolbar_labels: Option<bool>,
    /// Row layout for a view that has never chosen one.
    #[serde(default)]
    pub default_layout: RowLayout,
    /// When true, every view uses `shared_layout` for its layout fields.
    #[serde(default)]
    pub shared_layout_enabled: bool,
    /// The layout captured for all views when `shared_layout_enabled` is on.
    #[serde(default)]
    pub shared_layout: LayoutOptions,
    /// Per-perspective sort, grouping and filters.
    #[serde(default)]
    pub view_options: BTreeMap<String, ViewOptions>,
    /// Sidebar sections and tag branches the user explicitly opened or
    /// closed. Folders are deliberately not stored; they reset folded.
    #[serde(default)]
    pub sidebar_expanded: Vec<String>,
    #[serde(default)]
    pub sidebar_collapsed: Vec<String>,
    /// Inspector disclosure choices keyed by section, where true means the
    /// section is collapsed. Missing sections use their content-aware default.
    #[serde(default)]
    pub inspector_sections: BTreeMap<String, bool>,
    /// Editor font size for task notes. Per device.
    #[serde(default)]
    pub notes_font_size: Option<f32>,
    /// Colour Markdown headings, lists and marks in notes. Per device.
    #[serde(default)]
    pub notes_colors: Option<bool>,
    /// Colour Markdown in the compact inspector preview. Per device.
    #[serde(default)]
    pub inspector_notes_colors: Option<bool>,
    /// Keep the notes preview shown when the full editor opens. Per device.
    #[serde(default)]
    pub notes_edit_preview: Option<bool>,
    /// Also file note attachments in Attachments. Per device.
    #[serde(default)]
    pub notes_to_attachments: Option<bool>,
}

impl Session {
    pub fn view(&self, db: &Db) -> View {
        self.view
            .as_deref()
            .and_then(|key| View::from_key(db, key))
            .unwrap_or(View::Builtin(BuiltinPerspective::Inbox))
    }

    pub fn theme_kind(&self) -> Option<ThemeKind> {
        self.theme.as_deref().and_then(ThemeKind::from_slug)
    }

    /// The saved theme family and light/dark mode.
    ///
    /// Sessions from before the family split stored only `"light"` or `"dark"`,
    /// so those two values still map to Paper light and Graphite dark. All
    /// other families fall back to their natural mode when no appearance was
    /// written. A library with no saved theme opens in Plain light, the
    /// first-run default.
    pub fn theme_choice(&self) -> (ThemeKind, Appearance) {
        let kind = self.theme_kind().unwrap_or(ThemeKind::Plain);
        let legacy = match self.theme.as_deref() {
            Some("light") => Some(Appearance::Light),
            Some("dark") => Some(Appearance::Dark),
            _ => None,
        };
        let appearance = legacy
            .or_else(|| self.appearance.as_deref().and_then(Appearance::from_slug))
            .unwrap_or_else(|| kind.default_appearance());
        (kind, appearance)
    }

    pub fn plain_accent(&self, appearance: Appearance) -> Option<u32> {
        let value = match appearance {
            Appearance::Light => &self.plain_accent_light,
            Appearance::Dark => &self.plain_accent_dark,
        };
        value.as_deref().and_then(parse_hex)
    }

    pub fn priority_filter(&self) -> Option<Priority> {
        self.priority_filter
            .as_deref()
            .and_then(Priority::from_slug)
    }

    /// The selected priorities. A session written before multi-select stores
    /// one in `priority_filter`, which still seeds the set.
    pub fn priority_filters(&self) -> BTreeSet<Priority> {
        let mut set: BTreeSet<Priority> = self
            .priorities
            .iter()
            .filter_map(|slug| Priority::from_slug(slug))
            .collect();
        if set.is_empty()
            && let Some(priority) = self.priority_filter()
        {
            set.insert(priority);
        }
        set
    }

    pub fn selected_tasks(&self, db: &Db) -> Vec<TaskId> {
        self.selected
            .iter()
            .filter_map(|id| db.resolve_task(id).ok())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(theme: Option<&str>, appearance: Option<&str>) -> Session {
        Session {
            theme: theme.map(str::to_string),
            appearance: appearance.map(str::to_string),
            ..Session::default()
        }
    }

    #[test]
    fn legacy_light_and_dark_migrate_to_families() {
        assert_eq!(
            session(Some("light"), None).theme_choice(),
            (ThemeKind::Paper, Appearance::Light)
        );
        assert_eq!(
            session(Some("dark"), None).theme_choice(),
            (ThemeKind::Graphite, Appearance::Dark)
        );
    }

    #[test]
    fn family_and_appearance_both_survive() {
        assert_eq!(
            session(Some("catppuccin"), Some("light")).theme_choice(),
            (ThemeKind::Catppuccin, Appearance::Light)
        );
        assert_eq!(
            session(Some("tokyo-night"), Some("dark")).theme_choice(),
            (ThemeKind::TokyoNight, Appearance::Dark)
        );
    }

    #[test]
    fn priority_view_and_filter_round_trip() {
        let db = flowlist_core::db::Db::default();
        let view = View::Priority(Priority::High);
        assert_eq!(view.key(), "priority:high");
        assert_eq!(View::from_key(&db, "priority:high"), Some(view));
        assert_eq!(View::Priority(Priority::Low).key(), "priority:low");
        assert_eq!(View::from_key(&db, "priority:none"), None);

        let session = Session {
            priority_filter: Some("medium".to_string()),
            ..Session::default()
        };
        assert_eq!(session.priority_filter(), Some(Priority::Medium));
        assert_eq!(Session::default().priority_filter(), None);
    }

    #[test]
    fn priority_filters_are_a_set_and_legacy_single_filter_still_reads() {
        let session = Session {
            priorities: vec!["high".to_string(), "low".to_string()],
            ..Session::default()
        };
        assert_eq!(
            session.priority_filters(),
            BTreeSet::from([Priority::High, Priority::Low])
        );

        // A session written before multi-select keeps its one filter.
        let legacy = Session {
            priority_filter: Some("medium".to_string()),
            ..Session::default()
        };
        assert_eq!(
            legacy.priority_filters(),
            BTreeSet::from([Priority::Medium])
        );
    }

    #[test]
    fn changed_view_and_per_view_options_round_trip() {
        let db = flowlist_core::db::Db::default();
        let view = View::Builtin(BuiltinPerspective::Changed);
        assert_eq!(view.key(), "changed");
        assert_eq!(View::from_key(&db, "changed"), Some(view));

        let session = Session {
            only_available: Some(true),
            follow_system: Some(true),
            view_options: BTreeMap::from([(
                "flagged".to_string(),
                ViewOptions {
                    sort: Some("due".to_string()),
                    group: Some("project".to_string()),
                    show_completed: Some(false),
                    only_available: Some(true),
                    priority: Some("high".to_string()),
                    priorities: Vec::new(),
                    hide_past: Some(true),
                    layout: RowLayout::Columns,
                    density: Density::Compact,
                    hidden_fields: BTreeSet::from(["project".to_string()]),
                    columns: vec!["project".to_string(), "due".to_string()],
                    column_widths: BTreeMap::from([("project".to_string(), 120.0)]),
                    column_width_basis: 720.0,
                    pinned_columns: BTreeSet::from(["project".to_string()]),
                },
            )]),
            ..Session::default()
        };
        let text = serde_json::to_string(&session).unwrap();
        let restored: Session = serde_json::from_str(&text).unwrap();
        assert_eq!(restored.only_available, Some(true));
        assert_eq!(restored.follow_system, Some(true));
        assert_eq!(
            restored.view_options["flagged"].sort.as_deref(),
            Some("due")
        );
        assert_eq!(restored.view_options["flagged"].only_available, Some(true));
        assert_eq!(restored.view_options["flagged"].hide_past, Some(true));
        assert_eq!(
            restored.view_options["flagged"].priority.as_deref(),
            Some("high")
        );
        assert_eq!(
            restored.view_options["flagged"].layout,
            RowLayout::Columns
        );
        assert_eq!(restored.view_options["flagged"].density, Density::Compact);
        assert_eq!(
            restored.view_options["flagged"].hidden_fields,
            BTreeSet::from(["project".to_string()])
        );
        assert_eq!(
            restored.view_options["flagged"].columns,
            vec!["project".to_string(), "due".to_string()]
        );
        assert_eq!(
            restored.view_options["flagged"].column_widths["project"],
            120.0
        );
        assert_eq!(
            restored.view_options["flagged"].column_width_basis,
            720.0
        );
        assert_eq!(
            restored.view_options["flagged"].pinned_columns,
            BTreeSet::from(["project".to_string()])
        );
        // A record written before the row layout existed keeps today's rows.
        let legacy: ViewOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.layout, RowLayout::Fluid);
        assert_eq!(legacy.density, Density::Comfortable);
        assert!(legacy.hidden_fields.is_empty());
        assert_eq!(legacy.columns, default_columns());
        assert!(legacy.column_widths.is_empty());
        assert_eq!(legacy.column_width_basis, 0.0);
    }

    #[test]
    fn a_shared_layout_round_trips_with_pins_and_widths() {
        let options = ViewOptions {
            layout: RowLayout::Columns,
            density: Density::Compact,
            hidden_fields: BTreeSet::from(["dates".to_string()]),
            columns: vec!["tags".to_string(), "project".to_string()],
            column_widths: BTreeMap::from([("tags".to_string(), 140.0)]),
            column_width_basis: 720.0,
            pinned_columns: BTreeSet::from(["tags".to_string()]),
            ..ViewOptions::default()
        };
        let shared = LayoutOptions::from_view(&options);
        assert_eq!(shared.layout, RowLayout::Columns);
        assert_eq!(shared.columns, ["tags", "project"]);
        assert_eq!(shared.pinned_columns, BTreeSet::from(["tags".to_string()]));

        let session = Session {
            shared_layout_enabled: true,
            shared_layout: shared.clone(),
            ..Session::default()
        };
        let text = serde_json::to_string(&session).unwrap();
        let restored: Session = serde_json::from_str(&text).unwrap();
        assert!(restored.shared_layout_enabled);
        assert_eq!(restored.shared_layout, shared);

        let mut back = ViewOptions::default();
        restored.shared_layout.apply_to(&mut back);
        assert_eq!(back.layout, RowLayout::Columns);
        assert_eq!(back.density, Density::Compact);
        assert_eq!(back.columns, ["tags", "project"]);
        assert_eq!(back.column_widths["tags"], 140.0);
        assert_eq!(back.column_width_basis, 720.0);
        assert_eq!(back.pinned_columns, BTreeSet::from(["tags".to_string()]));
        // A session written before shared layouts keeps per-view layouts.
        let legacy: Session = serde_json::from_str("{}").unwrap();
        assert!(!legacy.shared_layout_enabled);
        assert_eq!(legacy.shared_layout.layout, RowLayout::Fluid);
    }

    #[test]
    fn the_default_layout_round_trips_and_defaults_to_fluid() {
        let session = Session {
            default_layout: RowLayout::Columns,
            ..Session::default()
        };
        let text = serde_json::to_string(&session).unwrap();
        let restored: Session = serde_json::from_str(&text).unwrap();
        assert_eq!(restored.default_layout, RowLayout::Columns);
        assert_eq!(Session::default().default_layout, RowLayout::Fluid);
        // A session written before the setting existed keeps fluid.
        let legacy: Session = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.default_layout, RowLayout::Fluid);
    }

    #[test]
    fn focus_scopes_folders_projects_and_parent_paths() {
        let mut db = Db::new();
        let work = db.ensure_folder_path("Work").unwrap();
        let client = db.ensure_folder_path("Work/Client").unwrap();
        let personal = db.ensure_folder_path("Personal").unwrap();
        let alpha = db.ensure_project_path("Work/Client/Alpha").unwrap();
        let beta = db.ensure_project_path("Personal/Beta").unwrap();

        let project = FocusTarget::Project(alpha.clone());
        assert!(project.allows_project(&db, &alpha));
        assert!(!project.allows_project(&db, &beta));
        assert!(project.allows_folder(&db, &work));
        assert!(project.allows_folder(&db, &client));
        assert!(!project.allows_folder(&db, &personal));

        let folder = FocusTarget::Folder(work.clone());
        assert!(folder.allows_project(&db, &alpha));
        assert!(!folder.allows_project(&db, &beta));
        assert!(folder.allows_folder(&db, &work));
        assert!(folder.allows_folder(&db, &client));
        assert!(!folder.allows_folder(&db, &personal));

        let session = Session {
            focus_targets: vec![project.key(), folder.key()],
            last_focus_targets: vec![project.key()],
            focus_banner: Some(false),
            ..Session::default()
        };
        let restored: Session =
            serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
        assert_eq!(restored.focus_targets, vec![project.key(), folder.key()]);
        assert_eq!(restored.last_focus_targets, vec![project.key()]);
        assert_eq!(restored.focus_banner, Some(false));
    }

    #[test]
    fn missing_appearance_uses_the_family_default() {
        assert_eq!(
            session(Some("vesper"), None).theme_choice(),
            (ThemeKind::Vesper, Appearance::Dark)
        );
        assert_eq!(
            session(Some("mist"), None).theme_choice(),
            (ThemeKind::Mist, Appearance::Light)
        );
        assert_eq!(
            session(None, None).theme_choice(),
            (ThemeKind::Plain, Appearance::Light)
        );
        assert_eq!(
            session(None, Some("dark")).theme_choice(),
            (ThemeKind::Plain, Appearance::Dark)
        );
    }

    #[test]
    fn plain_accents_are_per_appearance_and_validated() {
        let session = Session {
            plain_accent_light: Some("#1E4EB8".to_string()),
            plain_accent_dark: Some("8FB6FF".to_string()),
            ..Session::default()
        };
        assert_eq!(session.plain_accent(Appearance::Light), Some(0x1E4EB8));
        assert_eq!(session.plain_accent(Appearance::Dark), Some(0x8FB6FF));

        let broken = Session {
            plain_accent_light: Some("#nothex".to_string()),
            ..Session::default()
        };
        assert_eq!(broken.plain_accent(Appearance::Light), None);
        assert_eq!(Session::default().plain_accent(Appearance::Dark), None);
    }
    #[test]
    fn sidebar_fold_state_round_trips_and_legacy_sessions_default_empty() {
        let mut session = Session::default();
        session.sidebar_expanded = vec!["section:saved".to_string()];
        session.sidebar_collapsed = vec!["section:tags".to_string(), "tag:01ABC".to_string()];
        let restored: Session =
            serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
        assert_eq!(restored.sidebar_expanded, vec!["section:saved"]);
        assert_eq!(
            restored.sidebar_collapsed,
            vec!["section:tags", "tag:01ABC"]
        );

        let legacy: Session = serde_json::from_str("{}").unwrap();
        assert!(legacy.sidebar_expanded.is_empty());
        assert!(legacy.sidebar_collapsed.is_empty());
    }

}
