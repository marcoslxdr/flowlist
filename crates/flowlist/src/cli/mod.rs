//! Command-line interface. Every mutation goes through the same `Store` and
//! `Command` engine as the GUI, so the CLI is fully scriptable and undoable.

use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{Datelike, Duration, Months, NaiveDate, Utc};
use clap::{Args, CommandFactory, Parser, Subcommand};
use serde_json::json;

use flowlist_core::command::{
    Command as CoreCommand, ContainerPlacement, NewProject, NewRoutine, ProjectPatch, RoutinePatch,
    SettingsPatch, TagPatch, TaskPatch, TaskPlacement,
};
use flowlist_core::db::{ContainerPosition, Db, Position};
use flowlist_core::ids::{
    ChecklistId, ContainerId, FolderId, PerspectiveId, ProjectId, RoutineId, TagId, TaskId,
};
use flowlist_core::model::{
    BuiltinPerspective, Condition, DefaultNotification, DueWindow, FilterNode, GroupBy, IconSpec,
    Perspective, Priority, ProjectKind, ProjectStatus, RepeatRule, SortBy, TagStatus, TaskAlert,
    TaskStatus,
};
use flowlist_core::parse::{
    parse_duration, parse_quick, parse_repeat, parse_stamp, with_default_time,
};
use flowlist_core::paths::DataPaths;
use flowlist_core::persist;
use flowlist_core::query::{self, Availability, Group};
use flowlist_core::store::Store;
use flowlist_core::time::{Stamp, local_date, now, parse_weekday, weekday_short};
use flowlist_core::{export, search, stats, taskpaper};

use crate::render;

mod calendar;

#[derive(Parser, Debug, Clone)]
#[command(
    name = "flowlist",
    version,
    about = "A fast, local-first task manager",
    long_about = "Flowlist keeps your tasks in one JSON library shared by the GUI, CLI and MCP server. \
Add tasks with quick-entry syntax, work in perspectives, and undo anything."
)]
pub struct Cli {
    /// Library directory (defaults to the platform data directory).
    #[arg(long, global = true, env = "FLOWLIST_HOME", value_name = "DIR")]
    pub data_dir: Option<PathBuf>,

    /// Emit machine-readable JSON.
    #[arg(long, global = true)]
    pub json: bool,

    /// Suppress success output; errors still reach stderr.
    #[arg(long, short = 'q', global = true)]
    pub quiet: bool,

    /// Colour: auto, always or never. NO_COLOR is honoured in auto.
    #[arg(long, global = true, value_name = "WHEN")]
    pub color: Option<String>,

    /// Open the GUI and reveal this task (used by Windows toast activation).
    #[arg(long, global = true, hide = true, value_name = "ID")]
    pub open_task: Option<String>,

    /// Open the GUI and start importing this email (used by Open With).
    #[arg(
        long,
        global = true,
        hide = true,
        value_name = "PATH",
        action = clap::ArgAction::Append
    )]
    pub open_email: Vec<PathBuf>,

    /// Internal launch payload from a Windows toast click.
    #[arg(long, global = true, hide = true, value_name = "HEX")]
    pub toast_payload: Option<String>,

    #[command(subcommand)]
    pub command: Option<CliCommand>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum CliCommand {
    /// Add a task using quick-entry syntax.
    #[command(alias = "capture", alias = "a")]
    Add(AddArgs),
    /// Create a tree of tasks from an indented outline.
    Paste(PasteArgs),
    /// Show overdue, due-today and planned-today work.
    Agenda(AgendaArgs),
    /// Show a terminal calendar of due and planned work.
    #[command(alias = "cal")]
    Calendar(CalendarArgs),
    /// Show the change history, newest first.
    Log(LogArgs),
    /// Print a shell completion script, or install it for this shell.
    #[command(after_help = "Examples:
  flowlist completions fish            print the script to stdout
  flowlist completions --install       detect $SHELL and write it
  flowlist completions zsh --install   write the zsh script

fish and bash load the installed file in a new shell; zsh needs ~/.zfunc on
$fpath, elvish needs `use flowlist` in rc.elv, and PowerShell has no
per-command file (add the printed script to $PROFILE).")]
    Completions(CompletionsArgs),
    /// List tasks from a perspective, project, tag or saved filter.
    #[command(alias = "ls")]
    List(ListArgs),
    /// Mark tasks complete (or incomplete with --undo).
    #[command(alias = "complete")]
    Done(DoneArgs),
    /// Edit a task's fields.
    Edit(EditArgs),
    /// Move tasks to Trash (or permanently delete them with `trash`).
    #[command(alias = "rm", alias = "delete")]
    Remove(RemoveArgs),
    /// Inspect Trash, restore tasks, delete them forever, or empty it.
    Trash(TrashArgs),
    /// Move tasks between the inbox, projects and parents.
    #[command(alias = "move")]
    Mv(MvArgs),
    /// Turn a task and its subtasks into a project.
    Convert(ConvertArgs),
    /// Manage checklist items inside a task.
    #[command(alias = "check")]
    Checklist(ChecklistArgs),
    /// Manage daily routines with several checks per day.
    Routine(RoutineArgs),
    /// Run the pomodoro timer (focus, short and long breaks).
    #[command(alias = "pomo")]
    Pomodoro(PomodoroArgs),
    /// Undo the last change.
    Undo(UndoArgs),
    /// Redo an undone change.
    Redo(UndoArgs),
    /// Manage tags (contexts).
    Tag(TagArgs),
    /// List tags.
    Tags,
    /// Manage projects.
    #[command(alias = "proj")]
    Project(ProjectArgs),
    /// Manage folders.
    Folder(FolderArgs),
    /// Manage custom perspectives.
    Perspective(PerspectiveArgs),
    /// Review projects that are due.
    Review(ReviewArgs),
    /// Search tasks, projects, folders, tags and perspectives.
    Search(SearchArgs),
    /// Print library counters, with bars for due work and projects.
    Stats(StatsArgs),
    /// Read or change library-wide settings.
    Settings(SettingsArgs),
    /// Export the library as JSON or TaskPaper.
    Export(ExportArgs),
    /// Import a JSON or TaskPaper library.
    Import(ImportArgs),
    /// Diagnose (and optionally repair) the library.
    Doctor(DoctorArgs),
    /// Print the library location.
    Where,
    /// Put the flowlist executable on PATH.
    InstallCli,
    /// Remove the flowlist command from PATH.
    UninstallCli,
    /// Remove the app and its command, keeping or deleting the library.
    Uninstall(UninstallArgs),
    /// Serve the library to the Android app over the local network.
    Serve(ServeArgs),
    /// Run the MCP server on stdio.
    Mcp,
    /// Open the graphical application.
    Gui,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ServeArgs {
    /// Port to listen on (default 7777).
    #[arg(long)]
    pub port: Option<u16>,
    /// Interface to bind (default 0.0.0.0, so phones on the LAN can reach it).
    #[arg(long)]
    pub bind: Option<String>,
    /// Install and start the login-time background server.
    #[arg(long)]
    pub install_agent: bool,
    /// Stop and remove the login-time background server.
    #[arg(long)]
    pub uninstall_agent: bool,
    /// Print whether the server is running and the current pairing code.
    #[arg(long)]
    pub status: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct UninstallArgs {
    /// Keep the library, backups and history.
    #[arg(long, conflicts_with = "purge_data")]
    pub keep_data: bool,
    /// Delete the library, backups and history as well.
    #[arg(long, conflicts_with = "keep_data")]
    pub purge_data: bool,
    /// Do not ask for confirmation.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Print what would be removed without removing it.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct AddArgs {
    /// Task text; supports `#tag`, `::Project`, `due:`, `planned:`, `est:`, `!`
    /// and `// note`.
    #[arg(value_name = "TEXT")]
    pub text: Vec<String>,
    /// File into a project (a path like `Work/Website` is created if needed).
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Attach a tag; repeat for several tags.
    #[arg(long = "tag", short = 't')]
    pub tags: Vec<String>,
    #[arg(long)]
    pub due: Option<String>,
    #[arg(long)]
    pub defer: Option<String>,
    /// A planning date; it never changes availability.
    #[arg(long)]
    pub planned: Option<String>,
    #[arg(long)]
    pub estimate: Option<String>,
    #[arg(long)]
    pub repeat: Option<String>,
    #[arg(long)]
    pub note: Option<String>,
    #[arg(long)]
    pub flag: bool,
    /// low | medium | high.
    #[arg(long)]
    pub priority: Option<String>,
    /// Make this a subtask of an existing task.
    #[arg(long)]
    pub parent: Option<String>,
    /// Opt this task into full-screen reminders.
    #[arg(long)]
    pub fullscreen: bool,
    /// Attach a file path or http(s) link; repeat for several attachments.
    #[arg(long = "attach")]
    pub attachments: Vec<String>,
    /// Alerts such as `due:-15m, defer` relative to the event.
    #[arg(long)]
    pub alerts: Option<String>,
    /// Remove a default notification: defer, planned, latest_start or due.
    #[arg(long = "remove-notification")]
    pub remove_notifications: Vec<String>,
    /// Add an absolute custom notification date/time.
    #[arg(long = "custom-notification")]
    pub custom_notifications: Vec<String>,
    /// Read the task text from stdin (one task; use `paste` for outlines).
    #[arg(long)]
    pub stdin: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct PasteArgs {
    /// Read the outline from this file instead of stdin (`-` is stdin).
    #[arg(long, short = 'f', value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// File the new roots into a project (a path like `Work/Website` is created).
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Attach a tag to each new root; repeat for several tags.
    #[arg(long = "tag", short = 't')]
    pub tags: Vec<String>,
    /// Make the outline's roots children of this task.
    #[arg(long)]
    pub parent: Option<String>,
    /// Print the tree without writing anything.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct CalendarArgs {
    /// First month to show, as YYYY-MM (default: this month).
    #[arg(value_name = "MONTH")]
    pub month: Option<String>,
    /// How many months to show (default: four, or fewer if the window is narrow).
    #[arg(long)]
    pub months: Option<usize>,
    /// Show ISO week numbers.
    #[arg(long)]
    pub weeks: bool,
    /// Restrict the calendar to a project (path or name).
    #[arg(long, short = 'p')]
    pub project: Option<String>,
}

#[derive(Args, Debug, Clone, Default)]
pub struct StatsArgs {
    /// Output shape: text, table or json.
    #[arg(long)]
    pub format: Option<String>,
    /// Draw bars even when output is piped.
    #[arg(long)]
    pub bars: bool,
    /// Never draw bars.
    #[arg(long)]
    pub no_bars: bool,
    /// Use # instead of block characters.
    #[arg(long)]
    pub ascii: bool,
}

#[derive(Args, Debug, Clone)]
pub struct CompletionsArgs {
    /// Shell to write for; with --install, defaults to $SHELL.
    #[arg(value_enum)]
    pub shell: Option<clap_complete::Shell>,
    /// Write the script to the shell's standard user location.
    #[arg(long)]
    pub install: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct AgendaArgs {
    /// Leave the overdue group out.
    #[arg(long)]
    pub hide_overdue: bool,
    /// Only tasks that are available now (not deferred or blocked).
    #[arg(long)]
    pub available: bool,
    /// Show at most N tasks across the groups, in agenda order.
    #[arg(long)]
    pub limit: Option<usize>,
    /// Output shape: text, table, tsv or json.
    #[arg(long)]
    pub format: Option<String>,
    /// Alias for --format table.
    #[arg(long)]
    pub tidy: bool,
    /// Columns for the table or tsv output (see `list --columns help`).
    #[arg(long)]
    pub columns: Option<String>,
}

#[derive(Args, Debug, Clone, Default)]
pub struct LogArgs {
    /// Show at most N entries, newest first; 0 shows all.
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ListArgs {
    #[arg(long)]
    pub inbox: bool,
    #[arg(long)]
    pub today: bool,
    #[arg(long)]
    pub flagged: bool,
    #[arg(long)]
    pub forecast: bool,
    #[arg(long)]
    pub review: bool,
    #[arg(long)]
    pub completed: bool,
    /// List tasks currently in Trash.
    #[arg(long)]
    pub trash: bool,
    /// List tasks changed recently (the Changed perspective).
    #[arg(long)]
    pub changed: bool,
    /// List tasks that have attachments (files or links).
    #[arg(long)]
    pub attachments: bool,
    /// List tasks with an active full-screen reminder.
    #[arg(long)]
    pub fullscreen: bool,
    /// List the tasks of finished and dropped projects.
    #[arg(long)]
    pub archive: bool,
    /// Output shape: text | table | tsv | json. Defaults to table on a
    /// terminal and text when piped.
    #[arg(long)]
    pub format: Option<String>,
    /// Alias for --format table.
    #[arg(long)]
    pub tidy: bool,
    /// Print one task id per line, nothing else.
    #[arg(long)]
    pub ids_only: bool,
    /// Print the number of matching tasks.
    #[arg(long)]
    pub count: bool,
    /// Columns for the table or tsv output: a comma list, or `default`,
    /// `minimal`, `all`. Read from FLOWLIST_TABLE_COLUMNS when omitted.
    /// `--columns help` prints the available names.
    #[arg(
        long,
        long_help = "Columns for the table or tsv output, in paint order: id, task, project, tags, due, defer, planned, est, priority, flag. Presets: default, minimal, all. `task` is required. `--columns help` lists them; FLOWLIST_TABLE_COLUMNS supplies a default. Passing --columns implies --format table."
    )]
    pub columns: Option<String>,
    /// low | medium | high.
    #[arg(long)]
    pub priority: Option<String>,
    #[arg(long)]
    pub available: bool,
    #[arg(long = "tag", short = 't')]
    pub tag: Vec<String>,
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    #[arg(long)]
    pub folder: Option<String>,
    #[arg(long, short = 'P')]
    pub perspective: Option<String>,
    #[arg(long, short = 's')]
    pub search: Option<String>,
    /// Filter by due window or date (`today`, `overdue`, `next7`, `2026-12-01`).
    #[arg(long)]
    pub due: Option<String>,
    /// Filter by planned window or date (`today`, `next7`, `2026-12-01`).
    #[arg(long)]
    pub planned: Option<String>,
    /// manual | due | defer | planned | name | flagged | estimate | created | completed |
    /// due_flagged | tag | added | changed | dropped | review
    #[arg(long, default_value = "manual")]
    pub sort: String,
    /// none | project | folder | tag | tags_combined | due | defer | planned |
    /// completed | dropped | added | changed | review | flagged | estimate
    #[arg(long)]
    pub group: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
    #[arg(long)]
    pub include_completed: bool,
}

#[derive(Args, Debug, Clone)]
pub struct DoneArgs {
    #[arg(value_name = "ID", required = true)]
    pub ids: Vec<String>,
    /// Mark incomplete instead.
    #[arg(long)]
    pub undo: bool,
}

#[derive(Args, Debug, Clone)]
pub struct EditArgs {
    #[arg(value_name = "ID")]
    pub id: String,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub notes: Option<String>,
    /// A date phrase, or `none` to clear.
    #[arg(long)]
    pub due: Option<String>,
    #[arg(long)]
    pub defer: Option<String>,
    /// A planning date, or `none` to clear.
    #[arg(long)]
    pub planned: Option<String>,
    /// `30m`, `1h30m`, or `none`.
    #[arg(long)]
    pub estimate: Option<String>,
    #[arg(long)]
    pub flag: bool,
    #[arg(long)]
    pub unflag: bool,
    /// A repeat rule, or `none`.
    #[arg(long)]
    pub repeat: Option<String>,
    /// Project path, or `inbox` to clear.
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// Parent task id, or `none` to clear.
    #[arg(long)]
    pub parent: Option<String>,
    #[arg(long)]
    pub sequential: bool,
    /// parallel | sequential | one_off.
    #[arg(long)]
    pub step_mode: Option<String>,
    /// Opt this task into full-screen reminders.
    #[arg(long)]
    pub fullscreen: bool,
    /// Turn full-screen reminders off.
    #[arg(long)]
    pub no_fullscreen: bool,
    /// low | medium | high; `none` clears it.
    #[arg(long)]
    pub priority: Option<String>,
    /// Attach a file path or http(s) link; repeat for several attachments.
    #[arg(long = "attach")]
    pub attachments: Vec<String>,
    /// Remove every attachment.
    #[arg(long)]
    pub clear_attachments: bool,
    /// Extra relative alerts such as `due:-15m, defer`; `none` clears them.
    #[arg(long)]
    pub alerts: Option<String>,
    /// Remove a default notification: defer, planned, latest_start or due.
    #[arg(long = "remove-notification")]
    pub remove_notifications: Vec<String>,
    /// Restore a previously removed default notification.
    #[arg(long = "restore-notification")]
    pub restore_notifications: Vec<String>,
    /// Add an absolute custom notification date/time.
    #[arg(long = "custom-notification")]
    pub custom_notifications: Vec<String>,
    /// Remove every absolute custom notification.
    #[arg(long)]
    pub clear_custom_notifications: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ConvertArgs {
    #[arg(value_name = "ID")]
    pub id: String,
    /// Folder path for the new project; defaults to the task's folder.
    #[arg(long)]
    pub folder: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct TrashArgs {
    /// Restore these task ids (and their subtrees).
    #[arg(long, value_name = "ID")]
    pub restore: Vec<String>,
    /// Permanently delete these task ids (and their subtrees).
    #[arg(long, value_name = "ID")]
    pub delete: Vec<String>,
    /// Permanently delete every trashed task.
    #[arg(long)]
    pub empty: bool,
}

#[derive(Args, Debug, Clone)]
pub struct RemoveArgs {
    #[arg(value_name = "ID", required = true)]
    pub ids: Vec<String>,
    /// Move the whole repeating series to Trash, not just this occurrence.
    #[arg(long)]
    pub series: bool,
}

#[derive(Args, Debug, Clone)]
pub struct MvArgs {
    #[arg(value_name = "ID", required = true)]
    pub ids: Vec<String>,
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    #[arg(long)]
    pub folder: Option<String>,
    #[arg(long)]
    pub parent: Option<String>,
    #[arg(long)]
    pub inbox: bool,
    #[arg(long)]
    pub before: Option<String>,
    #[arg(long)]
    pub after: Option<String>,
    #[arg(long)]
    pub start: bool,
}

#[derive(Args, Debug, Clone)]
pub struct UndoArgs {
    #[arg(long, default_value_t = 1)]
    pub steps: usize,
}

#[derive(Args, Debug, Clone)]
pub struct ChecklistArgs {
    #[command(subcommand)]
    pub command: ChecklistCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ChecklistCommand {
    /// List the checklist items of a task.
    #[command(alias = "ls")]
    List {
        #[arg(value_name = "TASK")]
        task: String,
        /// Hide completed items.
        #[arg(long)]
        hide_done: bool,
    },
    /// Append a checklist item (or insert it before an index).
    Add {
        #[arg(value_name = "TASK")]
        task: String,
        #[arg(value_name = "TITLE", required = true)]
        title: Vec<String>,
        /// Zero-based index to insert before.
        #[arg(long)]
        before: Option<usize>,
    },
    /// Rename an item or mark it complete/incomplete.
    #[command(alias = "edit")]
    Set {
        #[arg(value_name = "TASK")]
        task: String,
        #[arg(value_name = "ITEM")]
        item: String,
        #[arg(long)]
        title: Option<String>,
        /// Mark the item complete.
        #[arg(long)]
        done: bool,
        /// Mark the item incomplete.
        #[arg(long)]
        undone: bool,
    },
    /// Move an item to a zero-based index.
    #[command(alias = "mv")]
    Move {
        #[arg(value_name = "TASK")]
        task: String,
        #[arg(value_name = "ITEM")]
        item: String,
        #[arg(long)]
        to: usize,
    },
    /// Remove a checklist item.
    #[command(alias = "rm")]
    Remove {
        #[arg(value_name = "TASK")]
        task: String,
        #[arg(value_name = "ITEM")]
        item: String,
    },
}

#[derive(Args, Debug, Clone)]
pub struct TagArgs {
    #[command(subcommand)]
    pub command: TagCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum TagCommand {
    /// Create a tag (nested paths are created as needed).
    Add(TagAddArgs),
    /// Delete a tag.
    #[command(alias = "rm")]
    Remove { id: String },
    /// Edit a tag.
    Set(TagSetArgs),
}

#[derive(Args, Debug, Clone)]
pub struct TagAddArgs {
    #[arg(value_name = "PATH")]
    pub path: String,
    #[arg(long)]
    pub parent: Option<String>,
    /// available | blocked | on-hold
    #[arg(long)]
    pub status: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub lat: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub lon: Option<f64>,
}

#[derive(Args, Debug, Clone)]
pub struct TagSetArgs {
    #[arg(value_name = "ID")]
    pub id: String,
    #[arg(long)]
    pub name: Option<String>,
    /// Parent tag path, or `none`.
    #[arg(long)]
    pub parent: Option<String>,
    /// available | blocked | on-hold
    #[arg(long)]
    pub status: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub lat: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub lon: Option<f64>,
    #[arg(long)]
    pub clear_location: bool,
}

#[derive(Args, Debug, Clone)]
pub struct RoutineArgs {
    #[command(subcommand)]
    pub command: RoutineCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum RoutineCommand {
    /// Add a daily routine, e.g. `routine add "Brush teeth" --times 3`.
    Add(RoutineAddArgs),
    /// List routines with today's checks.
    #[command(alias = "ls")]
    List {
        /// Only routines scheduled today.
        #[arg(long)]
        today: bool,
    },
    /// Record one more check today.
    Check { id: String },
    /// Remove the most recent check today.
    Uncheck { id: String },
    /// Set today's check count directly.
    Set { id: String, count: u32 },
    /// Edit a routine's title, checks per day, days, bounds or state.
    Edit(RoutineEditArgs),
    /// Delete a routine and its check history (undoable).
    Delete { id: String },
}

#[derive(Args, Debug, Clone, Default)]
pub struct RoutineAddArgs {
    /// Routine title, e.g. "Brush teeth".
    #[arg(value_name = "TITLE", required = true)]
    pub title: Vec<String>,
    /// Checks expected per scheduled day (1-12).
    #[arg(long = "times", alias = "checks", short = 'n', default_value = "1")]
    pub times: u32,
    /// Days to run: daily, weekdays, weekends, or mon,tue,wed.
    #[arg(long)]
    pub days: Option<String>,
    /// First scheduled date (YYYY-MM-DD).
    #[arg(long)]
    pub start: Option<String>,
    /// Last scheduled date (YYYY-MM-DD).
    #[arg(long)]
    pub end: Option<String>,
    #[arg(long)]
    pub note: Option<String>,
}

#[derive(Args, Debug, Clone, Default)]
pub struct RoutineEditArgs {
    pub id: String,
    /// New title words.
    #[arg(value_name = "TITLE")]
    pub title: Vec<String>,
    /// Checks expected per scheduled day (1-12).
    #[arg(long = "times", alias = "checks", short = 'n')]
    pub times: Option<u32>,
    /// Days to run: daily, weekdays, weekends, or mon,tue,wed.
    #[arg(long)]
    pub days: Option<String>,
    /// First scheduled date (YYYY-MM-DD), or `none` to clear.
    #[arg(long)]
    pub start: Option<String>,
    /// Last scheduled date (YYYY-MM-DD), or `none` to clear.
    #[arg(long)]
    pub end: Option<String>,
    #[arg(long)]
    pub note: Option<String>,
    /// Pause the routine (excludes it from every day).
    #[arg(long, conflicts_with = "resume")]
    pub pause: bool,
    /// Resume a paused routine.
    #[arg(long)]
    pub resume: bool,
}

#[derive(Args, Debug, Clone)]
pub struct PomodoroArgs {
    #[command(subcommand)]
    pub command: PomodoroCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum PomodoroCommand {
    /// Show the timer, phase, cycle and configuration.
    Status,
    /// Start or resume the timer, optionally linked to a task.
    Start {
        /// Task id or unique prefix to focus on.
        #[arg(long)]
        task: Option<String>,
    },
    Pause,
    Resume,
    /// Skip the current phase (a skipped focus does not count).
    Skip,
    /// Stop and re-arm the current phase, keeping the set.
    Stop,
    /// Clear the linked task, keeping the timer.
    Unlink,
    /// Reset the phase (--all also resets cycle, count and link).
    Reset {
        #[arg(long)]
        all: bool,
    },
    /// Advance the timer if its phase has run out.
    Tick,
    /// Show or change cycle lengths.
    Config(PomodoroConfigArgs),
}

#[derive(Args, Debug, Clone, Default)]
pub struct PomodoroConfigArgs {
    /// Focus length in minutes (1-180).
    #[arg(long)]
    pub focus: Option<u32>,
    /// Short break in minutes (1-180).
    #[arg(long)]
    pub short: Option<u32>,
    /// Long break in minutes (1-180).
    #[arg(long)]
    pub long: Option<u32>,
    /// Focus sessions before a long break (1-12).
    #[arg(long)]
    pub cycles: Option<u32>,
    /// Auto-start breaks after a completed focus.
    #[arg(long)]
    pub auto_start_breaks: Option<bool>,
    /// Auto-start the next focus after a break.
    #[arg(long)]
    pub auto_start_focus: Option<bool>,
    /// Alert with a system notification when a phase finishes.
    #[arg(long)]
    pub notify_on_end: Option<bool>,
}

#[derive(Args, Debug, Clone)]
pub struct ProjectArgs {
    #[command(subcommand)]
    pub command: ProjectCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ProjectCommand {
    Add(ProjectAddArgs),
    /// List projects.
    #[command(alias = "ls")]
    List {
        /// Include done, dropped and archived projects.
        #[arg(long)]
        closed: bool,
    },
    /// Set active | on-hold | done | dropped.
    Status {
        id: String,
        status: String,
    },
    /// Archive projects, or unarchive them with --undo.
    Archive {
        #[arg(value_name = "ID", required = true)]
        ids: Vec<String>,
        #[arg(long)]
        undo: bool,
    },
    /// Delete a project, moving its tasks to Trash.
    Delete {
        id: String,
    },
    /// Mark a project reviewed.
    Review {
        id: String,
        #[arg(long)]
        on: Option<String>,
    },
    /// Edit project fields.
    Edit(ProjectEditArgs),
    /// Move a project within its folder or to another folder.
    Move {
        id: String,
        /// Destination folder (a path); `none` moves it to the library root.
        #[arg(long)]
        folder: Option<String>,
        /// Place it before this project.
        #[arg(long, conflicts_with_all = ["after", "start"])]
        before: Option<String>,
        /// Place it after this project.
        #[arg(long, conflicts_with_all = ["start"])]
        after: Option<String>,
        /// Place it first in its folder.
        #[arg(long)]
        start: bool,
    },
}

#[derive(Args, Debug, Clone)]
pub struct ProjectAddArgs {
    #[arg(value_name = "NAME")]
    pub name: String,
    #[arg(long)]
    pub folder: Option<String>,
    #[arg(long)]
    pub note: Option<String>,
    #[arg(long)]
    pub due: Option<String>,
    #[arg(long)]
    pub defer: Option<String>,
    #[arg(long)]
    pub planned: Option<String>,
    #[arg(long)]
    pub review_days: Option<u32>,
    #[arg(long)]
    pub sequential: bool,
    /// parallel | sequential | single_actions.
    #[arg(long)]
    pub kind: Option<String>,
    /// A named icon (project, star, rocket, …) or one emoji such as 🏃
    #[arg(long)]
    pub icon: Option<String>,
    /// auto | manual. Auto marks the project done with its last task.
    #[arg(long)]
    pub completion: Option<String>,
    /// Opt the project into full-screen reminders.
    #[arg(long)]
    pub fullscreen: bool,
    /// Attach a file path or http(s) link; repeat for several attachments.
    #[arg(long = "attach")]
    pub attachments: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub struct ProjectEditArgs {
    #[arg(value_name = "ID")]
    pub id: String,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long)]
    pub note: Option<String>,
    /// Folder path, or `none`.
    #[arg(long)]
    pub folder: Option<String>,
    #[arg(long)]
    pub due: Option<String>,
    #[arg(long)]
    pub defer: Option<String>,
    #[arg(long)]
    pub planned: Option<String>,
    #[arg(long)]
    pub review_days: Option<u32>,
    #[arg(long)]
    pub next_review: Option<String>,
    /// auto | manual. Auto marks the project done with its last task.
    #[arg(long)]
    pub completion: Option<String>,
    #[arg(long)]
    pub sequential: bool,
    /// parallel | sequential | single_actions.
    #[arg(long)]
    pub kind: Option<String>,
    /// A named icon (project, star, rocket, …) or one emoji such as 🏃
    #[arg(long)]
    pub icon: Option<String>,
    /// Opt the project into full-screen reminders.
    #[arg(long)]
    pub fullscreen: bool,
    /// Turn full-screen reminders off.
    #[arg(long)]
    pub no_fullscreen: bool,
    /// Attach a file path or http(s) link; repeat for several attachments.
    #[arg(long = "attach")]
    pub attachments: Vec<String>,
    /// Remove every attachment.
    #[arg(long)]
    pub clear_attachments: bool,
    /// Alerts such as `due:-15m, defer`; `none` clears them.
    #[arg(long)]
    pub alerts: Option<String>,
    /// Remove a default notification: defer, planned, latest_start or due.
    #[arg(long = "remove-notification")]
    pub remove_notifications: Vec<String>,
    /// Restore a previously removed default notification.
    #[arg(long = "restore-notification")]
    pub restore_notifications: Vec<String>,
    /// Add an absolute custom notification date/time.
    #[arg(long = "custom-notification")]
    pub custom_notifications: Vec<String>,
    /// Remove every absolute custom notification.
    #[arg(long)]
    pub clear_custom_notifications: bool,
}

#[derive(Args, Debug, Clone)]
pub struct FolderArgs {
    #[command(subcommand)]
    pub command: FolderCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum FolderCommand {
    Add {
        path: String,
        /// Opt every project and task in this folder into full-screen reminders.
        #[arg(long)]
        fullscreen: bool,
    },
    #[command(alias = "ls")]
    List,
    Rename {
        id: String,
        name: String,
    },
    /// Archive every project inside a folder, or unarchive them with --undo.
    Archive {
        id: String,
        #[arg(long)]
        undo: bool,
    },
    /// Delete a folder, its nested folders and their projects; tasks move to Trash.
    #[command(alias = "rm")]
    Remove {
        id: String,
    },
}

#[derive(Args, Debug, Clone)]
pub struct PerspectiveArgs {
    #[command(subcommand)]
    pub command: PerspectiveCommand,
}

#[derive(Subcommand, Debug, Clone)]
pub enum PerspectiveCommand {
    Add(PerspectiveAddArgs),
    Edit(PerspectiveEditArgs),
    #[command(alias = "ls")]
    List,
    #[command(alias = "rm")]
    Remove {
        id: String,
    },
}

#[derive(Args, Debug, Clone)]
pub struct PerspectiveAddArgs {
    #[arg(value_name = "NAME")]
    pub name: String,
    /// A JSON filter tree, e.g. '{"type":"condition","condition":{"type":"flagged","value":true}}'
    #[arg(long)]
    pub filter: Option<String>,
    /// none | project | folder | tag | tags_combined | due | defer | planned |
    /// completed | dropped | added | changed | review | flagged | estimate
    #[arg(long)]
    pub group_by: Option<String>,
    #[arg(long)]
    pub sort: Option<String>,
    /// none | project | folder | due | defer | planned | review | added | changed
    #[arg(long)]
    pub project_group: Option<String>,
    /// manual | name | due | defer | planned | review | created | added | changed
    #[arg(long)]
    pub project_sort: Option<String>,
    #[arg(long)]
    pub show_completed: bool,
    /// Keep this view above the saved views.
    #[arg(long)]
    pub pinned: bool,
    /// A named icon (pin, star, rocket, …) or one emoji such as 🏃
    #[arg(long)]
    pub icon: Option<String>,
    /// One-line description shown under the view title.
    #[arg(long, alias = "note")]
    pub description: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct PerspectiveEditArgs {
    #[arg(value_name = "ID")]
    pub id: String,
    #[arg(long)]
    pub name: Option<String>,
    /// A JSON filter tree.
    #[arg(long)]
    pub filter: Option<String>,
    #[arg(long)]
    pub group_by: Option<String>,
    #[arg(long)]
    pub sort: Option<String>,
    #[arg(long)]
    pub project_group: Option<String>,
    #[arg(long)]
    pub project_sort: Option<String>,
    #[arg(long)]
    pub show_completed: bool,
    #[arg(long)]
    pub hide_completed: bool,
    /// Keep this view above the saved views.
    #[arg(long)]
    pub pinned: bool,
    #[arg(long)]
    pub unpinned: bool,
    /// A named icon or one emoji; `none` clears it.
    #[arg(long)]
    pub icon: Option<String>,
    /// One-line description shown under the view title.
    #[arg(long, alias = "note")]
    pub description: Option<String>,
}

#[derive(Args, Debug, Clone, Default)]
pub struct SettingsArgs {
    #[command(subcommand)]
    pub command: Option<SettingsCommand>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum SettingsCommand {
    #[command(alias = "show")]
    Get,
    #[command(alias = "update")]
    Set(SettingsSetArgs),
}

#[derive(Args, Debug, Clone)]
pub struct SettingsSetArgs {
    /// KEY=VALUE pairs, for example trash_retention_days=30
    /// forecast_flagged=true default_due_time=17:00.
    #[arg(value_name = "KEY=VALUE", required = true)]
    pub values: Vec<String>,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ReviewArgs {
    #[command(subcommand)]
    pub command: Option<ReviewCommand>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ReviewCommand {
    Done {
        id: String,
        #[arg(long)]
        on: Option<String>,
    },
}

#[derive(Args, Debug, Clone)]
pub struct SearchArgs {
    #[arg(value_name = "QUERY")]
    pub query: String,
    #[arg(long, default_value_t = 25)]
    pub limit: usize,
}

#[derive(Args, Debug, Clone)]
pub struct ExportArgs {
    /// json | taskpaper
    #[arg(long, default_value = "taskpaper")]
    pub format: String,
    /// Write to a file instead of stdout.
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,
    /// Write a timestamped copy of data.json into the backups directory.
    #[arg(long)]
    pub backup: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ImportArgs {
    #[arg(value_name = "FILE")]
    pub file: String,
    /// auto | json | taskpaper | eml
    #[arg(long, default_value = "auto")]
    pub format: String,
    /// Merge into the current library instead of replacing it.
    #[arg(long)]
    pub merge: bool,
}

#[derive(Args, Debug, Clone)]
pub struct DoctorArgs {
    /// Repair dangling references and re-index ordering arrays.
    #[arg(long)]
    pub fix: bool,
}

static QUIET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 0 auto, 1 always, 2 never; set once from --color so run() can paint errors.
static COLOR: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Marks a failure that is not the caller's fault: a broken library, a failed
/// install, an internal invariant. The default for plain CLI messages is usage.
#[derive(Debug)]
struct Runtime(anyhow::Error);

impl std::fmt::Display for Runtime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:#}", self.0)
    }
}

impl std::error::Error for Runtime {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

fn runtime_error(error: anyhow::Error) -> anyhow::Error {
    Runtime(error).into()
}

macro_rules! runtime {
    ($($arg:tt)*) => {
        return Err(runtime_error(anyhow!($($arg)*)))
    };
}

/// Print unless `--quiet` was given. Errors go to stderr and are unaffected.
macro_rules! inform {
    ($($arg:tt)*) => {{
        if !QUIET.load(std::sync::atomic::Ordering::Relaxed) {
            println!($($arg)*);
        }
    }};
}

#[derive(Clone, Copy)]
pub enum ColorChoice {
    Auto,
    Always,
    Never,
}

/// Rust starts with SIGPIPE ignored, so a reader that quits turns the next
/// `println!` into a panic. Unix tools die quietly at that point instead.
#[cfg(unix)]
fn restore_sigpipe() {
    // SAFETY: SIG_DFL is a valid disposition, and this runs before any
    // threads or writers exist.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(windows)]
fn restore_sigpipe() {
    enable_ansi();
    install_broken_pipe_guard();
}

#[cfg(not(any(unix, windows)))]
fn restore_sigpipe() {}

/// Windows has no SIGPIPE. Rust turns a closed stdout into a panic; catch that
/// one panic and exit cleanly, the way a Unix tool dies at SIGPIPE.
#[cfg(windows)]
fn install_broken_pipe_guard() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if is_broken_pipe_message(panic_message(info)) {
            std::process::exit(0);
        }
        previous(info);
    }));
}

#[cfg(windows)]
fn panic_message<'a>(info: &'a std::panic::PanicHookInfo<'a>) -> &'a str {
    if let Some(message) = info.payload().downcast_ref::<String>() {
        message
    } else if let Some(message) = info.payload().downcast_ref::<&str>() {
        message
    } else {
        ""
    }
}

fn is_broken_pipe_message(message: &str) -> bool {
    message.contains("failed printing to stdout")
        && (message.contains("os error 232") || message.to_ascii_lowercase().contains("pipe"))
}

/// A writer that returns ERROR_BROKEN_PIPE directly reaches the anyhow path
/// instead of the panic path. Treat it as a clean stop too.
fn broken_pipe_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

/// Windows Terminal understands ANSI, but older consoles need virtual-terminal
/// processing switched on. Pipes and redirected handles fail the call and are
/// left alone.
#[cfg(windows)]
fn enable_ansi() {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(handle: u32) -> *mut c_void;
        fn GetConsoleMode(handle: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut c_void, mode: u32) -> i32;
    }
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    unsafe {
        for handle in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let handle = GetStdHandle(handle);
            let mut mode = 0;
            if !handle.is_null() && handle as isize != -1 && GetConsoleMode(handle, &mut mode) != 0
            {
                let _ = SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
    }
}

pub fn run() -> i32 {
    restore_sigpipe();
    match try_run() {
        Ok(()) => 0,
        Err(error) if broken_pipe_error(&error) => 0,
        Err(error) => {
            let mode = COLOR.load(std::sync::atomic::Ordering::Relaxed);
            let enabled = match mode {
                1 => true,
                2 => false,
                _ => {
                    use std::io::IsTerminal as _;
                    std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none()
                }
            };
            if enabled {
                eprintln!("\x1b[31merror:\x1b[0m {error:#}");
            } else {
                eprintln!("error: {error:#}");
            }
            exit_code(&error)
        }
    }
}

/// 2 when the request was wrong, 1 when the library or the machine failed.
fn exit_code(error: &anyhow::Error) -> i32 {
    if error.chain().any(|cause| cause.is::<Runtime>()) {
        return 1;
    }
    for cause in error.chain() {
        if let Some(core) = cause.downcast_ref::<flowlist_core::Error>() {
            return if core.is_usage() { 2 } else { 1 };
        }
        if cause.is::<std::io::Error>() || cause.is::<serde_json::Error>() {
            return 1;
        }
    }
    2
}

fn try_run() -> Result<()> {
    let mut cli = Cli::parse();
    if let Some(encoded) = cli.toast_payload.take()
        && let Some((root, task)) = crate::toast_payload::decode(&encoded)
    {
        cli.data_dir = Some(root);
        if task.is_some() {
            cli.open_task = task;
        }
    }
    let color = match cli.color.as_deref() {
        None | Some("auto") => ColorChoice::Auto,
        Some("always") => ColorChoice::Always,
        Some("never") => ColorChoice::Never,
        Some(other) => bail!("unknown color: {other} (auto, always or never)"),
    };
    COLOR.store(
        match color {
            ColorChoice::Auto => 0,
            ColorChoice::Always => 1,
            ColorChoice::Never => 2,
        },
        std::sync::atomic::Ordering::Relaxed,
    );
    if cli.quiet && cli.json {
        bail!("--quiet cannot be combined with --json");
    }
    QUIET.store(cli.quiet, std::sync::atomic::Ordering::Relaxed);
    let paint = Paint::new(cli.json, color);
    let Some(command) = cli.command.clone() else {
        return start_gui(&cli);
    };

    match command {
        CliCommand::Add(args) => cmd_add(&cli, args, &paint),
        CliCommand::Paste(args) => cmd_paste(&cli, args, &paint),
        CliCommand::Agenda(args) => cmd_agenda(&cli, args, &paint),
        CliCommand::Calendar(args) => cmd_calendar(&cli, args, &paint),
        CliCommand::Log(args) => cmd_log(&cli, args, &paint),
        CliCommand::Completions(args) => cmd_completions(args, &paint),
        CliCommand::List(args) => cmd_list(&cli, args, &paint),
        CliCommand::Done(args) => cmd_done(&cli, args, &paint),
        CliCommand::Edit(args) => cmd_edit(&cli, args, &paint),
        CliCommand::Remove(args) => cmd_remove(&cli, args, &paint),
        CliCommand::Trash(args) => cmd_trash(&cli, args, &paint),
        CliCommand::Mv(args) => cmd_mv(&cli, args, &paint),
        CliCommand::Convert(args) => cmd_convert(&cli, args, &paint),
        CliCommand::Checklist(args) => cmd_checklist(&cli, args, &paint),
        CliCommand::Routine(args) => cmd_routine(&cli, args, &paint),
        CliCommand::Pomodoro(args) => cmd_pomodoro(&cli, args, &paint),
        CliCommand::Undo(args) => cmd_undo(&cli, args, false, &paint),
        CliCommand::Redo(args) => cmd_undo(&cli, args, true, &paint),
        CliCommand::Tag(args) => cmd_tag(&cli, args, &paint),
        CliCommand::Tags => cmd_tags(&cli, &paint),
        CliCommand::Project(args) => cmd_project(&cli, args, &paint),
        CliCommand::Folder(args) => cmd_folder(&cli, args, &paint),
        CliCommand::Perspective(args) => cmd_perspective(&cli, args, &paint),
        CliCommand::Review(args) => cmd_review(&cli, args, &paint),
        CliCommand::Search(args) => cmd_search(&cli, args, &paint),
        CliCommand::Stats(args) => cmd_stats(&cli, args, &paint),
        CliCommand::Settings(args) => cmd_settings(&cli, args, &paint),
        CliCommand::Export(args) => cmd_export(&cli, args),
        CliCommand::Import(args) => cmd_import(&cli, args, &paint),
        CliCommand::Doctor(args) => cmd_doctor(&cli, args, &paint),
        CliCommand::Where => cmd_where(&cli, &paint),
        CliCommand::InstallCli => cmd_install_cli(&paint),
        CliCommand::UninstallCli => cmd_uninstall_cli(&paint),
        CliCommand::Uninstall(args) => cmd_uninstall(&cli, args, &paint),
        CliCommand::Serve(args) => cmd_serve(&cli, args, &paint),
        CliCommand::Mcp => {
            let paths = DataPaths::discover(cli.data_dir.clone())?;
            crate::mcp::serve(paths)
        }
        CliCommand::Gui => start_gui(&cli),
    }
}

fn cmd_install_cli(paint: &Paint) -> Result<()> {
    match crate::cli_install::install() {
        Ok(installed) => {
            inform!("{} {}", paint.green("Installed"), installed.path.display());
            if !installed.on_path {
                let dir = installed.path.parent().unwrap_or(std::path::Path::new(""));
                #[cfg(windows)]
                {
                    inform!(
                        "{}",
                        paint.green(&format!("Add {} to your user PATH:", dir.display()))
                    );
                    inform!(
                        "  Add it under Settings → System → Environment Variables, then open a new PowerShell."
                    );
                }
                #[cfg(not(windows))]
                {
                    inform!(
                        "{}",
                        paint.green(&format!("Add {} to PATH:", dir.display()))
                    );
                    inform!("  export PATH=\"{}:$PATH\"", dir.display());
                }
            }
            inform!(
                "{}",
                paint.dim("Shell completions: flowlist completions --install")
            );
        }
        Err(error) => runtime!("{error}"),
    }
    Ok(())
}

fn cmd_serve(cli: &Cli, args: ServeArgs, paint: &Paint) -> Result<()> {
    let paths = DataPaths::discover(cli.data_dir.clone()).context("locating the library")?;
    let mobile = crate::serve::load_mobile(&paths.root);
    let port = args.port.unwrap_or(mobile.port);

    if args.install_agent {
        let plist = crate::serve::agent::install(&paths, port)?;
        println!(
            "{} {}",
            paint.green("Installed the mobile server at login:"),
            plist.display()
        );
        println!(
            "{}",
            paint.dim("It starts now and whenever you log in. Settings → Mobile controls it too.")
        );
        return Ok(());
    }
    if args.uninstall_agent {
        let removed = crate::serve::agent::remove()?;
        println!(
            "{}",
            if removed {
                paint.green("Removed the login-time mobile server.")
            } else {
                paint.dim("No login-time mobile server was installed.")
            }
        );
        return Ok(());
    }
    if args.status {
        return print_serve_status(&paths, &paint);
    }

    if crate::serve::running(&paths.root).is_some() {
        bail!(
            "a mobile server is already running for {}",
            paths.root.display()
        );
    }

    let options = crate::serve::parse_options(args.port, args.bind);
    let running = crate::serve::start(&paths, options)?;
    let info = running.info().clone();
    crate::serve::save_mobile(
        &paths.root,
        &crate::serve::MobileFile {
            port: info.port,
            ..crate::serve::load_mobile(&paths.root)
        },
    )?;

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "port": info.port,
                "pairing_code": info.pairing_code,
                "addresses": crate::serve::addresses(),
                "library": paths.root,
            }))?
        );
    } else {
        println!("{}", paint.bold("Flowlist mobile server"));
        println!("  {}", paint.dim(&paths.root.display().to_string()));
        crate::serve::print_addresses(info.port);
        println!();
        println!(
            "  Pairing code {}  {}",
            paint.bold(&info.pairing_code),
            paint.dim("(valid for ten minutes)")
        );
        println!(
            "{}",
            paint
                .dim("Stop with Ctrl-C. Add --install-agent to keep it running after you log out.")
        );
    }
    running.wait();
    Ok(())
}

fn print_serve_status(paths: &DataPaths, paint: &Paint) -> Result<()> {
    let agent = crate::serve::agent::installed();
    let healthy = crate::serve::agent::healthy();
    let running = crate::serve::running(&paths.root);
    if let Some(info) = running {
        let remaining = (info.pairing_expires_at - Utc::now().timestamp()).max(0);
        println!(
            "{} port {} {}",
            paint.green("Running"),
            info.port,
            paint.dim(&format!("(pairing code valid {}m)", remaining / 60))
        );
        println!("  Pairing code {}", paint.bold(&info.pairing_code));
        crate::serve::print_addresses(info.port);
    } else {
        println!("{}", paint.dim("Not running."));
    }
    println!(
        "  Login agent: {}",
        if !agent {
            paint.dim("not installed")
        } else if healthy {
            paint.green("installed")
        } else {
            paint.yellow("installed, but its app is missing — run --install-agent again")
        }
    );
    Ok(())
}

fn cmd_uninstall_cli(paint: &Paint) -> Result<()> {
    let removed =
        crate::cli_install::remove().map_err(|error| runtime_error(anyhow!("{error}")))?;
    if removed.is_empty() {
        inform!("{}", paint.dim("No flowlist command was installed."));
    } else {
        for path in removed {
            inform!("{} {}", paint.green("Removed"), path.display());
        }
    }
    Ok(())
}

fn cmd_uninstall(cli: &Cli, args: UninstallArgs, paint: &Paint) -> Result<()> {
    if !args.keep_data && !args.purge_data {
        bail!("choose --keep-data or --purge-data");
    }
    let root = DataPaths::discover(cli.data_dir.clone())
        .context("locating the library")?
        .root;
    let plan = crate::uninstall::plan(args.purge_data, &root);
    for line in crate::uninstall::describe(&plan) {
        inform!("{line}");
    }
    if args.dry_run {
        return Ok(());
    }
    if !args.yes {
        if !std::io::stdin().is_terminal() {
            bail!("refusing to uninstall without --yes in a non-interactive shell");
        }
        print!("Type 'uninstall' to continue: ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if answer.trim() != "uninstall" {
            bail!("cancelled");
        }
    }
    crate::uninstall::schedule(&plan).map_err(|error| runtime_error(anyhow!("{error}")))?;
    inform!(
        "{}",
        paint.green("Flowlist is closing and the selected files will be removed.")
    );
    Ok(())
}

fn start_gui(cli: &Cli) -> Result<()> {
    #[cfg(feature = "gui")]
    {
        let paths = DataPaths::discover(cli.data_dir.clone())?;
        crate::gui::run(paths, cli.open_task.clone(), cli.open_email.clone())
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = cli;
        bail!(
            "this build was compiled without the GUI feature; use `cargo run` without --no-default-features"
        )
    }
}

fn open_store(cli: &Cli) -> Result<Store> {
    let paths = DataPaths::discover(cli.data_dir.clone()).context("locating the library")?;
    let store = Store::open(paths).context("opening the library")?;
    if let Some(warning) = store.warning() {
        eprintln!("\x1b[33mwarning:\x1b[0m {warning}");
    }
    Ok(store)
}

// ------------------------------------------------------------------ commands

fn cmd_add(cli: &Cli, args: AddArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let mut text = args.text.join(" ");
    if args.stdin {
        if !text.trim().is_empty() {
            bail!("choose a text argument or --stdin, not both");
        }
        if std::io::stdin().is_terminal() {
            bail!("--stdin needs piped text");
        }
        let mut buffer = String::new();
        std::io::stdin().read_to_string(&mut buffer)?;
        text = one_line(&buffer)?;
    } else if text.trim().is_empty() && !std::io::stdin().is_terminal() {
        let mut buffer = String::new();
        std::io::stdin().read_to_string(&mut buffer)?;
        text = one_line(&buffer)?;
    }
    if text.trim().is_empty() {
        bail!("no task text provided");
    }
    let reference = now();
    let mut entry = parse_quick(&text, reference)?;
    if let Some(project) = args.project {
        entry.project_path = Some(project);
    }
    entry.tag_paths.extend(args.tags);
    if let Some(due) = args.due {
        entry.due = Some(parse_stamp(&due, reference)?);
    }
    if let Some(planned) = args.planned {
        entry.planned = Some(parse_stamp(&planned, reference)?);
    }
    if let Some(defer) = args.defer {
        entry.defer = Some(parse_stamp(&defer, reference)?);
    }
    if let Some(estimate) = args.estimate {
        entry.estimate_min = Some(parse_duration(&estimate)?);
    }
    if let Some(repeat) = args.repeat {
        entry.repeat = Some(parse_repeat(&repeat, reference)?);
    }
    if args.flag {
        entry.flagged = true;
    }
    if let Some(note) = args.note {
        if !entry.notes.is_empty() {
            entry.notes.push('\n');
        }
        entry.notes.push_str(&note);
    }
    let settings = store.db().settings.clone();
    if let Some(stamp) = entry.due {
        entry.due = Some(with_default_time(stamp, settings.default_due_time));
    }
    if let Some(stamp) = entry.defer {
        entry.defer = Some(with_default_time(stamp, settings.default_defer_time));
    }

    let mut task = entry.into_new_task();
    if let Some(priority) = &args.priority {
        task.priority = Some(parse_priority(priority)?);
    }
    task.attachments = args
        .attachments
        .iter()
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
        .collect();
    if let Some(parent) = args.parent {
        task.parent = Some(store.db().resolve_task(&parent)?);
    }
    if let Some(alerts) = args.alerts {
        task.alerts = if alerts.eq_ignore_ascii_case("none") {
            Vec::new()
        } else {
            TaskAlert::parse_list(&alerts).map_err(|error| anyhow!(error))?
        };
    }
    for slug in &args.remove_notifications {
        let kind = DefaultNotification::from_slug(slug)
            .ok_or_else(|| anyhow!("Unknown notification type: {slug}"))?;
        task.removed_notifications.insert(kind);
    }
    for value in &args.custom_notifications {
        let stamp = parse_stamp(value, reference)?;
        if !task
            .custom_notifications
            .iter()
            .any(|existing| existing.at == stamp.at)
        {
            task.custom_notifications.push(stamp);
        }
    }
    task.custom_notifications.sort_by_key(|stamp| stamp.at);
    if args.fullscreen {
        task.fullscreen_reminder = true;
    }
    let outcome = store.execute(CoreCommand::CreateTask(task))?;
    let created = outcome
        .created
        .first()
        .cloned()
        .ok_or_else(|| runtime_error(anyhow!("the task was not created")))?;
    let id = store.db().resolve_task(&created)?;

    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&render::task_value(store.db(), &id))?
        );
    } else {
        let task = &store.db().tasks[&id];
        inform!(
            "{} {}  {}",
            paint.green("Added"),
            paint.cyan(task.id.short()),
            paint.bold(&task.title)
        );
    }
    Ok(())
}

/// One task's text from a pipe; a tree there is a `paste`, not an `add`.
fn one_line(text: &str) -> Result<String> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() > 1 {
        bail!("that is an outline; use `flowlist paste` for a tree of tasks");
    }
    Ok(lines
        .first()
        .map(|line| line.trim().to_string())
        .unwrap_or_default())
}

fn cmd_paste(cli: &Cli, args: PasteArgs, paint: &Paint) -> Result<()> {
    let text = match args.file.as_deref() {
        Some(path) if path != std::path::Path::new("-") => std::fs::read_to_string(path)
            .with_context(|| format!("could not read {}", path.display()))?,
        _ => {
            if std::io::stdin().is_terminal() {
                bail!("no outline on stdin; pipe one in or pass --file");
            }
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            buffer
        }
    };
    let items = flowlist_core::outline::parse_outline(&text);
    if items.is_empty() {
        bail!("no tasks in that text");
    }
    if args.dry_run {
        for item in &items {
            println!("{}{}", "  ".repeat(item.depth), item.title);
        }
        return Ok(());
    }

    let mut tasks = flowlist_core::outline::new_tasks(&text);
    let mut store = open_store(cli)?;
    let parent = match &args.parent {
        Some(id) => Some(store.db().resolve_task(id)?),
        None => None,
    };
    for task in &mut tasks {
        if task.parent.is_some() {
            continue;
        }
        task.parent = parent.clone();
        if parent.is_none()
            && let Some(project) = &args.project
        {
            task.project_path = Some(project.clone());
        }
        for tag in &args.tags {
            if !task.tag_paths.contains(tag) {
                task.tag_paths.push(tag.clone());
            }
        }
    }
    let outcome = store.execute(CoreCommand::CreateTasks(tasks))?;
    let added = outcome.created.len();
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "label": outcome.label,
                "created": outcome.created,
                "added": added,
            }))?
        );
    } else {
        let destination = match (&args.project, &parent) {
            (Some(project), _) => format!(" to {project}"),
            (None, None) => " to Inbox".to_string(),
            (None, Some(id)) => format!(
                " under {}",
                store
                    .db()
                    .tasks
                    .get(id)
                    .map(|task| task.title.as_str())
                    .unwrap_or("the parent task")
            ),
        };
        inform!(
            "{}",
            paint.green(&format!(
                "Added {added} {}{destination}",
                if added == 1 { "task" } else { "tasks" }
            ))
        );
    }
    Ok(())
}

fn print_column_help() {
    println!("Columns, painted in the order you list them (task is required):");
    for (name, description) in [
        ("id", "short task id"),
        ("task", "status, indent and title"),
        ("project", "project path"),
        ("tags", "#tag paths"),
        ("due", "due date"),
        ("defer", "defer date"),
        ("planned", "planned date"),
        ("est", "estimate"),
        ("priority", "low, medium or high"),
        ("flag", "! when flagged"),
    ] {
        println!("  {name:<9} {description}");
    }
    println!();
    println!("Presets: default, minimal, all");
    println!("Default: export FLOWLIST_TABLE_COLUMNS=task,due,est");
}

fn cmd_list(cli: &Cli, args: ListArgs, paint: &Paint) -> Result<()> {
    if let Some(spec) = &args.columns
        && matches!(spec.trim().to_lowercase().as_str(), "help" | "columns")
    {
        print_column_help();
        return Ok(());
    }
    let mut store = open_store(cli)?;
    store.refresh()?;
    let at = now();
    let db = store.db();

    if args.review {
        let ids = query::review_projects(db, at);
        if cli.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&render::project_values(db, &ids))?
            );
        } else if ids.is_empty() {
            println!("{}", paint.dim("No projects are due for review."));
        } else {
            println!("{}", paint.bold("Review"));
            for id in &ids {
                let project = &db.projects[id];
                println!(
                    "  {}  {}  {}",
                    paint.cyan(project.id.short()),
                    project.name,
                    paint.dim(&project.next_review.format("%b %-d").to_string())
                );
            }
        }
        return Ok(());
    }

    let groups: Vec<Group> = if args.trash {
        query::view(db, BuiltinPerspective::Trash, at)
    } else if args.today {
        query::view(db, BuiltinPerspective::Today, at)
    } else if args.changed {
        query::view(db, BuiltinPerspective::Changed, at)
    } else if args.fullscreen {
        query::view(db, BuiltinPerspective::Fullscreen, at)
    } else if args.attachments {
        query::view(db, BuiltinPerspective::Attachments, at)
    } else if args.archive {
        query::view(db, BuiltinPerspective::Archive, at)
    } else if args.forecast {
        query::view(db, BuiltinPerspective::Forecast, at)
    } else if args.inbox
        && !args.include_completed
        && !args.completed
        && args.tag.is_empty()
        && args.project.is_none()
        && args.search.is_none()
    {
        query::view(db, BuiltinPerspective::Inbox, at)
    } else if let Some(perspective) = &args.perspective {
        let id = resolve_perspective(db, perspective)?;
        query::custom(db, &db.perspectives[&id], at)
    } else {
        let mut conditions: Vec<Condition> = Vec::new();
        let mut show_completed = args.include_completed;
        if args.inbox {
            conditions.push(Condition::InInbox);
        }
        if args.flagged {
            conditions.push(Condition::Flagged { value: true });
        }
        if args.completed {
            conditions.push(Condition::Status {
                value: TaskStatus::Completed,
            });
            show_completed = true;
        }
        for tag in &args.tag {
            let id = resolve_tag(db, tag)?;
            conditions.push(Condition::Tag {
                id,
                include_children: true,
            });
        }
        if let Some(project) = &args.project {
            let id = db
                .find_project_by_path(project)
                .or_else(|| db.find_project_by_name(project))
                .ok_or_else(|| anyhow!("project not found: {project}"))?;
            conditions.push(Condition::Project { id });
        }
        if let Some(folder) = &args.folder {
            let id = db
                .find_folder_path(folder)
                .ok_or_else(|| anyhow!("folder not found: {folder}"))?;
            conditions.push(Condition::Folder {
                id,
                include_children: true,
            });
        }
        if args.available {
            conditions.push(Condition::Status {
                value: TaskStatus::Available,
            });
        }
        if let Some(due) = &args.due {
            conditions.push(Condition::Due {
                window: parse_due_window(due, at)?,
            });
        }
        if let Some(planned) = &args.planned {
            conditions.push(Condition::Planned {
                window: parse_due_window(planned, at)?,
            });
        }
        if let Some(priority) = &args.priority {
            conditions.push(Condition::Priority {
                value: parse_priority(priority)?,
            });
        }
        let filter = FilterNode::all_conditions(conditions);
        let sort = parse_sort(&args.sort)?;
        let group_by = match &args.group {
            Some(value) => parse_group(value)?,
            None if args.inbox => GroupBy::None,
            None => GroupBy::Project,
        };
        query::run(db, &filter, sort, group_by, show_completed, at)
    };

    let mut groups = groups;
    if let Some(query_text) = &args.search {
        let wanted: std::collections::HashSet<TaskId> =
            search::task_ids(db, query_text, 1000).into_iter().collect();
        groups = groups
            .into_iter()
            .map(|mut group| {
                group.rows.retain(|row| wanted.contains(&row.id));
                group
            })
            .filter(|group| !group.rows.is_empty())
            .collect();
    }
    if let Some(limit) = args.limit {
        let mut remaining = limit;
        groups = groups
            .into_iter()
            .filter_map(|mut group| {
                if remaining == 0 {
                    return None;
                }
                group.rows.truncate(remaining);
                remaining -= group.rows.len();
                (!group.rows.is_empty()).then_some(group)
            })
            .collect();
    }

    if args.ids_only && args.count {
        bail!("choose --ids-only or --count, not both");
    }
    if args.ids_only {
        let ids: Vec<&str> = groups
            .iter()
            .flat_map(|group| group.rows.iter())
            .map(|row| row.id.short())
            .collect();
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&json!(ids))?);
        } else {
            for id in ids {
                println!("{id}");
            }
        }
        return Ok(());
    }
    if args.count {
        let count: usize = groups.iter().map(|group| group.rows.len()).sum();
        if cli.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"count": count}))?
            );
        } else {
            println!("{count}");
        }
        return Ok(());
    }
    let format = list_format(&args)?;
    if cli.json || format == ListFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&render::groups_value(db, &groups))?
        );
        return Ok(());
    }
    if format == ListFormat::Table {
        print_table(db, &groups, at, paint, &requested_columns(&args)?);
        return Ok(());
    }
    if format == ListFormat::Tsv {
        print_tsv(db, &groups, &requested_columns(&args)?);
        return Ok(());
    }

    if !print_text_groups(db, &groups, at, paint) {
        println!("{}", paint.dim("No tasks."));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListFormat {
    Text,
    Table,
    Tsv,
    Json,
}

fn list_format(args: &ListArgs) -> Result<ListFormat> {
    parse_output_format(args.format.as_deref(), args.tidy, args.columns.is_some())
}

/// The shared `--format`/`--tidy`/`--columns` rules.
fn parse_output_format(format: Option<&str>, tidy: bool, columns: bool) -> Result<ListFormat> {
    let requested = if tidy {
        Some("table".to_string())
    } else {
        format.map(|value| value.to_lowercase())
    };
    match requested.as_deref() {
        Some("json") => Ok(ListFormat::Json),
        Some("tsv") => Ok(ListFormat::Tsv),
        Some("text") => {
            if columns {
                bail!("--columns needs a table; use --format table or --format tsv");
            }
            Ok(ListFormat::Text)
        }
        Some("table" | "tidy") => Ok(ListFormat::Table),
        Some(other) => bail!("unknown format: {other} (text, table, tsv or json)"),
        None if columns => Ok(ListFormat::Table),
        None => Ok(ListFormat::Text),
    }
}

/// Terminal width for the table, from COLUMNS or a sensible default.
fn table_width() -> usize {
    if let Ok(value) = std::env::var("COLUMNS")
        && let Ok(columns) = value.parse::<usize>()
        && columns >= 40
    {
        return columns;
    }
    terminal_size::terminal_size()
        .map(|(width, _)| width.0 as usize)
        .filter(|width| *width >= 40)
        .unwrap_or(100)
}

fn display_width(text: &str) -> usize {
    use unicode_width::UnicodeWidthStr as _;
    text.width()
}

/// Cut a cell to a column width, ending in an ellipsis when it must.
fn fit_cell(text: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthChar as _;
    if display_width(text) <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let size = ch.width().unwrap_or(0);
        if used + size + 1 > width {
            break;
        }
        out.push(ch);
        used += size;
    }
    out.push('…');
    out
}

fn pad_cell(text: &str, width: usize) -> String {
    let mut out = text.to_string();
    let used = display_width(text);
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TableColumn {
    Id,
    Task,
    Project,
    Tags,
    Due,
    Defer,
    Planned,
    Estimate,
    Priority,
    Flag,
}

impl TableColumn {
    fn label(self) -> &'static str {
        match self {
            TableColumn::Id => "ID",
            TableColumn::Task => "TASK",
            TableColumn::Project => "PROJECT",
            TableColumn::Tags => "TAGS",
            TableColumn::Due => "DUE",
            TableColumn::Defer => "DEFER",
            TableColumn::Planned => "PLANNED",
            TableColumn::Estimate => "EST",
            TableColumn::Priority => "PRIORITY",
            TableColumn::Flag => "FLAG",
        }
    }

    fn range(self) -> (usize, usize) {
        match self {
            TableColumn::Id => (8, 8),
            TableColumn::Task => (20, 60),
            TableColumn::Project => (8, 26),
            TableColumn::Tags => (6, 30),
            TableColumn::Due | TableColumn::Defer | TableColumn::Planned => (8, 26),
            TableColumn::Estimate => (4, 8),
            TableColumn::Priority => (8, 10),
            TableColumn::Flag => (3, 3),
        }
    }

    fn right(self) -> bool {
        self == TableColumn::Estimate
    }
}

fn parse_columns(spec: &str) -> Result<Vec<TableColumn>> {
    let spec = spec.trim();
    if spec.is_empty() {
        bail!("empty column list");
    }
    match spec.to_lowercase().as_str() {
        "default" => Ok(vec![
            TableColumn::Id,
            TableColumn::Task,
            TableColumn::Due,
            TableColumn::Estimate,
            TableColumn::Priority,
            TableColumn::Tags,
        ]),
        "minimal" => Ok(vec![TableColumn::Task, TableColumn::Due]),
        "all" => Ok(vec![
            TableColumn::Id,
            TableColumn::Task,
            TableColumn::Project,
            TableColumn::Tags,
            TableColumn::Due,
            TableColumn::Defer,
            TableColumn::Planned,
            TableColumn::Estimate,
            TableColumn::Priority,
            TableColumn::Flag,
        ]),
        _ => {
            let mut columns = Vec::new();
            for name in spec.split(',') {
                let column = match name.trim().to_lowercase().as_str() {
                    "id" => TableColumn::Id,
                    "task" | "title" => TableColumn::Task,
                    "project" => TableColumn::Project,
                    "tag" | "tags" => TableColumn::Tags,
                    "due" => TableColumn::Due,
                    "defer" => TableColumn::Defer,
                    "planned" | "plan" => TableColumn::Planned,
                    "est" | "estimate" => TableColumn::Estimate,
                    "priority" => TableColumn::Priority,
                    "flag" | "flagged" => TableColumn::Flag,
                    other => bail!(
                        "unknown column: {other} (id, task, project, tags, due, defer, planned, est, priority, flag)"
                    ),
                };
                if !columns.contains(&column) {
                    columns.push(column);
                }
            }
            Ok(columns)
        }
    }
}

/// The columns for the table or tsv output, from the flag or the environment.
fn requested_columns(args: &ListArgs) -> Result<Vec<TableColumn>> {
    columns_from(args.columns.as_deref())
}

fn columns_from(spec: Option<&str>) -> Result<Vec<TableColumn>> {
    let spec = spec
        .map(str::to_string)
        .or_else(|| std::env::var("FLOWLIST_TABLE_COLUMNS").ok());
    let columns = match spec {
        Some(spec) => parse_columns(&spec)?,
        None => parse_columns("default")?,
    };
    if !columns.contains(&TableColumn::Task) {
        bail!("the table needs a task column; add `task` to --columns");
    }
    Ok(columns)
}

struct TableRow {
    id: String,
    title: String,
    completed: bool,
    project: String,
    tags: String,
    due: String,
    defer: String,
    planned: String,
    estimate: String,
    priority: String,
    flag: String,
}

impl TableRow {
    fn value(&self, column: TableColumn) -> &str {
        match column {
            TableColumn::Id => &self.id,
            TableColumn::Task => &self.title,
            TableColumn::Project => &self.project,
            TableColumn::Tags => &self.tags,
            TableColumn::Due => &self.due,
            TableColumn::Defer => &self.defer,
            TableColumn::Planned => &self.planned,
            TableColumn::Estimate => &self.estimate,
            TableColumn::Priority => &self.priority,
            TableColumn::Flag => &self.flag,
        }
    }
}

fn print_table(
    db: &Db,
    groups: &[Group],
    at: chrono::DateTime<Utc>,
    paint: &Paint,
    columns: &[TableColumn],
) {
    let width = table_width();
    let mut sections: Vec<(String, Vec<TableRow>)> = Vec::new();
    for group in groups {
        let tasks: Vec<TableRow> = group
            .rows
            .iter()
            .filter_map(|row| {
                let task = db.tasks.get(&row.id)?;
                let marker = if task.completed {
                    "✓"
                } else {
                    match row.availability {
                        Availability::Available => "○",
                        Availability::Deferred(_) | Availability::ProjectDeferred(_, _) => "◷",
                        _ => "⊘",
                    }
                };
                Some(TableRow {
                    id: task.id.short().to_string(),
                    title: format!(
                        "{} {}{}{}",
                        marker,
                        "  ".repeat(row.depth as usize),
                        task.title,
                        if task.flagged { " !" } else { "" }
                    ),
                    completed: task.completed,
                    project: row
                        .project
                        .as_ref()
                        .map(|id| db.project_path(id))
                        .unwrap_or_default(),
                    tags: task
                        .tags
                        .iter()
                        .filter_map(|tag| {
                            db.tags
                                .get(tag)
                                .map(|tag| format!("#{}", db.tag_path(&tag.id)))
                        })
                        .collect::<Vec<_>>()
                        .join(" "),
                    due: task.due.map(|due| due.label(at)).unwrap_or_default(),
                    defer: task.defer.map(|stamp| stamp.label(at)).unwrap_or_default(),
                    planned: task
                        .planned
                        .map(|stamp| stamp.label(at))
                        .unwrap_or_default(),
                    estimate: task
                        .estimate_min
                        .map(flowlist_core::time::format_duration)
                        .unwrap_or_default(),
                    priority: task
                        .priority
                        .map(|value| value.label().to_string())
                        .unwrap_or_default(),
                    flag: if task.flagged {
                        "!".to_string()
                    } else {
                        String::new()
                    },
                })
            })
            .collect();
        if !tasks.is_empty() {
            sections.push((group.title.clone(), tasks));
        }
    }
    if sections.is_empty() {
        println!("{}", paint.dim("No tasks."));
        return;
    }
    let all: Vec<&TableRow> = sections.iter().flat_map(|(_, tasks)| tasks).collect();
    let mut widths: Vec<(TableColumn, usize)> = columns
        .iter()
        .map(|column| {
            let (minimum, maximum) = column.range();
            let natural = all
                .iter()
                .map(|task| display_width(task.value(*column)))
                .max()
                .unwrap_or(0);
            (*column, natural.clamp(minimum, maximum))
        })
        .collect();
    let table_width_for = |widths: &[(TableColumn, usize)]| {
        widths.iter().map(|(_, width)| width + 2).sum::<usize>() + widths.len() + 1
    };
    while table_width_for(&widths) > width {
        let overflow = table_width_for(&widths) - width;
        if let Some((_, tags)) = widths
            .iter_mut()
            .find(|(column, _)| *column == TableColumn::Tags)
            && *tags > 12
        {
            *tags = tags.saturating_sub(overflow).max(12);
            continue;
        }
        if let Some((_, task)) = widths
            .iter_mut()
            .find(|(column, _)| *column == TableColumn::Task)
            && *task > 20
        {
            *task = task.saturating_sub(overflow).max(20);
            continue;
        }
        if widths.len() > 1 {
            widths.pop();
            continue;
        }
        break;
    }
    let column_widths: Vec<usize> = widths.iter().map(|(_, width)| *width).collect();
    let total = table_width_for(&widths);
    let bar = |value: &str| {
        if paint.is_enabled() {
            paint.dim(value)
        } else {
            value.to_string()
        }
    };
    let border =
        |left: &str, mid: &str, right: &str| grid_border(&column_widths, left, mid, right, &bar);
    let header: Vec<String> = widths
        .iter()
        .map(|(column, width)| {
            let text = if column.right() {
                format!("{:>width$}", column.label(), width = *width)
            } else {
                pad_cell(column.label(), *width)
            };
            paint.bold(&text)
        })
        .collect();
    println!("{}", border("┌", "┬", "┐"));
    println!("{}", table_row(&header, &column_widths, &bar));
    for (title, tasks) in sections.into_iter() {
        println!("{}", border("├", "┴", "┤"));
        let inner = total - 4;
        let mut heading = fit_cell(&format!("{} · {}", title, tasks.len()), inner);
        if display_width(&heading) < inner {
            heading.push_str(&" ".repeat(inner - display_width(&heading)));
        }
        let mut line = String::new();
        line.push_str(&bar("│"));
        line.push(' ');
        line.push_str(&paint.bold(&heading));
        line.push(' ');
        line.push_str(&bar("│"));
        println!("{}", line);
        println!("{}", border("├", "┬", "┤"));
        for task in tasks {
            let mut cells = Vec::with_capacity(widths.len());
            for (column, width) in &widths {
                let fitted = fit_cell(task.value(*column), *width);
                let text = if column.right() {
                    format!("{fitted:>width$}", width = *width)
                } else {
                    pad_cell(&fitted, *width)
                };
                cells.push(if *column == TableColumn::Task && task.completed {
                    paint.dim(&text)
                } else {
                    text
                });
            }
            println!("{}", table_row(&cells, &column_widths, &bar));
        }
    }
    println!("{}", border("└", "┴", "┘"));
}

fn grid_border(
    widths: &[usize],
    left: &str,
    mid: &str,
    right: &str,
    bar: &dyn Fn(&str) -> String,
) -> String {
    let mut line = String::new();
    line.push_str(left);
    for (index, width) in widths.iter().enumerate() {
        line.push_str(&"─".repeat(width + 2));
        if index + 1 < widths.len() {
            line.push_str(mid);
        }
    }
    line.push_str(right);
    bar(&line)
}

fn table_row(cells: &[String], widths: &[usize], bar: &dyn Fn(&str) -> String) -> String {
    let mut line = String::new();
    for (index, cell) in cells.iter().enumerate() {
        let width = widths.get(index).copied().unwrap_or(0);
        line.push_str(&bar("│"));
        line.push(' ');
        line.push_str(cell);
        let used = display_width(&strip_ansi(cell));
        if used < width {
            line.push_str(&" ".repeat(width - used));
        }
        line.push(' ');
    }
    line.push_str(&bar("│"));
    line
}

/// Display width of a cell that may carry colour escapes.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            for next in chars.by_ref() {
                if next == 'm' {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn print_tsv(db: &Db, groups: &[Group], columns: &[TableColumn]) {
    let labels: Vec<&str> = columns.iter().map(|column| column.label()).collect();
    println!("{}", labels.join("\t"));
    for group in groups {
        if group.rows.is_empty() {
            continue;
        }
        println!("## {} · {}", group.title, group.rows.len());
        for row in &group.rows {
            let Some(task) = db.tasks.get(&row.id) else {
                continue;
            };
            let at = now();
            let values: Vec<String> = columns
                .iter()
                .map(|column| match column {
                    TableColumn::Id => task.id.short().to_string(),
                    TableColumn::Task => format!(
                        "{}{}{}",
                        "  ".repeat(row.depth as usize),
                        task.title,
                        if task.flagged { " !" } else { "" }
                    ),
                    TableColumn::Project => row
                        .project
                        .as_ref()
                        .map(|id| db.project_path(id))
                        .unwrap_or_default(),
                    TableColumn::Tags => task
                        .tags
                        .iter()
                        .filter_map(|tag| {
                            db.tags
                                .get(tag)
                                .map(|tag| format!("#{}", db.tag_path(&tag.id)))
                        })
                        .collect::<Vec<_>>()
                        .join(" "),
                    TableColumn::Due => task.due.map(|due| due.label(at)).unwrap_or_default(),
                    TableColumn::Defer => {
                        task.defer.map(|stamp| stamp.label(at)).unwrap_or_default()
                    }
                    TableColumn::Planned => task
                        .planned
                        .map(|stamp| stamp.label(at))
                        .unwrap_or_default(),
                    TableColumn::Estimate => task
                        .estimate_min
                        .map(flowlist_core::time::format_duration)
                        .unwrap_or_default(),
                    TableColumn::Priority => task
                        .priority
                        .map(|value| value.label().to_string())
                        .unwrap_or_default(),
                    TableColumn::Flag => {
                        if task.flagged {
                            "!".to_string()
                        } else {
                            String::new()
                        }
                    }
                })
                .collect();
            println!("{}", values.join("\t"));
        }
    }
}

/// Group headings with their counts; one blank line between groups.
fn print_text_groups(db: &Db, groups: &[Group], at: chrono::DateTime<Utc>, paint: &Paint) -> bool {
    let mut printed = false;
    for group in groups {
        if group.rows.is_empty() {
            continue;
        }
        if printed {
            println!();
        }
        printed = true;
        println!(
            "{}",
            paint.bold(&format!("{} · {}", group.title, group.rows.len()))
        );
        for row in &group.rows {
            if let Some(task) = db.tasks.get(&row.id) {
                println!("{}", format_task_line(db, task, row, at, paint));
            }
        }
    }
    printed
}

fn format_task_line(
    db: &Db,
    task: &flowlist_core::model::Task,
    row: &flowlist_core::query::TaskRow,
    at: chrono::DateTime<Utc>,
    paint: &Paint,
) -> String {
    let marker = if task.completed {
        paint.green("✓")
    } else {
        match row.availability {
            Availability::Available => paint.green("○"),
            Availability::Deferred(_) | Availability::ProjectDeferred(_, _) => paint.yellow("◷"),
            _ => paint.dim("⊘"),
        }
    };
    let mut line = format!(
        "{}{} {}",
        "  ".repeat(row.depth as usize),
        marker,
        if task.completed {
            paint.dim(&task.title)
        } else {
            task.title.clone()
        }
    );
    if task.flagged {
        line.push_str(&format!(" {}", paint.yellow("!")));
    }
    if let Some(priority) = task.priority {
        line.push_str(&format!(
            " {}",
            paint.cyan(&format!("[{}]", priority.label()))
        ));
    }
    if let Some(due) = task.due {
        let text = format!("due {}", due.label(at));
        line.push_str(&format!("  {}", paint.yellow(&text)));
    }
    if let Some(defer) = task.defer {
        line.push_str(&format!(
            "  {}",
            paint.dim(&format!("defer {}", defer.label(at)))
        ));
    }
    if let Some(planned) = task.planned {
        line.push_str(&format!(
            "  {}",
            paint.dim(&format!("plan {}", planned.label(at)))
        ));
    }
    if let Some(estimate) = task.estimate_min {
        line.push_str(&format!(
            "  {}",
            paint.dim(&format!(
                "{}",
                flowlist_core::time::format_duration(estimate)
            ))
        ));
    }
    let (checklist_done, checklist_total) = task.checklist_progress();
    if checklist_total > 0 {
        line.push_str(&format!(
            "  {}",
            paint.dim(&format!("☑ {checklist_done}/{checklist_total}"))
        ));
    }
    for tag in &task.tags {
        if let Some(tag) = db.tags.get(tag) {
            line.push_str(&format!(
                "  {}",
                paint.cyan(&format!("#{}", db.tag_path(&tag.id)))
            ));
        }
    }
    line.push_str(&format!("  {}", paint.dim(task.id.short())));
    line
}

fn cmd_done(cli: &Cli, args: DoneArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let ids = resolve_tasks(store.db(), &args.ids)?;
    let completed = !args.undo;
    let outcome = store.execute(CoreCommand::CompleteTasks { ids, completed })?;
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "label": outcome.label,
                "created": outcome.created,
                "affected": outcome.affected,
            }))?
        );
    } else if let Some(message) = outcome.message {
        inform!("{}", paint.green(&message),);
    } else {
        inform!(
            "{} {}",
            paint.green(if completed { "Completed" } else { "Reopened" }),
            outcome.label
        );
    }
    Ok(())
}

fn cmd_convert(cli: &Cli, args: ConvertArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let id = store.db().resolve_task(&args.id)?;
    let folder = match &args.folder {
        Some(path) => Some(ensure_folder(&mut store, path)?),
        None => None,
    };
    let outcome = store.execute(CoreCommand::ConvertTaskToProject {
        id: id.clone(),
        folder,
    })?;
    let created = outcome.created.first().cloned().unwrap_or_default();
    let project = store.db().resolve_project(&created)?;
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&render::project_value(store.db(), &project))?
        );
    } else if let Some(message) = outcome.message {
        inform!(
            "{} {}  {}",
            paint.green(&message),
            paint.cyan(project.short()),
            store.db().project_path(&project)
        );
    } else {
        inform!(
            "{} {}  {}",
            paint.green("Converted to project"),
            paint.cyan(project.short()),
            store.db().project_path(&project)
        );
    }
    Ok(())
}

fn cmd_edit(cli: &Cli, args: EditArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let reference = now();
    let id = store.db().resolve_task(&args.id)?;
    if args.project.is_some() && args.parent.is_some() {
        bail!("choose either --project or --parent, not both");
    }
    if args.fullscreen && args.no_fullscreen {
        bail!("--fullscreen and --no-fullscreen cannot be used together");
    }
    let mut patch = TaskPatch::default();
    if let Some(title) = args.title {
        patch.title = Some(title);
    }
    if let Some(notes) = args.notes {
        patch.notes = Some(notes);
    }
    patch.due = optional_stamp(&args.due, reference)?;
    patch.defer = optional_stamp(&args.defer, reference)?;
    patch.planned = optional_stamp(&args.planned, reference)?;
    if let Some(estimate) = &args.estimate {
        patch.estimate_min = if estimate.eq_ignore_ascii_case("none") {
            Some(None)
        } else {
            Some(Some(parse_duration(estimate)?))
        };
    }
    if args.flag {
        patch.flagged = Some(true);
    }
    if args.unflag {
        patch.flagged = Some(false);
    }
    if let Some(priority) = &args.priority {
        patch.priority = if priority.eq_ignore_ascii_case("none") {
            Some(None)
        } else {
            Some(Some(parse_priority(priority)?))
        };
    }
    if let Some(alerts) = &args.alerts {
        patch.alerts = Some(if alerts.eq_ignore_ascii_case("none") {
            Vec::new()
        } else {
            TaskAlert::parse_list(alerts).map_err(|error| anyhow!(error))?
        });
    }
    if !args.remove_notifications.is_empty() || !args.restore_notifications.is_empty() {
        let mut removed = store
            .db()
            .tasks
            .get(&id)
            .map(|task| task.removed_notifications.clone())
            .unwrap_or_default();
        for slug in &args.remove_notifications {
            let kind = DefaultNotification::from_slug(slug)
                .ok_or_else(|| anyhow!("Unknown notification type: {slug}"))?;
            removed.insert(kind);
        }
        for slug in &args.restore_notifications {
            let kind = DefaultNotification::from_slug(slug)
                .ok_or_else(|| anyhow!("Unknown notification type: {slug}"))?;
            removed.remove(&kind);
        }
        patch.removed_notifications = Some(removed);
    }
    if args.clear_custom_notifications || !args.custom_notifications.is_empty() {
        let mut custom = if args.clear_custom_notifications {
            Vec::new()
        } else {
            store
                .db()
                .tasks
                .get(&id)
                .map(|task| task.custom_notifications.clone())
                .unwrap_or_default()
        };
        for value in &args.custom_notifications {
            let stamp = parse_stamp(value, reference)?;
            if !custom.iter().any(|existing| existing.at == stamp.at) {
                custom.push(stamp);
            }
        }
        custom.sort_by_key(|stamp| stamp.at);
        patch.custom_notifications = Some(custom);
    }
    if args.clear_attachments {
        patch.attachments = Some(Vec::new());
    } else if !args.attachments.is_empty() {
        let mut attachments = store
            .db()
            .tasks
            .get(&id)
            .map(|task| task.attachments.clone())
            .unwrap_or_default();
        for path in &args.attachments {
            let path = path.trim().to_string();
            if !path.is_empty() && !attachments.contains(&path) {
                attachments.push(path);
            }
        }
        patch.attachments = Some(attachments);
    }
    if let Some(repeat) = &args.repeat {
        patch.repeat = if repeat.eq_ignore_ascii_case("none") {
            Some(None)
        } else {
            Some(Some(parse_repeat(repeat, reference)?))
        };
    }
    if let Some(project) = &args.project {
        patch.project = if project.eq_ignore_ascii_case("inbox") {
            Some(None)
        } else {
            Some(Some(
                store
                    .db()
                    .find_project_by_path(project)
                    .or_else(|| store.db().find_project_by_name(project))
                    .ok_or_else(|| anyhow!("project not found: {project}"))?,
            ))
        };
    }
    if let Some(parent) = &args.parent {
        patch.parent = if parent.eq_ignore_ascii_case("none") {
            Some(None)
        } else {
            Some(Some(store.db().resolve_task(parent)?))
        };
    }
    if args.sequential {
        patch.sequential = Some(true);
    }
    if args.fullscreen {
        patch.fullscreen_reminder = Some(true);
    } else if args.no_fullscreen {
        patch.fullscreen_reminder = Some(false);
    }
    store.execute(CoreCommand::UpdateTask {
        id: id.clone(),
        patch,
    })?;
    if let Some(mode) = &args.step_mode {
        let (sequential, one_off) = match mode.to_lowercase().as_str() {
            "parallel" => (false, false),
            "sequential" => (true, false),
            "one_off" | "one-off" | "checklist" => (false, true),
            other => bail!("unknown step mode: {other}"),
        };
        store.execute(CoreCommand::SetTaskStepMode {
            id: id.clone(),
            sequential,
            steps_one_off: one_off,
        })?;
    }
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&render::task_value(store.db(), &id))?
        );
    } else {
        inform!("{} {}", paint.green("Updated"), paint.cyan(id.short()));
    }
    Ok(())
}

fn cmd_remove(cli: &Cli, args: RemoveArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let ids = resolve_tasks(store.db(), &args.ids)?;
    let count = ids.len();
    let outcome = if args.series {
        store.execute(CoreCommand::DeleteTaskSeries { ids })?
    } else {
        store.execute(CoreCommand::DeleteTasks { ids })?
    };
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&json!({"deleted": count, "series": args.series}))?
        );
    } else if let Some(message) = outcome.message {
        inform!("{}", paint.red(&message));
    } else {
        inform!("{} {} to Trash", paint.red("Moved"), count);
    }
    Ok(())
}

fn cmd_trash(cli: &Cli, args: TrashArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let mut acted = false;
    if !args.restore.is_empty() {
        let ids = resolve_tasks(store.db(), &args.restore)?;
        let outcome = store.execute(CoreCommand::RestoreTasks { ids })?;
        if !cli.json {
            inform!(
                "{}",
                paint.green(&outcome.message.unwrap_or_else(|| "Restored".to_string()))
            );
        }
        acted = true;
    }
    if !args.delete.is_empty() {
        let ids = resolve_tasks(store.db(), &args.delete)?;
        let outcome = store.execute(CoreCommand::PurgeTasks { ids })?;
        if !cli.json {
            inform!(
                "{}",
                paint.red(&outcome.message.unwrap_or_else(|| "Deleted".to_string()))
            );
        }
        acted = true;
    }
    if args.empty {
        let outcome = store.execute(CoreCommand::PurgeExpiredTrash { before: now() })?;
        if !cli.json {
            inform!(
                "{}",
                paint.red(
                    &outcome
                        .message
                        .unwrap_or_else(|| "Emptied Trash".to_string())
                )
            );
        }
        acted = true;
    }
    if acted {
        if cli.json {
            inform!("{}", serde_json::to_string_pretty(&json!({"ok": true}))?);
        }
        return Ok(());
    }

    store.refresh()?;
    let db = store.db();
    let at = now();
    let groups = query::view(db, BuiltinPerspective::Trash, at);
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&render::groups_value(db, &groups))?
        );
        return Ok(());
    }
    let mut printed = false;
    for group in &groups {
        for row in &group.rows {
            if let Some(task) = db.tasks.get(&row.id) {
                printed = true;
                inform!("{}", format_task_line(db, task, row, at, paint));
            }
        }
    }
    if !printed {
        inform!("{}", paint.dim("Trash is empty."));
    } else {
        inform!(
            "{}",
            paint.dim("restore with `flowlist trash --restore ID` · empty with `--empty`")
        );
    }
    Ok(())
}

fn cmd_mv(cli: &Cli, args: MvArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let ids = resolve_tasks(store.db(), &args.ids)?;
    let targets = [args.project.is_some(), args.parent.is_some(), args.inbox]
        .into_iter()
        .filter(|value| *value)
        .count();
    if targets != 1 {
        bail!("choose exactly one destination: --project, --parent or --inbox");
    }
    let position = match (&args.before, &args.after, args.start) {
        (Some(before), None, false) => Position::Before(store.db().resolve_task(before)?),
        (None, Some(after), false) => Position::After(store.db().resolve_task(after)?),
        (None, None, true) => Position::Start,
        (None, None, false) => Position::End,
        _ => bail!("choose at most one of --before, --after or --start"),
    };
    let placement = if let Some(project) = &args.project {
        let project = store
            .db()
            .find_project_by_path(project)
            .or_else(|| store.db().find_project_by_name(project))
            .ok_or_else(|| anyhow!("project not found: {project}"))?;
        TaskPlacement::Project { project, position }
    } else if let Some(parent) = &args.parent {
        TaskPlacement::Parent {
            parent: store.db().resolve_task(parent)?,
            position,
        }
    } else {
        TaskPlacement::Inbox(position)
    };
    let outcome = store.execute(CoreCommand::MoveTasks { ids, placement })?;
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&json!({"moved": args.ids.len()}))?
        );
    } else if let Some(message) = outcome.message {
        inform!("{}", paint.green(&message));
    } else {
        inform!("{} {} tasks", paint.green("Moved"), args.ids.len());
    }
    Ok(())
}

fn cmd_checklist(cli: &Cli, args: ChecklistArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    match args.command {
        ChecklistCommand::List { task, hide_done } => {
            store.refresh()?;
            let db = store.db();
            let task_id = db.resolve_task(&task)?;
            let task = db.tasks.get(&task_id).expect("resolved task");
            if cli.json {
                let items: Vec<serde_json::Value> = task
                    .checklist
                    .iter()
                    .filter(|item| !hide_done || !item.completed)
                    .map(|item| {
                        json!({
                            "id": item.id.to_string(),
                            "short_id": item.id.short(),
                            "title": item.title,
                            "completed": item.completed,
                        })
                    })
                    .collect();
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "task": render::task_value(db, &task_id),
                        "items": items,
                    }))?
                );
            } else {
                let (done, total) = task.checklist_progress();
                inform!(
                    "{}  {}  {}",
                    paint.cyan(task.id.short()),
                    paint.bold(&task.title),
                    paint.dim(&format!("{done}/{total}"))
                );
                for (index, item) in task.checklist.iter().enumerate() {
                    if hide_done && item.completed {
                        continue;
                    }
                    inform!(
                        "  {} {}  {}  {}",
                        paint.dim(&index.to_string()),
                        if item.completed {
                            paint.green("✓")
                        } else {
                            paint.dim("○")
                        },
                        if item.completed {
                            paint.dim(&item.title)
                        } else {
                            item.title.clone()
                        },
                        paint.dim(item.id.short())
                    );
                }
                if task.checklist.is_empty() {
                    inform!("  {}", paint.dim("No checklist items."));
                }
            }
        }
        ChecklistCommand::Add {
            task,
            title,
            before,
        } => {
            let task_id = store.db().resolve_task(&task)?;
            let title = title.join(" ");
            let outcome = store.execute(CoreCommand::AddChecklistItem {
                task: task_id.clone(),
                title: title.trim().to_string(),
                position: before,
            })?;
            let created = outcome.created.first().cloned().unwrap_or_default();
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::task_value(store.db(), &task_id))?
                );
            } else {
                let short = created
                    .get(created.len().saturating_sub(8)..)
                    .unwrap_or(&created);
                inform!(
                    "{} {}",
                    paint.green("Added checklist item"),
                    paint.cyan(short)
                );
            }
        }
        ChecklistCommand::Set {
            task,
            item,
            title,
            done,
            undone,
        } => {
            if done && undone {
                bail!("choose at most one of --done or --undone");
            }
            let (task_id, item_id) = resolve_checklist(store.db(), &task, &item)?;
            let title = title
                .map(|value| value.trim().to_string())
                .or_else(|| {
                    store
                        .db()
                        .tasks
                        .get(&task_id)
                        .and_then(|task| task.checklist_item(&item_id))
                        .map(|item| item.title.clone())
                })
                .unwrap_or_default();
            store.execute(CoreCommand::UpdateChecklistItem {
                task: task_id.clone(),
                item: item_id.clone(),
                title,
                completed: if done {
                    Some(true)
                } else if undone {
                    Some(false)
                } else {
                    None
                },
            })?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::task_value(store.db(), &task_id))?
                );
            } else {
                inform!(
                    "{} {}",
                    paint.green("Updated checklist item"),
                    paint.cyan(item_id.short())
                );
            }
        }
        ChecklistCommand::Move { task, item, to } => {
            let (task_id, item_id) = resolve_checklist(store.db(), &task, &item)?;
            store.execute(CoreCommand::MoveChecklistItem {
                task: task_id.clone(),
                item: item_id.clone(),
                to,
            })?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::task_value(store.db(), &task_id))?
                );
            } else {
                inform!(
                    "{} {} → {}",
                    paint.green("Moved checklist item"),
                    paint.cyan(item_id.short()),
                    to
                );
            }
        }
        ChecklistCommand::Remove { task, item } => {
            let (task_id, item_id) = resolve_checklist(store.db(), &task, &item)?;
            store.execute(CoreCommand::DeleteChecklistItem {
                task: task_id.clone(),
                item: item_id.clone(),
            })?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::task_value(store.db(), &task_id))?
                );
            } else {
                inform!(
                    "{} {}",
                    paint.red("Deleted checklist item"),
                    paint.cyan(item_id.short())
                );
            }
        }
    }
    Ok(())
}

fn resolve_checklist(db: &Db, task_spec: &str, item_spec: &str) -> Result<(TaskId, ChecklistId)> {
    let task_id = db.resolve_task(task_spec)?;
    let task = db
        .tasks
        .get(&task_id)
        .ok_or_else(|| anyhow!("task not found: {task_spec}"))?;
    let matches: Vec<&ChecklistId> = task
        .checklist
        .iter()
        .filter(|item| item.id.matches_spec(item_spec))
        .map(|item| &item.id)
        .collect();
    match matches.as_slice() {
        [] => bail!("checklist item not found: {item_spec}"),
        [item] => Ok((task_id, (*item).clone())),
        _ => bail!("checklist item id is ambiguous: {item_spec}"),
    }
}

fn cmd_completions(args: CompletionsArgs, paint: &Paint) -> Result<()> {
    match (args.install, args.shell) {
        (false, Some(shell)) => {
            clap_complete::generate(
                shell,
                &mut Cli::command(),
                "flowlist",
                &mut std::io::stdout(),
            );
            Ok(())
        }
        (true, Some(shell)) => install_completions(shell, paint),
        (true, None) => install_completions(detected_shell()?, paint),
        (false, None) => {
            bail!("pass a shell, or --install to detect it (bash, elvish, fish, powershell, zsh)")
        }
    }
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

fn config_home() -> Result<PathBuf> {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(home_dir()?.join(".config")),
    }
}

fn data_home() -> Result<PathBuf> {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(home_dir()?.join(".local").join("share")),
    }
}

fn detected_shell() -> Result<clap_complete::Shell> {
    use clap_complete::Shell;
    let shell = std::env::var("SHELL").unwrap_or_default();
    let name = std::path::Path::new(&shell)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    #[cfg(windows)]
    if name.is_empty() && std::env::var_os("PSModulePath").is_some() {
        return Ok(Shell::PowerShell);
    }
    match name {
        "bash" => Ok(Shell::Bash),
        "elvish" => Ok(Shell::Elvish),
        "fish" => Ok(Shell::Fish),
        "pwsh" | "powershell" => Ok(Shell::PowerShell),
        "zsh" => Ok(Shell::Zsh),
        _ => {
            bail!("could not tell your shell from $SHELL; try `flowlist completions zsh --install`")
        }
    }
}

fn install_completions(shell: clap_complete::Shell, paint: &Paint) -> Result<()> {
    use clap_complete::Shell;
    if shell == Shell::PowerShell {
        #[cfg(windows)]
        {
            return install_powershell_completions(paint);
        }
        #[cfg(not(windows))]
        {
            bail!(
                "PowerShell has no per-command completion file; add it to your profile with: flowlist completions powershell >> $PROFILE"
            );
        }
    }
    let path = match shell {
        Shell::Fish => config_home()?
            .join("fish")
            .join("completions")
            .join("flowlist.fish"),
        Shell::Bash => data_home()?
            .join("bash-completion")
            .join("completions")
            .join("flowlist"),
        Shell::Zsh => home_dir()?.join(".zfunc").join("_flowlist"),
        Shell::Elvish => config_home()?
            .join("elvish")
            .join("lib")
            .join("flowlist.elv"),
        _ => unreachable!("handled above"),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "flowlist", &mut script);
    std::fs::write(&path, script).with_context(|| format!("could not write {}", path.display()))?;
    inform!("{} {}", paint.green("Wrote"), path.display());
    match shell {
        Shell::Fish => inform!("{}", paint.dim("Open a new shell to use it.")),
        Shell::Bash => inform!(
            "{}",
            paint.dim("Open a new shell; bash-completion reads this folder automatically.")
        ),
        Shell::Zsh => {
            inform!(
                "{}",
                paint.dim("If completions do not appear, add this to ~/.zshrc and restart zsh:")
            );
            inform!("  fpath=(~/.zfunc $fpath)");
        }
        Shell::Elvish => {
            inform!(
                "{}",
                paint.dim("Add this to ~/.config/elvish/rc.elv and restart elvish:")
            );
            inform!("  use flowlist");
        }
        _ => {}
    }
    Ok(())
}

/// PowerShell profiles are dot-sourced files, not a per-command completion
/// folder. Keep the generated script in LocalAppData and add one line to the
/// profile so updates only rewrite the script.
#[cfg(windows)]
fn install_powershell_completions(paint: &Paint) -> Result<()> {
    let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    let script = PathBuf::from(local)
        .join("Flowlist")
        .join("completions")
        .join("flowlist.ps1");
    if let Some(parent) = script.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let mut completions = Vec::new();
    clap_complete::generate(
        clap_complete::Shell::PowerShell,
        &mut Cli::command(),
        "flowlist",
        &mut completions,
    );
    std::fs::write(&script, completions)
        .with_context(|| format!("could not write {}", script.display()))?;

    let profile = powershell_profile()?;
    if let Some(parent) = profile.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let line = r#". "$env:LOCALAPPDATA\Flowlist\completions\flowlist.ps1""#;
    let existing = std::fs::read_to_string(&profile).unwrap_or_default();
    if !existing.lines().any(|entry| entry.trim() == line) {
        let mut text = existing;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("\n# Flowlist completions\n");
        text.push_str(line);
        text.push('\n');
        std::fs::write(&profile, text)
            .with_context(|| format!("could not write {}", profile.display()))?;
    }
    inform!("{} {}", paint.green("Wrote"), script.display());
    inform!(
        "{}",
        paint.dim(&format!(
            "Added it to {}; open a new PowerShell.",
            profile.display()
        ))
    );
    Ok(())
}

#[cfg(windows)]
fn powershell_profile() -> Result<PathBuf> {
    let home = std::env::var_os("USERPROFILE").context("USERPROFILE is not set")?;
    let documents = PathBuf::from(home).join("Documents");
    let modern = documents.join("PowerShell");
    let legacy = documents.join("WindowsPowerShell");
    let directory = if modern.exists() {
        modern
    } else if legacy.exists() {
        legacy
    } else {
        modern
    };
    Ok(directory.join("Microsoft.PowerShell_profile.ps1"))
}

fn agenda_groups(db: &Db, at: chrono::DateTime<Utc>, available: bool) -> Vec<Group> {
    let rows = |condition: Condition, sort: SortBy| {
        let mut conditions = vec![condition];
        if available {
            conditions.push(Condition::Status {
                value: TaskStatus::Available,
            });
        }
        let filter = FilterNode::all_conditions(conditions);
        query::run(db, &filter, sort, GroupBy::None, false, at)
            .into_iter()
            .next()
            .map(|group| group.rows)
            .unwrap_or_default()
    };

    let overdue = rows(
        Condition::Due {
            window: DueWindow::Overdue,
        },
        SortBy::Due,
    );
    let due_today = rows(
        Condition::Due {
            window: DueWindow::Today,
        },
        SortBy::Due,
    );
    let shown: std::collections::HashSet<&TaskId> = overdue
        .iter()
        .chain(due_today.iter())
        .map(|row| &row.id)
        .collect();
    let planned_today: Vec<_> = rows(
        Condition::Planned {
            window: DueWindow::Today,
        },
        SortBy::Planned,
    )
    .into_iter()
    .filter(|row| !shown.contains(&row.id))
    .collect();

    let mut groups = Vec::new();
    for (key, title, position, rows) in [
        ("agenda:overdue", "Overdue", 0, overdue),
        ("agenda:today", "Due today", 1, due_today),
        ("agenda:planned", "Planned today", 2, planned_today),
    ] {
        if rows.is_empty() {
            continue;
        }
        groups.push(Group {
            projects: Vec::new(),
            key: key.to_string(),
            title: title.to_string(),
            position,
            rows,
        });
    }
    groups
}

fn cmd_agenda(cli: &Cli, args: AgendaArgs, paint: &Paint) -> Result<()> {
    if let Some(spec) = &args.columns
        && matches!(spec.trim().to_lowercase().as_str(), "help" | "columns")
    {
        print_column_help();
        return Ok(());
    }
    let mut store = open_store(cli)?;
    store.refresh()?;
    let db = store.db();
    let at = now();
    let mut groups = agenda_groups(db, at, args.available);
    if args.hide_overdue {
        groups.retain(|group| group.key != "agenda:overdue");
    }
    if let Some(limit) = args.limit {
        let mut remaining = limit;
        groups = groups
            .into_iter()
            .filter_map(|mut group| {
                if remaining == 0 {
                    return None;
                }
                group.rows.truncate(remaining);
                remaining -= group.rows.len();
                (!group.rows.is_empty()).then_some(group)
            })
            .collect();
    }
    let total: usize = groups.iter().map(|group| group.rows.len()).sum();

    let format = parse_output_format(args.format.as_deref(), args.tidy, args.columns.is_some())?;
    if cli.json || format == ListFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&render::groups_value(db, &groups))?
        );
        return Ok(());
    }
    if format == ListFormat::Table {
        print_table(
            db,
            &groups,
            at,
            paint,
            &columns_from(args.columns.as_deref())?,
        );
        return Ok(());
    }
    if format == ListFormat::Tsv {
        print_tsv(db, &groups, &columns_from(args.columns.as_deref())?);
        return Ok(());
    }

    if !print_text_groups(db, &groups, at, paint) {
        println!("{}", paint.dim("Nothing on the agenda."));
        return Ok(());
    }
    println!();
    println!(
        "{}",
        paint.dim(&format!(
            "{} {}",
            total,
            if total == 1 { "task" } else { "tasks" }
        ))
    );
    Ok(())
}

enum LogRow<'a> {
    Entry(usize, &'a persist::HistoryEntry),
    Gap,
}

fn cmd_log(cli: &Cli, args: LogArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    store.refresh()?;
    let history = store.history();
    let total = history.entries.len();
    let cursor = history.cursor;
    let take = if args.limit == 0 {
        total
    } else {
        args.limit.min(total)
    };
    let start = total.saturating_sub(take);
    let mut rows: Vec<LogRow> = (start..total)
        .rev()
        .map(|index| LogRow::Entry(index, &history.entries[index]))
        .collect();
    if cursor < start {
        rows.push(LogRow::Gap);
        rows.push(LogRow::Entry(cursor, &history.entries[cursor]));
    }

    let label_of = |entry: &persist::HistoryEntry| store.history_label(&entry.label);
    let revision_of = |entry: &persist::HistoryEntry| {
        if entry.revision == 0 {
            "-".to_string()
        } else {
            format!("#{}", entry.revision)
        }
    };
    let time_of = |entry: &persist::HistoryEntry| {
        entry
            .at
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    };

    if cli.json {
        let entries: Vec<serde_json::Value> = rows
            .iter()
            .filter_map(|row| match row {
                LogRow::Entry(index, entry) => Some(json!({
                    "revision": entry.revision,
                    "at": entry.at,
                    "label": label_of(entry),
                    "current": *index == cursor,
                    "redo": *index > cursor,
                })),
                LogRow::Gap => None,
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "revision": store.revision(),
                "cursor": cursor,
                "undo": store.undo_label(),
                "redo": store.redo_label(),
                "entries": entries,
            }))?
        );
        return Ok(());
    }

    let width = rows
        .iter()
        .filter_map(|row| match row {
            LogRow::Entry(_, entry) => Some(revision_of(entry).len()),
            LogRow::Gap => None,
        })
        .max()
        .unwrap_or(1);
    for row in rows {
        match row {
            LogRow::Gap => println!("  {}  {}", " ".repeat(width), paint.dim("…")),
            LogRow::Entry(index, entry) => {
                let marker = if index == cursor { "→" } else { " " };
                let suffix = if index > cursor { "  (redo)" } else { "" };
                let text = format!(
                    "{marker} {:>width$}  {}  {}{suffix}",
                    revision_of(entry),
                    time_of(entry),
                    label_of(entry),
                    width = width
                );
                if index == cursor {
                    println!("{}", paint.bold(&text));
                } else if index > cursor {
                    println!("{}", paint.dim(&text));
                } else {
                    println!("{text}");
                }
            }
        }
    }
    let mut next = Vec::new();
    if let Some(undo) = store.undo_label() {
        next.push(undo);
    }
    if let Some(redo) = store.redo_label() {
        next.push(redo);
    }
    println!();
    if next.is_empty() {
        println!("{}", paint.dim("Nothing to undo or redo."));
    } else {
        println!("{}", paint.dim(&next.join(" · ")));
    }
    Ok(())
}

fn cmd_undo(cli: &Cli, args: UndoArgs, redo: bool, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let mut labels = Vec::new();
    for _ in 0..args.steps.max(1) {
        let outcome = if redo { store.redo()? } else { store.undo()? };
        labels.push(outcome.label);
    }
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&json!({"steps": labels}))?
        );
    } else {
        for label in labels {
            inform!(
                "{} {}",
                paint.green(if redo { "Redo:" } else { "Undo:" }),
                label
            );
        }
    }
    Ok(())
}

fn cmd_tag(cli: &Cli, args: TagArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    match args.command {
        TagCommand::Add(args) => {
            let (parent, name) = split_parent_path(&args.path, args.parent.as_deref());
            let parent_id = match parent {
                Some(path) => Some(ensure_tag_chain(&mut store, &path)?),
                None => None,
            };
            let status = args
                .status
                .as_deref()
                .map(parse_tag_status)
                .transpose()?
                .unwrap_or(TagStatus::Available);
            let location = match (args.lat, args.lon) {
                (Some(lat), Some(lon)) => Some(flowlist_core::model::Geo { lat, lon }),
                (None, None) => None,
                _ => bail!("--lat and --lon must be given together"),
            };
            let outcome = store.execute(CoreCommand::CreateTag {
                name,
                parent: parent_id,
                status,
                location,
                position: Position::End,
            })?;
            let created = outcome.created.first().cloned().unwrap_or_default();
            let id = store.db().resolve_tag(&created)?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::tag_value(store.db(), &id))?
                );
            } else {
                inform!(
                    "{} {}  {}",
                    paint.green("Added tag"),
                    paint.cyan(id.short()),
                    store.db().tag_path(&id)
                );
            }
        }
        TagCommand::Remove { id } => {
            let id = resolve_tag(store.db(), &id)?;
            store.execute(CoreCommand::DeleteTag { id: id.clone() })?;
            if !cli.json {
                inform!("{} {}", paint.red("Deleted tag"), paint.cyan(id.short()));
            }
        }
        TagCommand::Set(args) => {
            let id = resolve_tag(store.db(), &args.id)?;
            let mut patch = TagPatch::default();
            if let Some(name) = args.name {
                patch.name = Some(name);
            }
            if let Some(parent) = &args.parent {
                patch.parent = if parent.eq_ignore_ascii_case("none") {
                    Some(None)
                } else {
                    Some(Some(resolve_tag(store.db(), parent)?))
                };
            }
            if let Some(status) = &args.status {
                patch.status = Some(parse_tag_status(status)?);
            }
            if args.clear_location {
                patch.location = Some(None);
            } else if let (Some(lat), Some(lon)) = (args.lat, args.lon) {
                patch.location = Some(Some(flowlist_core::model::Geo { lat, lon }));
            } else if args.lat.is_some() || args.lon.is_some() {
                bail!("--lat and --lon must be given together");
            }
            store.execute(CoreCommand::UpdateTag {
                id: id.clone(),
                patch,
            })?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::tag_value(store.db(), &id))?
                );
            } else {
                inform!("{} {}", paint.green("Updated tag"), paint.cyan(id.short()));
            }
        }
    }
    Ok(())
}

fn cmd_tags(cli: &Cli, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    store.refresh()?;
    let db = store.db();
    let rows = db.flatten_tags();
    if cli.json {
        let ids: Vec<TagId> = rows.iter().map(|row| row.tag.clone()).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&render::tag_values(db, &ids))?
        );
        return Ok(());
    }
    if rows.is_empty() {
        println!("{}", paint.dim("No tags."));
        return Ok(());
    }
    for row in rows {
        let tag = &db.tags[&row.tag];
        println!(
            "{}{}  {}  {}",
            "  ".repeat(row.depth as usize),
            db.tag_path(&row.tag),
            paint.dim(tag.status.label()),
            paint.dim(&format!("{} task(s)", db.tag_usage_count(&row.tag, false)))
        );
    }
    Ok(())
}

fn cmd_project(cli: &Cli, args: ProjectArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    match args.command {
        ProjectCommand::Add(args) => {
            let reference = now();
            let (folder_path, name) = match args.name.rsplit_once('/') {
                Some((folder, name)) => (Some(folder.to_string()), name.trim().to_string()),
                None => (args.folder.clone(), args.name.trim().to_string()),
            };
            let folder = match folder_path {
                Some(path) => Some(ensure_folder(&mut store, &path)?),
                None => None,
            };
            let mut new_project = NewProject::new(name);
            new_project.folder = folder;
            new_project.notes = args.note.unwrap_or_default();
            new_project.due = optional_stamp_value(&args.due, reference)?;
            new_project.defer = optional_stamp_value(&args.defer, reference)?;
            new_project.planned = optional_stamp_value(&args.planned, reference)?;
            new_project.review_interval_days = args.review_days;
            new_project.kind = args
                .kind
                .as_deref()
                .map(parse_project_kind)
                .transpose()?
                .unwrap_or(ProjectKind::Parallel);
            new_project.sequential = args.sequential || new_project.kind == ProjectKind::Sequential;
            if let Some(completion) = &args.completion {
                new_project.complete_with_last_action = parse_completion(completion)?;
            }
            if let Some(icon) = &args.icon {
                new_project.icon = parse_project_icon(icon)?;
            }
            new_project.attachments = args
                .attachments
                .iter()
                .map(|path| path.trim().to_string())
                .filter(|path| !path.is_empty())
                .collect();
            new_project.fullscreen_reminder = args.fullscreen;
            let outcome = store.execute(CoreCommand::CreateProject(new_project))?;
            let created = outcome.created.first().cloned().unwrap_or_default();
            let id = store.db().resolve_project(&created)?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::project_value(store.db(), &id))?
                );
            } else {
                inform!(
                    "{} {}  {}",
                    paint.green("Added project"),
                    paint.cyan(id.short()),
                    store.db().project_path(&id)
                );
            }
        }
        ProjectCommand::List { closed } => {
            store.refresh()?;
            let db = store.db();
            let ids: Vec<ProjectId> = db
                .flatten_containers()
                .into_iter()
                .filter_map(|row| match row.container {
                    ContainerId::Project(id) => db
                        .projects
                        .get(&id)
                        .filter(|project| {
                            (closed || !project.is_archived())
                                && (closed || project.status.is_open())
                        })
                        .map(|_| id),
                    ContainerId::Folder(_) => None,
                })
                .collect();
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::project_values(db, &ids))?
                );
            } else if ids.is_empty() {
                inform!("{}", paint.dim("No projects."));
            } else {
                for id in &ids {
                    let project = &db.projects[id];
                    let (done, total) = db.project_progress(id);
                    inform!(
                        "{}  {}  {}",
                        paint.cyan(project.id.short()),
                        db.project_path(id),
                        paint.dim(&format!("{}  {done}/{total}", project.status.label()))
                    );
                }
            }
        }
        ProjectCommand::Status { id, status } => {
            let id = resolve_project(store.db(), &id)?;
            let status = parse_project_status(&status)?;
            store.execute(CoreCommand::SetProjectStatus {
                id: id.clone(),
                status,
            })?;
            if !cli.json {
                inform!(
                    "{} {} → {}",
                    paint.green("Project"),
                    paint.cyan(id.short()),
                    status.label()
                );
            }
        }
        ProjectCommand::Archive { ids, undo } => {
            let mut projects = Vec::new();
            for id in ids {
                projects.push(resolve_project(store.db(), &id)?);
            }
            let archived = !undo;
            let outcome = store.execute(CoreCommand::ArchiveProjects {
                ids: projects.clone(),
                archived,
            })?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "archived": archived,
                        "projects": projects.iter().map(|id| render::project_value(store.db(), id)).collect::<Vec<_>>(),
                        "message": outcome.message,
                    }))?
                );
            } else {
                inform!(
                    "{} {}",
                    paint.green(if archived { "Archived" } else { "Unarchived" }),
                    projects
                        .iter()
                        .map(|id| paint.cyan(id.short()))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        ProjectCommand::Delete { id } => {
            let id = resolve_project(store.db(), &id)?;
            store.execute(CoreCommand::DeleteProject { id: id.clone() })?;
            if !cli.json {
                inform!(
                    "{} {}",
                    paint.green("Deleted project"),
                    paint.cyan(id.short())
                );
            }
        }
        ProjectCommand::Review { id, on } => {
            let id = resolve_project(store.db(), &id)?;
            let reviewed_on = match on {
                Some(value) => flowlist_core::parse::parse_date(&value, now())?,
                None => flowlist_core::time::local_date(now()),
            };
            store.execute(CoreCommand::CompleteReview {
                id: id.clone(),
                reviewed_on,
            })?;
            if !cli.json {
                let project = &store.db().projects[&id];
                inform!(
                    "{} {}  next review {}",
                    paint.green("Reviewed"),
                    paint.cyan(id.short()),
                    project.next_review.format("%b %-d")
                );
            }
        }
        ProjectCommand::Move {
            id,
            folder,
            before,
            after,
            start,
        } => {
            let id = resolve_project(store.db(), &id)?;
            let parent = match &folder {
                Some(path) if path.eq_ignore_ascii_case("none") => None,
                Some(path) => Some(resolve_folder(store.db(), path)?),
                None => store
                    .db()
                    .projects
                    .get(&id)
                    .and_then(|project| project.folder.clone()),
            };
            let position = if let Some(before) = before {
                ContainerPosition::Before(ContainerId::Project(resolve_project(
                    store.db(),
                    &before,
                )?))
            } else if let Some(after) = after {
                ContainerPosition::After(ContainerId::Project(resolve_project(store.db(), &after)?))
            } else if start {
                ContainerPosition::Start
            } else {
                ContainerPosition::End
            };
            store.execute(CoreCommand::MoveProject {
                id: id.clone(),
                placement: ContainerPlacement { parent, position },
            })?;
            if !cli.json {
                inform!(
                    "{} {}  {}",
                    paint.green("Moved project"),
                    paint.cyan(id.short()),
                    store.db().project_path(&id)
                );
            }
        }
        ProjectCommand::Edit(args) => {
            if args.fullscreen && args.no_fullscreen {
                bail!("--fullscreen and --no-fullscreen cannot be used together");
            }
            let id = resolve_project(store.db(), &args.id)?;
            let reference = now();
            let mut patch = ProjectPatch::default();
            if let Some(name) = args.name {
                patch.name = Some(name);
            }
            if let Some(note) = args.note {
                patch.notes = Some(note);
            }
            if let Some(folder) = &args.folder {
                patch.folder = if folder.eq_ignore_ascii_case("none") {
                    Some(None)
                } else {
                    Some(Some(ensure_folder(&mut store, folder)?))
                };
            }
            patch.due = optional_stamp(&args.due, reference)?;
            patch.defer = optional_stamp(&args.defer, reference)?;
            patch.planned = optional_stamp(&args.planned, reference)?;
            if let Some(days) = args.review_days {
                patch.review_interval_days = Some(days);
            }
            if let Some(next) = &args.next_review {
                patch.next_review = Some(flowlist_core::parse::parse_date(next, reference)?);
            }
            if let Some(completion) = &args.completion {
                patch.complete_with_last_action = Some(parse_completion(completion)?);
            }
            if args.sequential {
                patch.sequential = Some(true);
            }
            if let Some(kind) = &args.kind {
                patch.kind = Some(parse_project_kind(kind)?);
            }
            if let Some(icon) = &args.icon {
                patch.icon = Some(parse_project_icon(icon)?);
            }
            if args.fullscreen {
                patch.fullscreen_reminder = Some(true);
            } else if args.no_fullscreen {
                patch.fullscreen_reminder = Some(false);
            }
            if args.clear_attachments {
                patch.attachments = Some(Vec::new());
            } else if !args.attachments.is_empty() {
                let mut attachments = store
                    .db()
                    .projects
                    .get(&id)
                    .map(|project| project.attachments.clone())
                    .unwrap_or_default();
                for path in &args.attachments {
                    let path = path.trim().to_string();
                    if !path.is_empty() && !attachments.contains(&path) {
                        attachments.push(path);
                    }
                }
                patch.attachments = Some(attachments);
            }
            if let Some(alerts) = &args.alerts {
                patch.alerts = Some(if alerts.eq_ignore_ascii_case("none") {
                    Vec::new()
                } else {
                    TaskAlert::parse_list(alerts).map_err(|error| anyhow!(error))?
                });
            }
            if !args.remove_notifications.is_empty() || !args.restore_notifications.is_empty() {
                let mut removed = store
                    .db()
                    .projects
                    .get(&id)
                    .map(|project| project.removed_notifications.clone())
                    .unwrap_or_default();
                for slug in &args.remove_notifications {
                    let kind = DefaultNotification::from_slug(slug)
                        .ok_or_else(|| anyhow!("Unknown notification type: {slug}"))?;
                    removed.insert(kind);
                }
                for slug in &args.restore_notifications {
                    let kind = DefaultNotification::from_slug(slug)
                        .ok_or_else(|| anyhow!("Unknown notification type: {slug}"))?;
                    removed.remove(&kind);
                }
                patch.removed_notifications = Some(removed);
            }
            if args.clear_custom_notifications || !args.custom_notifications.is_empty() {
                let mut custom = if args.clear_custom_notifications {
                    Vec::new()
                } else {
                    store
                        .db()
                        .projects
                        .get(&id)
                        .map(|project| project.custom_notifications.clone())
                        .unwrap_or_default()
                };
                for value in &args.custom_notifications {
                    let stamp = parse_stamp(value, reference)?;
                    if !custom.iter().any(|existing| existing.at == stamp.at) {
                        custom.push(stamp);
                    }
                }
                custom.sort_by_key(|stamp| stamp.at);
                patch.custom_notifications = Some(custom);
            }
            store.execute(CoreCommand::UpdateProject {
                id: id.clone(),
                patch,
            })?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::project_value(store.db(), &id))?
                );
            } else {
                inform!(
                    "{} {}",
                    paint.green("Updated project"),
                    paint.cyan(id.short())
                );
            }
        }
    }
    Ok(())
}

fn cmd_folder(cli: &Cli, args: FolderArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    match args.command {
        FolderCommand::Add { path, fullscreen } => {
            let id = ensure_folder_with_fullscreen(&mut store, &path, fullscreen)?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": id.to_string(),
                        "short_id": id.short(),
                        "path": store.db().folder_path(&id),
                    }))?
                );
            } else {
                inform!(
                    "{} {}  {}",
                    paint.green("Added folder"),
                    paint.cyan(id.short()),
                    store.db().folder_path(&id)
                );
            }
        }
        FolderCommand::List => {
            store.refresh()?;
            let db = store.db();
            let rows = db.flatten_containers();
            if cli.json {
                let folders: Vec<serde_json::Value> = rows
                    .iter()
                    .filter_map(|row| match &row.container {
                        ContainerId::Folder(id) => Some(json!({
                            "id": id.to_string(),
                            "short_id": id.short(),
                            "path": db.folder_path(id),
                            "depth": row.depth,
                            "projects": db.project_count(id),
                        })),
                        ContainerId::Project(_) => None,
                    })
                    .collect();
                inform!("{}", serde_json::to_string_pretty(&json!(folders))?);
            } else if rows.is_empty() {
                inform!("{}", paint.dim("No folders."));
            } else {
                for row in rows {
                    match row.container {
                        ContainerId::Folder(id) => inform!(
                            "{}{}  {}",
                            "  ".repeat(row.depth as usize),
                            db.folder_path(&id),
                            paint.dim(&format!("{} project(s)", db.project_count(&id)))
                        ),
                        ContainerId::Project(id) => inform!(
                            "{}• {}",
                            "  ".repeat(row.depth as usize),
                            db.project_path(&id)
                        ),
                    }
                }
            }
        }
        FolderCommand::Rename { id, name } => {
            let id = store.db().resolve_folder(&id)?;
            store.execute(CoreCommand::RenameFolder {
                id: id.clone(),
                name,
            })?;
            if !cli.json {
                inform!(
                    "{} {}",
                    paint.green("Renamed folder"),
                    paint.cyan(id.short())
                );
            }
        }
        FolderCommand::Archive { id, undo } => {
            let folder = resolve_folder(store.db(), &id)?;
            let projects: Vec<ProjectId> = store
                .db()
                .projects
                .values()
                .filter(|project| store.db().project_is_in_folder(&project.id, &folder, true))
                .map(|project| project.id.clone())
                .collect();
            let archived = !undo;
            let outcome = store.execute(CoreCommand::ArchiveProjects {
                ids: projects.clone(),
                archived,
            })?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "folder": store.db().folder_path(&folder),
                        "archived": archived,
                        "projects": projects.iter().map(|id| render::project_value(store.db(), id)).collect::<Vec<_>>(),
                        "message": outcome.message,
                    }))?
                );
            } else {
                inform!(
                    "{} {}  {}",
                    paint.green(if archived { "Archived" } else { "Unarchived" }),
                    paint.cyan(folder.short()),
                    paint.dim(&format!("{} project(s)", projects.len()))
                );
            }
        }
        FolderCommand::Remove { id } => {
            let id = store.db().resolve_folder(&id)?;
            store.execute(CoreCommand::DeleteFolder { id: id.clone() })?;
            if !cli.json {
                inform!("{} {}", paint.red("Deleted folder"), paint.cyan(id.short()));
            }
        }
    }
    Ok(())
}

fn cmd_perspective(cli: &Cli, args: PerspectiveArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    match args.command {
        PerspectiveCommand::Add(args) => {
            let mut perspective = Perspective::new(args.name);
            if let Some(filter) = args.filter {
                perspective.filter =
                    serde_json::from_str(&filter).context("--filter must be a JSON filter tree")?;
            }
            if let Some(group_by) = args.group_by {
                perspective.group_by = parse_group(&group_by)?;
            }
            if let Some(sort) = args.sort {
                perspective.sort = parse_sort(&sort)?;
            }
            if let Some(group_by) = args.project_group {
                perspective.project_group_by = parse_project_group(&group_by)?;
            }
            if let Some(sort) = args.project_sort {
                perspective.project_sort = parse_project_sort(&sort)?;
            }
            perspective.show_completed = args.show_completed;
            perspective.pinned = args.pinned;
            if let Some(description) = args.description {
                perspective.description = description;
            }
            if let Some(icon) = args.icon {
                perspective.icon =
                    Some(IconSpec::parse(&icon).map_err(|message| anyhow!(message))?);
            }
            let outcome = store.execute(CoreCommand::SavePerspective {
                perspective: perspective.clone(),
            })?;
            // Saving reports the id under `affected`; `created` is only used by
            // constructors whose id the caller does not know yet.
            let saved = outcome
                .affected
                .first()
                .cloned()
                .unwrap_or_else(|| perspective.id.to_string());
            let id = store.db().resolve_perspective(&saved)?;
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": id.to_string(),
                        "short_id": id.short(),
                        "name": perspective.name,
                    }))?
                );
            } else {
                inform!(
                    "{} {}  {}",
                    paint.green("Saved perspective"),
                    paint.cyan(id.short()),
                    perspective.name
                );
            }
        }
        PerspectiveCommand::Edit(args) => {
            if args.show_completed && args.hide_completed {
                bail!("--show-completed and --hide-completed cannot be used together");
            }
            if args.pinned && args.unpinned {
                bail!("--pinned and --unpinned cannot be used together");
            }
            let id = resolve_perspective(store.db(), &args.id)?;
            let mut perspective = store.db().perspectives[&id].clone();
            if let Some(name) = args.name {
                perspective.name = name;
            }
            if let Some(filter) = args.filter {
                perspective.filter =
                    serde_json::from_str(&filter).context("--filter must be a JSON filter tree")?;
            }
            if let Some(group_by) = args.group_by {
                perspective.group_by = parse_group(&group_by)?;
            }
            if let Some(sort) = args.sort {
                perspective.sort = parse_sort(&sort)?;
            }
            if let Some(group_by) = args.project_group {
                perspective.project_group_by = parse_project_group(&group_by)?;
            }
            if let Some(sort) = args.project_sort {
                perspective.project_sort = parse_project_sort(&sort)?;
            }
            if args.show_completed {
                perspective.show_completed = true;
            } else if args.hide_completed {
                perspective.show_completed = false;
            }
            if args.pinned {
                perspective.pinned = true;
            } else if args.unpinned {
                perspective.pinned = false;
            }
            if let Some(description) = args.description {
                perspective.description = description;
            }
            if let Some(icon) = args.icon {
                perspective.icon = if icon.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(IconSpec::parse(&icon).map_err(|message| anyhow!(message))?)
                };
            }
            store.execute(CoreCommand::SavePerspective { perspective })?;
            let updated = &store.db().perspectives[&id];
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": id.to_string(),
                        "short_id": id.short(),
                        "name": updated.name,
                    }))?
                );
            } else {
                inform!(
                    "{} {}  {}",
                    paint.green("Updated perspective"),
                    paint.cyan(id.short()),
                    updated.name
                );
            }
        }
        PerspectiveCommand::List => {
            store.refresh()?;
            let db = store.db();
            let mut perspectives: Vec<&Perspective> = db.perspectives.values().collect();
            perspectives.sort_by_key(|perspective| perspective.position);
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&json!(
                        perspectives
                            .iter()
                            .map(|perspective| json!({
                                "id": perspective.id.to_string(),
                                "short_id": perspective.id.short(),
                                "name": perspective.name,
                                "group_by": format!("{:?}", perspective.group_by),
                                "sort": format!("{:?}", perspective.sort),
                                "project_group_by": format!("{:?}", perspective.project_group_by),
                                "project_sort": format!("{:?}", perspective.project_sort),
                                "show_completed": perspective.show_completed,
                                "pinned": perspective.pinned,
                                "icon": perspective.icon,
                                "description": perspective.description,
                            }))
                            .collect::<Vec<_>>()
                    ))?
                );
            } else if perspectives.is_empty() {
                inform!("{}", paint.dim("No custom perspectives."));
            } else {
                for perspective in perspectives {
                    inform!(
                        "{}  {}{}",
                        paint.cyan(perspective.id.short()),
                        perspective.name,
                        if perspective.pinned { "  (pinned)" } else { "" }
                    );
                }
            }
        }
        PerspectiveCommand::Remove { id } => {
            let id = resolve_perspective(store.db(), &id)?;
            store.execute(CoreCommand::DeletePerspective { id: id.clone() })?;
            if !cli.json {
                inform!(
                    "{} {}",
                    paint.red("Deleted perspective"),
                    paint.cyan(id.short())
                );
            }
        }
    }
    Ok(())
}

fn cmd_review(cli: &Cli, args: ReviewArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    match args.command {
        Some(ReviewCommand::Done { id, on }) => {
            let id = resolve_project(store.db(), &id)?;
            let reviewed_on = match on {
                Some(value) => flowlist_core::parse::parse_date(&value, now())?,
                None => flowlist_core::time::local_date(now()),
            };
            store.execute(CoreCommand::CompleteReview {
                id: id.clone(),
                reviewed_on,
            })?;
            if !cli.json {
                let project = &store.db().projects[&id];
                inform!(
                    "{} {}  next {}",
                    paint.green("Reviewed"),
                    paint.cyan(id.short()),
                    project.next_review.format("%b %-d")
                );
            }
        }
        None => {
            store.refresh()?;
            let db = store.db();
            let ids = query::review_projects(db, now());
            if cli.json {
                inform!(
                    "{}",
                    serde_json::to_string_pretty(&render::project_values(db, &ids))?
                );
            } else if ids.is_empty() {
                inform!(
                    "{}",
                    paint.dim("Nothing to review. Inbox zero for projects.")
                );
            } else {
                for id in ids {
                    let project = &db.projects[&id];
                    inform!(
                        "{}  {}  {}",
                        paint.cyan(project.id.short()),
                        project.name,
                        paint.dim(&format!("review {}", project.next_review.format("%b %-d")))
                    );
                }
            }
        }
    }
    Ok(())
}

fn cmd_search(cli: &Cli, args: SearchArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    store.refresh()?;
    let db = store.db();
    let hits = search::search(db, &args.query, args.limit);
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&render::search_value(db, &hits))?
        );
        return Ok(());
    }
    if hits.is_empty() {
        println!("{}", paint.dim("No matches."));
        return Ok(());
    }
    for hit in hits {
        println!(
            "{:<11} {}  {:<44} {}",
            paint.dim(hit.kind.label()),
            paint.cyan(hit.short_id()),
            hit.title,
            paint.dim(&hit.subtitle)
        );
    }
    Ok(())
}

fn parse_month(spec: &str) -> Result<(i32, u32)> {
    let (year, month) = spec
        .split_once('-')
        .ok_or_else(|| anyhow!("month must be YYYY-MM"))?;
    let year: i32 = year.parse().map_err(|_| anyhow!("month must be YYYY-MM"))?;
    let month: u32 = month
        .parse()
        .map_err(|_| anyhow!("month must be YYYY-MM"))?;
    if !(1..=12).contains(&month) {
        bail!("month must be between 01 and 12");
    }
    Ok((year, month))
}

fn cmd_calendar(cli: &Cli, args: CalendarArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    store.refresh()?;
    let db = store.db();
    let today = local_date(now());
    let (year, month) = match args.month.as_deref() {
        Some(spec) => parse_month(spec)?,
        None => (today.year(), today.month()),
    };
    if args.months == Some(0) {
        bail!("--months must be at least 1");
    }
    if args.months.is_some_and(|months| months > 24) {
        bail!("--months must be 24 or fewer");
    }
    let months = calendar::fit_months(
        table_width(),
        args.weeks,
        args.months.unwrap_or(4),
        args.months.is_none(),
    );
    let start =
        NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(|| anyhow!("month must be YYYY-MM"))?;
    let project = match &args.project {
        Some(path) => Some(
            db.find_project_by_path(path)
                .or_else(|| db.find_project_by_name(path))
                .ok_or_else(|| anyhow!("project not found: {path}"))?,
        ),
        None => None,
    };
    let counts = calendar::day_counts(db, today, project.as_ref());

    if cli.json {
        let mut days = Vec::new();
        let end = start + Months::new(months as u32);
        let mut date = start;
        while date < end {
            let day = counts.get(&date).copied().unwrap_or_default();
            let marker = calendar::marker_for(date, today, db.settings.due_soon_days, day);
            days.push(json!({
                "date": date.to_string(),
                "today": date == today,
                "overdue": day.overdue,
                "due": day.due,
                "planned": day.planned,
                "marker": marker.map(|marker| marker.slug()),
            }));
            date += Duration::days(1);
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "start": start.to_string(),
                "months": months,
                "today": today.to_string(),
                "days": days,
            }))?
        );
        return Ok(());
    }

    println!(
        "\n{}",
        calendar::render(&calendar::View {
            counts: &counts,
            today,
            soon_days: db.settings.due_soon_days,
            start,
            months,
            weeks: args.weeks,
            week_start: db.settings.week_start(),
            width: table_width(),
            paint,
        })
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatsFormat {
    Text,
    Table,
    Json,
}

// ------------------------------------------------------- routines & pomodoro

fn parse_routine_days(value: &str) -> Result<u8> {
    let lower = value.trim().to_lowercase();
    let mask_for = |days: &[chrono::Weekday]| {
        days.iter()
            .fold(0u8, |mask, day| mask | (1u8 << day.num_days_from_monday()))
    };
    use chrono::Weekday;
    match lower.as_str() {
        "daily" | "everyday" | "every day" | "all" => Ok(flowlist_core::model::routine::EVERY_DAY),
        "weekdays" => Ok(mask_for(&[
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
        ])),
        "weekends" | "weekend" => Ok(mask_for(&[Weekday::Sat, Weekday::Sun])),
        _ => {
            let mut mask = 0u8;
            for part in lower.split(',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let day = parse_weekday(part).ok_or_else(|| {
                    anyhow!(
                        "unknown weekday “{part}” (try mon,tue,wed, daily, weekdays or weekends)"
                    )
                })?;
                mask |= 1u8 << day.num_days_from_monday();
            }
            if mask == 0 {
                bail!("no weekdays given (try daily, weekdays, weekends or mon,tue,wed)");
            }
            Ok(mask)
        }
    }
}

fn routine_days_label(mask: u8) -> String {
    use chrono::Weekday;
    if mask == flowlist_core::model::routine::EVERY_DAY {
        return "daily".to_string();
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

fn parse_routine_date(value: &str, label: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .with_context(|| format!("{label} must be a YYYY-MM-DD date"))
}

fn resolve_routine_id(store: &Store, spec: &str) -> Result<RoutineId> {
    Ok(store.db().resolve_routine(spec)?)
}

fn print_routine(store: &Store, id: &RoutineId, cli: &Cli, paint: &Paint) -> Result<()> {
    let at = now();
    let routine = store.db().routine(id)?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&render::routine_value(store.db(), routine, at))?
        );
        return Ok(());
    }
    let today = local_date(at);
    let status = routine.status_on(today);
    if status.scheduled {
        let dots: String = (0..status.target)
            .map(|index| if index < status.done { "●" } else { "○" })
            .collect();
        println!(
            "{} {} {}/{} · streak {} · {}",
            paint.bold(&dots),
            routine.title,
            status.done,
            status.target,
            status.streak,
            routine.id.short()
        );
    } else {
        println!(
            "{} {} · not scheduled today · {}",
            paint.dim("(—)"),
            routine.title,
            routine.id.short()
        );
    }
    Ok(())
}

fn cmd_routine(cli: &Cli, args: RoutineArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let today = local_date(now());
    match args.command {
        RoutineCommand::Add(add) => {
            let title = add.title.join(" ");
            if title.trim().is_empty() {
                bail!("routine title cannot be empty");
            }
            let mut routine = NewRoutine::new(title);
            routine.checks_per_day = add.times;
            if let Some(days) = &add.days {
                routine.weekdays = parse_routine_days(days)?;
            }
            if let Some(start) = &add.start {
                routine.start_date = Some(parse_routine_date(start, "start date")?);
            }
            if let Some(end) = &add.end {
                routine.end_date = Some(parse_routine_date(end, "end date")?);
            }
            if let Some(note) = add.note {
                routine.notes = note;
            }
            let outcome = store.execute(CoreCommand::CreateRoutine(routine))?;
            let id = outcome
                .created
                .first()
                .cloned()
                .ok_or_else(|| anyhow!("routine was not created"))?;
            let id = resolve_routine_id(&store, &id)?;
            if !cli.json {
                if let Some(message) = &outcome.message {
                    inform!("{}", paint.green(message));
                }
            }
            print_routine(&store, &id, cli, paint)
        }
        RoutineCommand::List { today: only_today } => {
            store.refresh()?;
            let routines: Vec<_> = store
                .db()
                .routines
                .values()
                .filter(|routine| !only_today || routine.is_scheduled_on(today))
                .collect();
            if cli.json {
                let at = now();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "date": today.format("%Y-%m-%d").to_string(),
                        "routines": routines
                            .iter()
                            .map(|routine| render::routine_value(store.db(), routine, at))
                            .collect::<Vec<_>>(),
                    }))?
                );
                return Ok(());
            }
            let scheduled: Vec<_> = routines
                .iter()
                .filter(|routine| routine.is_scheduled_on(today))
                .collect();
            let done: u32 = scheduled.iter().map(|r| r.checks_on(today)).sum();
            let target: u32 = scheduled.iter().map(|r| r.status_on(today).target).sum();
            let complete = scheduled.iter().filter(|r| r.is_complete_on(today)).count();
            println!(
                "{}",
                paint.bold(&format!(
                    "Routines today — {done}/{target} checks · {complete}/{} complete",
                    scheduled.len()
                ))
            );
            if routines.is_empty() {
                println!(
                    "{}",
                    paint.dim(
                        "No routines yet. Add one with: routine add \"Brush teeth\" --times 3"
                    )
                );
                return Ok(());
            }
            for routine in routines {
                let status = routine.status_on(today);
                let days = routine_days_label(routine.weekdays);
                let state = if !routine.active {
                    paint.dim("paused")
                } else if status.scheduled {
                    paint.green(&format!(
                        "{}/{} · streak {}",
                        status.done, status.target, status.streak
                    ))
                } else {
                    paint.dim("not today")
                };
                let dots = if status.scheduled {
                    let text: String = (0..status.target)
                        .map(|index| if index < status.done { "●" } else { "○" })
                        .collect();
                    format!("{text} ")
                } else {
                    String::new()
                };
                println!(
                    "  {dots}{} {} · {} · {}",
                    routine.title,
                    state,
                    days,
                    routine.id.short()
                );
            }
            Ok(())
        }
        RoutineCommand::Check { id } => {
            let id = resolve_routine_id(&store, &id)?;
            let outcome = store.execute(CoreCommand::CheckRoutine {
                id: id.clone(),
                date: today,
            })?;
            if !cli.json {
                if let Some(message) = &outcome.message {
                    inform!("{}", paint.green(message));
                }
            }
            print_routine(&store, &id, cli, paint)
        }
        RoutineCommand::Uncheck { id } => {
            let id = resolve_routine_id(&store, &id)?;
            let outcome = store.execute(CoreCommand::UncheckRoutine {
                id: id.clone(),
                date: today,
            })?;
            if !cli.json {
                if let Some(message) = &outcome.message {
                    inform!("{}", paint.green(message));
                }
            }
            print_routine(&store, &id, cli, paint)
        }
        RoutineCommand::Set { id, count } => {
            let id = resolve_routine_id(&store, &id)?;
            let outcome = store.execute(CoreCommand::SetRoutineChecks {
                id: id.clone(),
                date: today,
                count,
            })?;
            if !cli.json {
                if let Some(message) = &outcome.message {
                    inform!("{}", paint.green(message));
                }
            }
            print_routine(&store, &id, cli, paint)
        }
        RoutineCommand::Edit(edit) => {
            let id = resolve_routine_id(&store, &edit.id)?;
            let mut patch = RoutinePatch::default();
            if !edit.title.is_empty() {
                patch.title = Some(edit.title.join(" "));
            }
            patch.checks_per_day = edit.times;
            if let Some(days) = &edit.days {
                patch.weekdays = Some(parse_routine_days(days)?);
            }
            if let Some(start) = &edit.start {
                patch.start_date = Some(if start.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(parse_routine_date(start, "start date")?)
                });
            }
            if let Some(end) = &edit.end {
                patch.end_date = Some(if end.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(parse_routine_date(end, "end date")?)
                });
            }
            patch.notes = edit.note;
            if edit.pause {
                patch.active = Some(false);
            } else if edit.resume {
                patch.active = Some(true);
            }
            let outcome = store.execute(CoreCommand::UpdateRoutine {
                id: id.clone(),
                patch,
            })?;
            if !cli.json {
                if let Some(message) = &outcome.message {
                    inform!("{}", paint.green(message));
                }
            }
            print_routine(&store, &id, cli, paint)
        }
        RoutineCommand::Delete { id } => {
            let id = resolve_routine_id(&store, &id)?;
            let outcome = store.execute(CoreCommand::DeleteRoutine { id: id.clone() })?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "deleted": id.to_string(),
                        "short_id": id.short(),
                        "message": outcome.message,
                    }))?
                );
            } else if let Some(message) = &outcome.message {
                inform!("{}", paint.green(message));
            }
            Ok(())
        }
    }
}

/// Advance the pomodoro exactly once when its running phase has run out.
/// Every front end ticks; this is the CLI's turn, so `status` after an hour
/// away shows the break that is actually armed, not a stale zero.
fn sync_pomodoro(store: &mut Store, cli: &Cli, paint: &Paint) {
    let at = now();
    let due = {
        let db = store.db();
        db.pomodoro.status == flowlist_core::model::PomodoroStatus::Running
            && db.pomodoro.remaining_at(at, &db.settings.pomodoro) == 0
    };
    if due
        && let Ok(outcome) = store.execute(CoreCommand::PomodoroTick)
        && !cli.json
        && let Some(message) = &outcome.message
    {
        inform!("{}", paint.green(message));
    }
}

fn print_pomodoro(store: &Store, cli: &Cli, paint: &Paint) -> Result<()> {
    let at = now();
    let db = store.db();
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&render::pomodoro_value(db, at))?
        );
        return Ok(());
    }
    let state = &db.pomodoro;
    let config = &db.settings.pomodoro;
    println!(
        "{}",
        paint.bold(&format!(
            "Pomodoro — {} {} ({})",
            state.phase.label(),
            state.format_remaining(at, config),
            state.status.slug()
        ))
    );
    println!(
        "  Cycle {} · completed {} focus session{}",
        state.cycle,
        state.completed_focus_sessions,
        if state.completed_focus_sessions == 1 {
            ""
        } else {
            "s"
        }
    );
    match &state.task_id {
        Some(id) => {
            let title = db
                .tasks
                .get(id)
                .map(|task| task.title.as_str())
                .unwrap_or("(missing task)");
            println!("  Task {title} ({})", id.short());
        }
        None => println!("  {}", paint.dim("No linked task")),
    }
    println!(
        "  {}",
        paint.dim(&format!(
            "Focus {}m · short break {}m · long break {}m · long break every {} · auto-start breaks {} · auto-start focus {} · notify at phase end {}",
            config.focus_min,
            config.short_break_min,
            config.long_break_min,
            config.cycles_before_long_break,
            if config.auto_start_breaks {
                "on"
            } else {
                "off"
            },
            if config.auto_start_focus {
                "on"
            } else {
                "off"
            },
            if config.notify_on_phase_end {
                "on"
            } else {
                "off"
            },
        ))
    );
    Ok(())
}

fn cmd_pomodoro(cli: &Cli, args: PomodoroArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    match args.command {
        PomodoroCommand::Tick => {
            let outcome = store.execute(CoreCommand::PomodoroTick)?;
            if !cli.json
                && let Some(message) = &outcome.message
            {
                inform!("{}", paint.green(message));
            }
            return print_pomodoro(&store, cli, paint);
        }
        PomodoroCommand::Status => {
            sync_pomodoro(&mut store, cli, paint);
            print_pomodoro(&store, cli, paint)
        }
        PomodoroCommand::Config(config_args) => {
            sync_pomodoro(&mut store, cli, paint);
            let all_none = config_args.focus.is_none()
                && config_args.short.is_none()
                && config_args.long.is_none()
                && config_args.cycles.is_none()
                && config_args.auto_start_breaks.is_none()
                && config_args.auto_start_focus.is_none()
                && config_args.notify_on_end.is_none();
            if all_none {
                return print_pomodoro(&store, cli, paint);
            }
            let mut config = store.db().settings.pomodoro.clone();
            if let Some(focus) = config_args.focus {
                config.focus_min = focus;
            }
            if let Some(short) = config_args.short {
                config.short_break_min = short;
            }
            if let Some(long) = config_args.long {
                config.long_break_min = long;
            }
            if let Some(cycles) = config_args.cycles {
                config.cycles_before_long_break = cycles;
            }
            if let Some(auto) = config_args.auto_start_breaks {
                config.auto_start_breaks = auto;
            }
            if let Some(auto) = config_args.auto_start_focus {
                config.auto_start_focus = auto;
            }
            if let Some(notify) = config_args.notify_on_end {
                config.notify_on_phase_end = notify;
            }
            let outcome = store.execute(CoreCommand::PomodoroSetConfig { config })?;
            if !cli.json
                && let Some(message) = &outcome.message
            {
                inform!("{}", paint.green(message));
            }
            print_pomodoro(&store, cli, paint)
        }
        command => {
            sync_pomodoro(&mut store, cli, paint);
            let core_command = match command {
                PomodoroCommand::Start { task } => {
                    let task_id = match &task {
                        Some(spec) => Some(store.db().resolve_task(spec)?),
                        None => None,
                    };
                    CoreCommand::PomodoroStart { task: task_id }
                }
                PomodoroCommand::Pause => CoreCommand::PomodoroPause,
                PomodoroCommand::Resume => CoreCommand::PomodoroResume,
                PomodoroCommand::Skip => CoreCommand::PomodoroSkip,
                PomodoroCommand::Stop => CoreCommand::PomodoroStop,
                PomodoroCommand::Unlink => CoreCommand::PomodoroUnlinkTask,
                PomodoroCommand::Reset { all } => CoreCommand::PomodoroReset { all },
                PomodoroCommand::Status | PomodoroCommand::Tick | PomodoroCommand::Config(_) => {
                    unreachable!("handled above")
                }
            };
            let outcome = store.execute(core_command)?;
            if !cli.json
                && let Some(message) = &outcome.message
            {
                inform!("{}", paint.green(message));
            }
            print_pomodoro(&store, cli, paint)
        }
    }
}

fn cmd_stats(cli: &Cli, args: StatsArgs, paint: &Paint) -> Result<()> {
    if args.bars && args.no_bars {
        bail!("choose --bars or --no-bars, not both");
    }
    let format = match args.format.as_deref().map(str::to_lowercase).as_deref() {
        None | Some("text") => StatsFormat::Text,
        Some("table") => StatsFormat::Table,
        Some("json") => StatsFormat::Json,
        Some(other) => bail!("unknown format: {other} (text, table or json)"),
    };
    let mut store = open_store(cli)?;
    store.refresh()?;
    let db = store.db();
    let counts = stats::compute(db, now());
    if cli.json || format == StatsFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&render::stats_value(&counts))?
        );
        return Ok(());
    }

    let is_terminal = std::io::stdout().is_terminal();
    let bars = !args.no_bars && (args.bars || is_terminal);
    let unicode = !args.ascii && locale_is_utf8();
    let projects = stats::project_open_counts(db);

    if format == StatsFormat::Table {
        print_stats_table(&counts, &projects, paint, bars, unicode);
        return Ok(());
    }

    println!("{}", paint.bold("Flowlist"));
    println!("  Open tasks        {}", counts.open_tasks);
    println!("  Available         {}", counts.available);
    println!("  Flagged           {}", counts.flagged);
    println!("  Due today         {}", counts.due_today);
    println!("  Overdue           {}", counts.overdue);
    println!("  Inbox             {}", counts.inbox);
    println!("  Completed today   {}", counts.completed_today);
    println!(
        "  Projects          {} active, {} on hold, {} to review",
        counts.active_projects, counts.on_hold_projects, counts.projects_due_review
    );
    println!("  Tags / folders    {} / {}", counts.tags, counts.folders);

    if bars {
        print_bars(
            paint,
            "Due",
            &[
                ("Overdue".to_string(), counts.overdue),
                ("Today".to_string(), counts.due_today),
            ],
            unicode,
        );
        let shown = projects.len().min(10);
        print_bars(paint, "Projects", &projects[..shown], unicode);
        if projects.len() > shown {
            println!(
                "  {}",
                paint.dim(&format!(
                    "… and {} more project{}",
                    projects.len() - shown,
                    if projects.len() - shown == 1 { "" } else { "s" }
                ))
            );
        }
    }
    Ok(())
}

fn locale_is_utf8() -> bool {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
        .is_some_and(|value| {
            let value = value.to_lowercase();
            value.contains("utf-8") || value.contains("utf8")
        })
}

fn print_bars(paint: &Paint, title: &str, rows: &[(String, usize)], unicode: bool) {
    let rows: Vec<&(String, usize)> = rows.iter().filter(|(_, count)| *count > 0).collect();
    if rows.is_empty() {
        return;
    }
    let budget = table_width();
    let max = rows.iter().map(|(_, count)| *count).max().unwrap_or(0);
    let label_width = rows
        .iter()
        .map(|(label, _)| display_width(label))
        .max()
        .unwrap_or(0)
        .min(24);
    let count_width = rows
        .iter()
        .map(|(_, count)| count.to_string().len())
        .max()
        .unwrap_or(1);
    let bar_width = budget
        .saturating_sub(label_width + count_width + 6)
        .clamp(1, 32);
    println!();
    println!("{}", paint.bold(title));
    for (label, count) in rows {
        let label = fit_cell(label, label_width);
        let shown = if max == 0 {
            0
        } else {
            (count * bar_width + max / 2) / max
        };
        let shown = if *count > 0 { shown.max(1) } else { 0 };
        let glyph = if unicode { "█" } else { "#" };
        let bar = format!("{:<bar_width$}", glyph.repeat(shown));
        println!(
            "  {label:<label_width$}  {}  {count:>count_width$}",
            paint.cyan(&bar)
        );
    }
}

fn print_stats_table(
    counts: &stats::Stats,
    projects: &[(String, usize)],
    paint: &Paint,
    bars: bool,
    unicode: bool,
) {
    let mut rows: Vec<(String, usize, bool)> = vec![
        ("Open tasks".to_string(), counts.open_tasks, false),
        ("Available".to_string(), counts.available, false),
        ("Flagged".to_string(), counts.flagged, false),
        ("Due today".to_string(), counts.due_today, bars),
        ("Overdue".to_string(), counts.overdue, bars),
        ("Inbox".to_string(), counts.inbox, false),
        ("Completed today".to_string(), counts.completed_today, false),
        ("Active projects".to_string(), counts.active_projects, false),
        ("On hold".to_string(), counts.on_hold_projects, false),
        (
            "Due for review".to_string(),
            counts.projects_due_review,
            false,
        ),
        ("Tags".to_string(), counts.tags, false),
        ("Folders".to_string(), counts.folders, false),
    ];
    if bars {
        rows.extend(
            projects
                .iter()
                .map(|(path, count)| (path.clone(), *count, true)),
        );
    }

    let max = rows
        .iter()
        .filter(|(_, _, chart)| *chart)
        .map(|(_, count, _)| *count)
        .max()
        .unwrap_or(0);
    let budget = table_width();
    let metric_width = rows
        .iter()
        .map(|(label, _, _)| display_width(label))
        .max()
        .unwrap_or(0)
        .max(display_width("METRIC"))
        .min(40);
    let count_width = rows
        .iter()
        .map(|(_, count, _)| count.to_string().len())
        .max()
        .unwrap_or(1)
        .max(display_width("COUNT"));
    let mut widths = vec![metric_width, count_width];
    if bars {
        let bar_width = budget
            .saturating_sub(metric_width + count_width + 10)
            .clamp(2, 32);
        widths.push(bar_width);
    }
    let right = [false, true, false];
    let bar = |text: &str| {
        if paint.is_enabled() {
            paint.dim(text)
        } else {
            text.to_string()
        }
    };
    let headers = if bars {
        vec!["METRIC", "COUNT", "BAR"]
    } else {
        vec!["METRIC", "COUNT"]
    };
    let header: Vec<String> = headers
        .iter()
        .zip(&widths)
        .enumerate()
        .map(|(index, (label, width))| {
            let text = if right[index] {
                format!("{label:>width$}")
            } else {
                pad_cell(label, *width)
            };
            paint.bold(&text)
        })
        .collect();
    println!("{}", grid_border(&widths, "┌", "┬", "┐", &bar));
    println!("{}", table_row(&header, &widths, &bar));
    println!("{}", grid_border(&widths, "├", "┼", "┤", &bar));
    for (label, count, chart) in &rows {
        let mut cells = vec![
            pad_cell(&fit_cell(label, metric_width), metric_width),
            format!("{count:>count_width$}"),
        ];
        if bars {
            let bar_width = widths[2];
            let shown = if !chart || max == 0 {
                0
            } else {
                (count * bar_width + max / 2) / max
            };
            let shown = if *chart && *count > 0 {
                shown.max(1)
            } else {
                0
            };
            let glyph = if unicode { "█" } else { "#" };
            let cell = format!("{:<bar_width$}", glyph.repeat(shown));
            cells.push(paint.cyan(&cell));
        }
        println!("{}", table_row(&cells, &widths, &bar));
    }
    println!("{}", grid_border(&widths, "└", "┴", "┘", &bar));
}

fn cmd_settings(cli: &Cli, args: SettingsArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    match args.command.unwrap_or(SettingsCommand::Get) {
        SettingsCommand::Get => {
            store.refresh()?;
            let value = render::settings_value(store.db());
            if cli.json {
                inform!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                inform!("{}", paint.bold("Settings"));
                if let Some(fields) = value.as_object() {
                    for (key, value) in fields {
                        inform!("  {key:<36} {value}");
                    }
                }
            }
        }
        SettingsCommand::Set(args) => {
            let patch = settings_patch_from_pairs(store.db(), &args.values)?;
            store.execute(CoreCommand::UpdateSettings(patch))?;
            let value = render::settings_value(store.db());
            if cli.json {
                inform!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                inform!("{}", paint.green("Updated settings"));
            }
        }
    }
    Ok(())
}

fn settings_patch_from_pairs(db: &Db, values: &[String]) -> Result<SettingsPatch> {
    let mut patch = SettingsPatch::default();
    for pair in values {
        let (key, raw) = pair
            .split_once('=')
            .ok_or_else(|| anyhow!("settings use KEY=VALUE, got {pair}"))?;
        let key = key.trim().to_lowercase();
        let value = raw.trim();
        match key.as_str() {
            "default_review_days" => {
                patch.default_review_days = Some(parse_setting_u32(value, &key)?)
            }
            "show_completed_days" => {
                patch.show_completed_days = Some(parse_setting_u32(value, &key)?)
            }
            "changed_days" => patch.changed_days = Some(parse_setting_u32(value, &key)?),
            "due_soon_days" => patch.due_soon_days = Some(parse_setting_u32(value, &key)?),
            "trash_retention_days" => {
                patch.trash_retention_days = Some(parse_setting_u32(value, &key)?)
            }
            "column_header_align" | "header_align" => {
                patch.column_header_align = Some(
                    flowlist_core::model::ColumnAlign::from_slug(value).ok_or_else(|| {
                        anyhow!("column_header_align must be left, center or right")
                    })?,
                )
            }
            "column_value_align" | "value_align" => {
                patch.column_value_align = Some(
                    flowlist_core::model::ColumnAlign::from_slug(value).ok_or_else(|| {
                        anyhow!("column_value_align must be left, center or right")
                    })?,
                )
            }
            "week_starts_on" => {
                let week = parse_setting_u32(value, &key)?;
                if week > 6 {
                    bail!("week_starts_on must be 0–6");
                }
                patch.week_starts_on = Some(week as u8);
            }
            "nearby_radius_km" => {
                let radius: f64 = value
                    .parse()
                    .map_err(|_| anyhow!("nearby_radius_km must be a number"))?;
                if radius <= 0.0 {
                    bail!("nearby_radius_km must be greater than zero");
                }
                patch.nearby_radius_km = Some(radius);
            }
            "default_due_time" => patch.default_due_time = Some(parse_setting_time(value, &key)?),
            "default_defer_time" => {
                patch.default_defer_time = Some(parse_setting_time(value, &key)?)
            }
            "default_custom_notification_time" => {
                patch.default_custom_notification_time = Some(parse_setting_time(value, &key)?)
            }
            "current_location" => {
                patch.current_location = Some(if value.eq_ignore_ascii_case("none") {
                    None
                } else {
                    let (lat, lon) = value
                        .split_once(',')
                        .ok_or_else(|| anyhow!("current_location must be lat,lon or none"))?;
                    Some(flowlist_core::model::Geo {
                        lat: lat.trim().parse()?,
                        lon: lon.trim().parse()?,
                    })
                });
            }
            "home_tag" => {
                patch.home_tag = Some(if value.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(resolve_tag(db, value)?)
                });
            }
            "current_location_name" => {
                patch.current_location_name = Some(if value.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(value.to_string())
                });
            }
            "forecast_tag" => {
                patch.forecast_tag = Some(if value.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(resolve_tag(db, value)?)
                });
            }
            "forecast_due_counts" => {
                patch.forecast_due_counts = Some(parse_setting_bool(value, &key)?)
            }
            "forecast_flagged" => patch.forecast_flagged = Some(parse_setting_bool(value, &key)?),
            "default_defer_notification" => {
                patch.default_defer_notification = Some(parse_setting_bool(value, &key)?)
            }
            "default_planned_notification" => {
                patch.default_planned_notification = Some(parse_setting_bool(value, &key)?)
            }
            "default_latest_start_notification" => {
                patch.default_latest_start_notification = Some(parse_setting_bool(value, &key)?)
            }
            "default_due_notification" => {
                patch.default_due_notification = Some(parse_setting_bool(value, &key)?)
            }
            "auto_archive_closed_projects" => {
                patch.auto_archive_closed_projects = Some(parse_setting_bool(value, &key)?)
            }
            other => bail!("unknown setting: {other}"),
        }
    }
    Ok(patch)
}

fn parse_setting_u32(value: &str, key: &str) -> Result<u32> {
    value
        .parse()
        .map_err(|_| anyhow!("{key} must be a whole number"))
}

fn parse_setting_bool(value: &str, key: &str) -> Result<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "false" | "no" | "off" | "0" => Ok(false),
        _ => bail!("{key} must be true or false"),
    }
}

fn parse_setting_time(value: &str, key: &str) -> Result<Option<chrono::NaiveTime>> {
    if value.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    chrono::NaiveTime::parse_from_str(value, "%H:%M")
        .map(Some)
        .map_err(|_| anyhow!("{key} must be HH:MM or none"))
}

fn cmd_export(cli: &Cli, args: ExportArgs) -> Result<()> {
    let mut store = open_store(cli)?;
    if args.backup {
        store.refresh()?;
        let dir = store.paths().ensure_backups()?;
        let stamp = now().format("%Y%m%d-%H%M%S");
        let destination = dir.join(format!("flowlist-backup-{stamp}.json"));
        persist::atomic::atomic_write(&destination, &serde_json::to_vec_pretty(store.data())?)?;
        println!("Backup written to {}", destination.display());
        if args.output.is_none() {
            return Ok(());
        }
    }
    let contents = match args.format.to_lowercase().as_str() {
        "json" => export::to_json(store.db())?,
        "taskpaper" | "tp" => taskpaper::export(store.db()),
        other => bail!("unknown export format: {other} (use json or taskpaper)"),
    };
    match args.output {
        Some(path) => {
            persist::atomic::atomic_write(&path, contents.as_bytes())
                .with_context(|| format!("writing {}", path.display()))?;
            println!("Wrote {}", path.display());
        }
        None => print!("{contents}"),
    }
    Ok(())
}

fn cmd_import(cli: &Cli, args: ImportArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    let normalised = args.format.to_lowercase();
    let eml = normalised == "eml"
        || (normalised == "auto" && args.file.to_ascii_lowercase().ends_with(".eml"));
    if eml {
        let bytes = if args.file == "-" {
            let mut buffer = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut buffer)?;
            buffer
        } else {
            std::fs::read(&args.file).with_context(|| format!("reading {}", args.file))?
        };
        let parsed = flowlist_core::email::parse(&bytes)?;
        let id = TaskId::new();
        let dir = store.paths().root.join("attachments");
        let task = flowlist_core::email::task_from_email(parsed, &id, &dir)?;
        let count = task.attachments.len();
        let outcome = store.execute(CoreCommand::CreateTask(task))?;
        if cli.json {
            inform!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "label": outcome.label,
                    "created": outcome.created,
                    "attachments": count,
                }))?
            );
        } else {
            inform!(
                "{} {}",
                paint.green("Imported"),
                outcome.message.unwrap_or(outcome.label)
            );
        }
        return Ok(());
    }
    let text = if args.file == "-" {
        let mut buffer = String::new();
        std::io::stdin().read_to_string(&mut buffer)?;
        buffer
    } else {
        std::fs::read_to_string(&args.file).with_context(|| format!("reading {}", args.file))?
    };
    let format = match normalised.as_str() {
        "auto" => {
            if text.trim_start().starts_with('{') {
                "json"
            } else {
                "taskpaper"
            }
        }
        other => other,
    };
    let db = match format {
        "json" => export::from_json(&text)?,
        "taskpaper" | "tp" => taskpaper::import(&text)?,
        other => bail!("unknown import format: {other}"),
    };
    let mode = if args.merge {
        flowlist_core::command::ImportMode::Merge
    } else {
        flowlist_core::command::ImportMode::Replace
    };
    let outcome = store.execute(CoreCommand::Import { db, mode })?;
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&json!({"label": outcome.label}))?
        );
    } else {
        inform!(
            "{} {}",
            paint.green("Imported"),
            outcome.message.unwrap_or_else(|| outcome.label)
        );
    }
    Ok(())
}

fn cmd_doctor(cli: &Cli, args: DoctorArgs, paint: &Paint) -> Result<()> {
    let mut store = open_store(cli)?;
    store.refresh()?;
    let mut fixes = Vec::new();
    if args.fix {
        // Peek on a clone so a healthy library is left untouched (no
        // revision bump); the authoritative repair then runs inside the
        // store lock with validation and undo history intact.
        let mut peek = store.db().clone();
        if !peek.repair().is_empty() {
            fixes = store.repair()?;
        }
    }
    // Report from the post-repair state, not the pre-repair clone.
    let db = store.db().clone();
    let counts = stats::compute(&db, now());
    let paths = store.paths();
    if cli.json {
        inform!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "root": paths.root.display().to_string(),
                "data": paths.data().display().to_string(),
                "schema_version": persist::SCHEMA_VERSION,
                "revision": store.revision(),
                "stats": render::stats_value(&counts),
                "validation": db.validate().err().map(|error| error.to_string()),
                "history_entries": store.history().entries.len(),
                "fixes": fixes,
            }))?
        );
        return Ok(());
    }
    inform!("{}", paint.bold("Flowlist doctor"));
    inform!("  Data directory  {}", paths.root.display());
    inform!("  Data file       {}", paths.data().display());
    inform!(
        "  Schema          v{} (revision {})",
        persist::SCHEMA_VERSION,
        store.revision()
    );
    inform!(
        "  Tasks           {} total, {} open, {} completed",
        counts.total_tasks,
        counts.open_tasks,
        counts.completed_tasks
    );
    inform!(
        "  Projects        {} active, {} on hold",
        counts.active_projects,
        counts.on_hold_projects
    );
    inform!(
        "  History         {} state(s), undo {}",
        store.history().entries.len(),
        if store.can_undo() {
            "available"
        } else {
            "empty"
        }
    );
    match db.validate() {
        Ok(()) => inform!("  Validation      {}", paint.green("ok")),
        Err(error) => inform!("  Validation      {} {error}", paint.red("failed:")),
    }
    if args.fix {
        if fixes.is_empty() {
            inform!("  Repairs         {}", paint.dim("nothing to fix"));
        } else {
            inform!("  Repairs         {}", paint.green(&fixes.join(", ")));
        }
    }
    Ok(())
}

fn cmd_where(cli: &Cli, paint: &Paint) -> Result<()> {
    let paths = DataPaths::discover(cli.data_dir.clone())?;
    let entries = [
        ("data directory", paths.root.clone()),
        ("data", paths.data()),
        ("backup", paths.data_backup()),
        ("history", paths.history()),
        ("session", paths.session()),
        ("lock", paths.lock()),
    ];
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "root": paths.root.display().to_string(),
                "data": paths.data().display().to_string(),
                "exists": paths.data().exists(),
            }))?
        );
        return Ok(());
    }
    for (label, path) in entries {
        let exists = if path.exists() {
            paint.green("exists")
        } else {
            paint.dim("missing")
        };
        println!("{:<16} {}  {}", label, path.display(), exists);
    }
    Ok(())
}

// -------------------------------------------------------------------- helpers

fn resolve_tasks(db: &Db, specs: &[String]) -> Result<Vec<TaskId>> {
    if specs.is_empty() {
        bail!("no task ids given");
    }
    specs
        .iter()
        .map(|spec| db.resolve_task(spec).map_err(|error| anyhow!("{error}")))
        .collect()
}

fn resolve_folder(db: &Db, spec: &str) -> Result<FolderId> {
    if let Ok(id) = db.resolve_folder(spec) {
        return Ok(id);
    }
    db.find_folder_path(spec)
        .ok_or_else(|| anyhow!("folder not found: {spec}"))
}

fn resolve_project(db: &Db, spec: &str) -> Result<ProjectId> {
    if let Ok(id) = db.resolve_project(spec) {
        return Ok(id);
    }
    db.find_project_by_path(spec)
        .or_else(|| db.find_project_by_name(spec))
        .ok_or_else(|| anyhow!("project not found: {spec}"))
}

fn resolve_tag(db: &Db, spec: &str) -> Result<TagId> {
    if let Some(id) = db.find_tag_path(spec) {
        return Ok(id);
    }
    db.resolve_tag(spec).map_err(|error| anyhow!("{error}"))
}

fn resolve_perspective(db: &Db, spec: &str) -> Result<PerspectiveId> {
    if let Some(perspective) = db
        .perspectives
        .values()
        .find(|perspective| perspective.name.eq_ignore_ascii_case(spec))
    {
        return Ok(perspective.id.clone());
    }
    db.resolve_perspective(spec)
        .map_err(|error| anyhow!("{error}"))
}

fn parse_sort(value: &str) -> Result<SortBy> {
    match value.to_lowercase().as_str() {
        "manual" | "none" => Ok(SortBy::Manual),
        "due" => Ok(SortBy::Due),
        "defer" => Ok(SortBy::Defer),
        "planned" => Ok(SortBy::Planned),
        "name" | "title" => Ok(SortBy::Name),
        "priority" => Ok(SortBy::Priority),
        "flagged" | "flag" => Ok(SortBy::Flagged),
        "estimate" => Ok(SortBy::Estimate),
        "created" => Ok(SortBy::Created),
        "completed" | "completed-at" => Ok(SortBy::CompletedAt),
        "due_flagged" | "due-flagged" | "due+flagged" => Ok(SortBy::DueFlagged),
        "tag" | "tags" => Ok(SortBy::Tag),
        "added" | "added-date" => Ok(SortBy::AddedDate),
        "changed" | "changed-date" => Ok(SortBy::ChangedDate),
        "dropped" | "dropped-date" => Ok(SortBy::DroppedDate),
        "review" | "next-review" => Ok(SortBy::NextReview),
        other => bail!("unknown sort: {other}"),
    }
}

fn parse_project_group(value: &str) -> Result<GroupBy> {
    let group = parse_group(value)?;
    if matches!(
        group,
        GroupBy::None
            | GroupBy::Project
            | GroupBy::Folder
            | GroupBy::DueDate
            | GroupBy::DeferDate
            | GroupBy::PlannedDate
            | GroupBy::NextReview
            | GroupBy::AddedDate
            | GroupBy::ChangedDate
    ) {
        Ok(group)
    } else {
        bail!("--project-group does not support {value}")
    }
}

fn parse_project_sort(value: &str) -> Result<SortBy> {
    let sort = parse_sort(value)?;
    if matches!(
        sort,
        SortBy::Manual
            | SortBy::Name
            | SortBy::Due
            | SortBy::Defer
            | SortBy::Planned
            | SortBy::NextReview
            | SortBy::Created
            | SortBy::AddedDate
            | SortBy::ChangedDate
            | SortBy::DroppedDate
    ) {
        Ok(sort)
    } else {
        bail!("--project-sort does not support {value}")
    }
}

fn parse_group(value: &str) -> Result<GroupBy> {
    match value.to_lowercase().as_str() {
        "none" | "manual" => Ok(GroupBy::None),
        "project" => Ok(GroupBy::Project),
        "folder" => Ok(GroupBy::Folder),
        "tag" | "context" => Ok(GroupBy::Tag),
        "tags_combined" | "tags-combined" | "tags" => Ok(GroupBy::TagsCombined),
        "completed" | "completed-date" => Ok(GroupBy::CompletedDate),
        "dropped" | "dropped-date" => Ok(GroupBy::DroppedDate),
        "added" | "added-date" => Ok(GroupBy::AddedDate),
        "changed" | "changed-date" => Ok(GroupBy::ChangedDate),
        "review" | "next-review" => Ok(GroupBy::NextReview),
        "due" | "due-date" => Ok(GroupBy::DueDate),
        "defer" | "defer-date" => Ok(GroupBy::DeferDate),
        "planned" | "planned-date" => Ok(GroupBy::PlannedDate),
        "flagged" | "flag" => Ok(GroupBy::Flagged),
        "estimate" => Ok(GroupBy::Estimate),
        other => bail!("unknown group: {other}"),
    }
}

fn parse_due_window(value: &str, at: chrono::DateTime<Utc>) -> Result<DueWindow> {
    let today = flowlist_core::time::local_date(at);
    if let Some(window) = query::perspective::window_from_keyword(value, today) {
        return Ok(window);
    }
    Ok(DueWindow::On(parse_stamp(value, at)?.local_date()))
}

fn parse_project_icon(value: &str) -> Result<IconSpec> {
    IconSpec::parse(value).map_err(|message| anyhow!(message))
}

fn parse_priority(value: &str) -> Result<Priority> {
    Priority::from_slug(&value.trim().to_lowercase())
        .or_else(|| {
            Priority::ALL
                .into_iter()
                .find(|priority| priority.label().eq_ignore_ascii_case(value.trim()))
        })
        .ok_or_else(|| anyhow!("priority must be low, medium or high"))
}

fn parse_completion(value: &str) -> Result<bool> {
    match value.to_lowercase().as_str() {
        "auto" | "last" | "last-action" => Ok(true),
        "manual" | "off" => Ok(false),
        _ => bail!("completion must be auto or manual"),
    }
}

fn parse_project_kind(value: &str) -> Result<ProjectKind> {
    ProjectKind::from_slug(value.trim())
        .ok_or_else(|| anyhow!("project kind must be parallel, sequential or single_actions"))
}

fn parse_project_status(value: &str) -> Result<ProjectStatus> {
    match value.to_lowercase().as_str() {
        "active" | "open" => Ok(ProjectStatus::Active),
        "on-hold" | "on_hold" | "hold" => Ok(ProjectStatus::OnHold),
        "done" | "complete" | "completed" => Ok(ProjectStatus::Done),
        "dropped" | "drop" => Ok(ProjectStatus::Dropped),
        other => bail!("unknown project status: {other}"),
    }
}

fn parse_tag_status(value: &str) -> Result<TagStatus> {
    match value.to_lowercase().as_str() {
        "available" | "active" => Ok(TagStatus::Available),
        "blocked" => Ok(TagStatus::Blocked),
        "on-hold" | "on_hold" | "hold" => Ok(TagStatus::OnHold),
        "dropped" | "drop" => Ok(TagStatus::Dropped),
        other => bail!("unknown tag status: {other}"),
    }
}

fn optional_stamp(
    value: &Option<String>,
    reference: chrono::DateTime<Utc>,
) -> Result<Option<Option<Stamp>>> {
    match value {
        None => Ok(None),
        Some(value) if value.eq_ignore_ascii_case("none") => Ok(Some(None)),
        Some(value) => Ok(Some(Some(parse_stamp(value, reference)?))),
    }
}

fn optional_stamp_value(
    value: &Option<String>,
    reference: chrono::DateTime<Utc>,
) -> Result<Option<Stamp>> {
    match value {
        None => Ok(None),
        Some(value) => Ok(Some(parse_stamp(value, reference)?)),
    }
}

fn split_parent_path(path: &str, explicit_parent: Option<&str>) -> (Option<String>, String) {
    if let Some(parent) = explicit_parent {
        return (Some(parent.to_string()), path.trim().to_string());
    }
    match path.rsplit_once('/') {
        Some((parent, name)) => (Some(parent.to_string()), name.trim().to_string()),
        None => (None, path.trim().to_string()),
    }
}

fn ensure_folder(store: &mut Store, path: &str) -> Result<FolderId> {
    ensure_folder_with_fullscreen(store, path, false)
}

fn ensure_folder_with_fullscreen(
    store: &mut Store,
    path: &str,
    fullscreen_reminder: bool,
) -> Result<FolderId> {
    let parts: Vec<&str> = path
        .split('/')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let last = parts.len().saturating_sub(1);
    let mut parent: Option<FolderId> = None;
    for (index, part) in parts.iter().enumerate() {
        let siblings = store.db().container_children(parent.clone()).to_vec();
        let existing = siblings.into_iter().find_map(|container| match container {
            ContainerId::Folder(id) => store
                .db()
                .folders
                .get(&id)
                .filter(|folder| folder.name.eq_ignore_ascii_case(part))
                .map(|_| id),
            ContainerId::Project(_) => None,
        });
        parent = Some(match existing {
            Some(id) => id,
            None => {
                let outcome = store.execute(CoreCommand::CreateFolder {
                    name: part.to_string(),
                    parent: parent.clone(),
                    position: ContainerPosition::End,
                    fullscreen_reminder: fullscreen_reminder && index == last,
                })?;
                let created = outcome
                    .created
                    .first()
                    .cloned()
                    .ok_or_else(|| anyhow!("folder was not created"))?;
                store.db().resolve_folder(&created)?
            }
        });
    }
    parent.ok_or_else(|| anyhow!("empty folder path"))
}

fn ensure_tag_chain(store: &mut Store, path: &str) -> Result<TagId> {
    let mut parent: Option<TagId> = None;
    for part in path
        .split('/')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let siblings: Vec<TagId> = match &parent {
            Some(id) => store.db().tag_children(id).to_vec(),
            None => store.db().tag_roots().to_vec(),
        };
        let existing = siblings.into_iter().find(|id| {
            store
                .db()
                .tags
                .get(id)
                .is_some_and(|tag| tag.name.eq_ignore_ascii_case(part))
        });
        parent = Some(match existing {
            Some(id) => id,
            None => {
                let outcome = store.execute(CoreCommand::CreateTag {
                    name: part.to_string(),
                    parent: parent.clone(),
                    status: TagStatus::Available,
                    location: None,
                    position: Position::End,
                })?;
                let created = outcome.created.first().cloned().unwrap_or_default();
                store.db().resolve_tag(&created)?
            }
        });
    }
    parent.ok_or_else(|| anyhow!("empty tag path"))
}

fn _settings_patch_example() -> SettingsPatch {
    SettingsPatch::default()
}

fn _repeat_example() -> Option<RepeatRule> {
    None
}

/// ANSI styling that respects `--json` and non-terminal output.
pub struct Paint {
    enabled: bool,
}

impl Paint {
    pub fn new(json: bool, color: ColorChoice) -> Self {
        use std::io::IsTerminal as _;
        let no_color = std::env::var_os("NO_COLOR").is_some();
        let enabled = !json
            && match color {
                ColorChoice::Always => true,
                ColorChoice::Never => false,
                ColorChoice::Auto => std::io::stdout().is_terminal() && !no_color,
            };
        Self { enabled }
    }

    fn wrap(&self, text: &str, code: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn bold(&self, text: &str) -> String {
        self.wrap(text, "1")
    }

    pub fn dim(&self, text: &str) -> String {
        self.wrap(text, "2")
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn red(&self, text: &str) -> String {
        self.wrap(text, "31")
    }

    pub fn yellow(&self, text: &str) -> String {
        self.wrap(text, "33")
    }

    pub fn blue(&self, text: &str) -> String {
        self.wrap(text, "34")
    }

    pub fn reverse(&self, text: &str) -> String {
        self.wrap(text, "7")
    }

    pub fn green(&self, text: &str) -> String {
        self.wrap(text, "32")
    }

    pub fn cyan(&self, text: &str) -> String {
        self.wrap(text, "36")
    }
}

#[cfg(test)]
mod tests {
    use super::is_broken_pipe_message;

    #[test]
    fn a_closed_stdout_is_recognised_as_a_clean_pipe() {
        assert!(is_broken_pipe_message(
            "failed printing to stdout: The pipe is being closed. (os error 232)"
        ));
        assert!(is_broken_pipe_message(
            "failed printing to stdout: Broken pipe (os error 32)"
        ));
        assert!(!is_broken_pipe_message(
            "failed printing to stdout: No space left on device (os error 28)"
        ));
        assert!(!is_broken_pipe_message("something else touched a pipe"));
    }
}
