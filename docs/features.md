# Feature checklist

Flowlist is built feature-first; visual refinement is an ongoing pass on top of a
working domain and GUI. This page tracks what is implemented and verified.

## Core and data

- [x] Rust workspace with a headless `flowlist-core` crate
- [x] ULID ids with prefix and short-suffix lookup
- [x] Normalized task/project/folder/tag/perspective model
- [x] Explicit sibling ordering for tasks, projects and folders
- [x] Nested projects inside folders, nested tags
- [x] UTC storage with local-time date buckets and date-only stamps
- [x] Sequential task children
- [x] Inline subtasks: children sit indented under their parent in every list,
      collapsed by default, with a disclosure that opens one branch.
      `za`/`zo`/`zc` fold the selected branch from the keyboard
- [x] Project types: parallel, sequential and single actions
- [x] Optional High / Medium / Low task priorities
- [x] Task and project attachments stored as referenced file paths
- [x] Fixed 63-icon project set covering work, home, people, health, travel,
      food, study, sport, nature, media, tools and nine currencies (dollar,
      rupee, euro, pound, yen, won, ruble, bitcoin, franc and lira); new
      projects start with the project icon
- [x] Restorable Trash with configurable auto-delete
- [x] Repeat rules: fixed/after-completion, due-again/defer-another, end date,
      end count, completion counter, hourly and minute intervals, and monthly
      patterns for the nth weekday or the last weekend day. Sub-day rules need
      a clock time on the due or defer anchor; a date-only task is rejected
      with **Add a time to the due date first** or **Add a time to the defer
      date first**, naming the date the rule actually uses.
- [x] Auto-incrementing repeat titles: the last number in a title moves on
      with each occurrence (“Week 3” becomes “Week 4”), stopping at the rule's
      end date or count
- [x] Series-aware deletion: deleting a repeating task asks whether this
      occurrence or the whole series goes to Trash, in one undoable step
- [x] Daily routines: habits that expect several checks on every scheduled
      day (“brush teeth” 3×, “shower” 2×). Checks are stored bucketed by
      local date, a new day starts empty on its own, and progress, completion
      and streaks (unscheduled days neither count nor break a streak) are
      derived in `flowlist-core`, along with the best streak and the 30-day
      completion counts the panel shows. Weekday mask, start/end dates and
      pause/resume included; every check is an undoable command
- [x] Pomodoro timer in the library: focus / short-break / long-break cycle
      with configurable lengths, cycles-before-long-break, auto-start
      switches and a phase-end notification switch, an optional linked
      task, and pause/resume/skip/stop/reset. Only transitions write to
      the library — the countdown itself is derived from the stored end
      time, so the GUI, island, CLI and MCP always agree, and a running
      phase schedules its end-of-phase alert with the system (macOS keeps
      it pending after the app quits; pausing or skipping rebuilds it)
- [x] Checklist items with add/edit/reorder/delete and progress counts
- [x] Checklist copied unchecked when a repeating task spawns
- [x] JSON persistence with atomic writes, backups and schema migration
- [x] Cross-process lock, revision polling and reload
- [x] Persisted undo/redo snapshots (80 states)
- [x] Validation and `doctor --fix`
- [x] TaskPaper and full-JSON import/export
- [x] Merge import reconciles tags/containers by path
- [x] Search across tasks, notes, checklist steps, projects, folders, tags and
      perspectives
- [x] Fuzzy list search with a **This view** / **Library** scope (`⌘⇧F`),
      ranked by relevance
- [x] Library statistics and review scheduling
- [x] Settings → About checks the latest GitHub release and can download,
      stage and install it beside the running bundle, then relaunch.

## Perspectives and queries

- [x] Inbox (tasks with no project and no schedule; a due or defer date
      files the task into Today or Forecast instead)
- [x] Routines (today's routines with one clickable dot per expected check,
      streaks, pause/resume and delete; other routines listed below)
- [x] Pomodoro (the full timer panel: countdown, cycle dots, linked task,
      start/pause/resume/skip/stop/reset and cycle setup steppers)
- [x] Today (due or planned today plus overdue; deferred-to-today work joins
      the day, a Past plans group carries slipped plans, and one Hide past chip
      drops both carried-over groups. A clear day shows a calm “Nothing planned
      or due today” message)
- [x] Projects
- [x] Forecast (Past / overdue / today / tomorrow / later / next month and
      later; Due, Defer and Planned are independent, so one task can appear on
      several days. The collapsed strip has Past and Future end tiles; the far
      horizon starts folded, and a Planned chip hides planned-only rows)
- [x] Flagged
- [x] Review (a compact month grid beside the queue marks each day with the
      projects coming up for review, as icons and a count; clicking a day
      filters the list, dragging a project onto a day reschedules its review,
      and the panel resizes, collapses to a summary strip, and hides on a
      narrow window)
- [x] Tags
- [x] Completed
- [x] Archive (archived projects in folder sections, with Reopen
      and a guarded Delete that Undo can restore)
- [x] Changed (recently edited and still open, configurable window)
- [x] Attachments (open tasks with file paths)
- [x] Nearby (location + radius)
- [x] Trash (restore, delete forever, auto-empty)
- [x] Priority rows and a global priority filter
- [x] Custom saved perspectives with JSON filter trees, including a
      full-screen reminder filter that follows project and folder marks
- [x] Descriptions and glyphs for saved views: an editable description under
      the title and a tabbed icon card that searches named icons and emoji
- [x] Pinned saved views: pinned views sort to the top of the SAVED section
      and can keep the pin mark, take a named icon, or use an emoji chosen from
      a tabbed, searchable icon card. Saved views also carry a one-line
      description editable in the editor. A shipped **Running tasks** view
      collects started work that is not due yet; it is editable and deletable
      like any other saved view
- [x] Hide empty custom views option: a saved view leaves the sidebar until
      its filter matches again
- [x] Availability: available, deferred, blocked, completed
- [x] Sorting: manual, due, defer, name, flagged, estimate, created, completed
- [x] Grouping: project, folder, tag, due, defer, flagged, estimate
- [x] One **View** popover with Sort, Group and Layout tabs, each listing
      every option instead of cycling, with **Default** meaning the view's
      natural order/grouping
- [x] Header order Available → View → Priority: Available is a toggle, View
      and Priority are chevron dropdowns, Priority is a checkbox multi-select
      list hidden in a Priority view, and Completed appears only where a view can
      show finished work.
      The Sort and Group tabs use two columns, so no list needs scrolling.
- [x] Default row layout in Settings → Appearance: choose Fluid or Columns
      for views that have never picked their own, or turn on **Use one layout
      for every view** to share mode, density, fields, columns, order, widths
      and pins everywhere. Button titles moved to Appearance as well.
- [x] Always-show column pins with auto-hide: unpinned columns that would be
      squeezed below their readable width drop from the right and return when
      the pane widens; user-hidden columns stay hidden.
- [x] Per-view Layout tab: Fluid or Columns rows, Comfortable or Compact
      density, hideable fluid fields (project, dates, tags, estimate,
      checklist, attachments, repeat, flag) and optional columns (Project,
      Tags, Due, Flag, Defer, Planned, Estimate, Subtasks). The title,
      completion circle, subtask chevron and drag targets always stay, column
      widths fit the window and inspector, and every choice is remembered per
      view. The Columns header drags to reorder with a marked landing edge,
      the cell divider drags to resize, and each row has a draggable divider
      before its first column but none after its last. Widths scale with the
      pane as the inspector opens and closes. Headers and values, including
      dates, are centered, the header stays fixed while the list scrolls, and
      clicking a header highlights its column. The Due, Defer, Planned and
      Flag cells edit in place, and the Subtasks cell opens the inspector's
      Subtasks tab when the inspector is open. The Flag cell centres its glyph
      with or without a chevron, and long lists show a thin overlay scrollbar
      after any scroll. The thumb keeps the pointer offset while dragging, a
      track click jumps, and the bar blocks clicks and drags from reaching the
      rows behind it, while the wheel still scrolls the list.
- [x] First Available filter (only the next actionable row)
- [x] Per-perspective sort, grouping, completed and availability memory
- [x] Separate light and dark main-window backgrounds with a shared opacity

## CLI

- [x] `add`, `list`, `edit`, `done`, `remove`, `mv`, `convert`
- [x] `trash` list / `--restore` / `--delete` / `--empty`
- [x] `--priority` on add/edit/list, `--kind`/`--icon` on projects and
      `--attach`/`--clear-attachments` on tasks and projects
- [x] `--changed` and `--attachments` on `list`
- [x] `--archive` on `list` for archived projects
- [x] `checklist list|add|set|move|remove`
- [x] `routine add --times N --days daily|weekdays|weekends|mon,tue…`,
      `routine list [--today]`, `routine check|uncheck|set|edit|delete`
      (checks per day, weekday mask, start/end, pause/resume)
- [x] `pomodoro status|start [--task]|pause|resume|skip|stop|unlink|reset
      [--all]|tick|config --focus/--short/--long/--cycles/--auto-start-*/
      --notify-on-end`
- [x] `tag add|remove|set`, `tags`
- [x] `project add|list|status|review|edit|archive`
- [x] `folder add|list|rename|remove|archive`
- [x] `perspective add|edit|list|remove`
- [x] `settings` read and `settings set KEY=VALUE` for library defaults
- [x] `--fullscreen`/`--no-fullscreen` on tasks and projects, `--step-mode`
      for parallel/sequential/one-off steps
- [x] `review`, `review done`
- [x] `search`, `stats`, `where`
- [x] `export`, `import`, `doctor`
- [x] `undo`, `redo`
- [x] `--json` for every command
- [x] `FLOWLIST_HOME` / `--data-dir`
- [x] Headless build with `--no-default-features`

## MCP server

- [x] Stdio JSON-RPC transport
- [x] Modern `2026-07-28` lifecycle and legacy `initialize`
- [x] Task tools: capture/add/get/update/complete/delete/move/convert/tags/list
- [x] Trash tools: list/restore/purge/empty
- [x] Priority, attachment, full-screen reminder and step-mode fields on task
      tools; `kind`, `icon` and full-screen reminders on project tools
- [x] Checklist tools: list/add/update/delete/move
- [x] Routine tools: list/create/update/check/set-checks/delete, with today's
      progress and streak in every result
- [x] Pomodoro tools: `pomodoro_status` and `pomodoro_control` (start with an
      optional linked task, pause, resume, skip, stop, unlink, reset, tick
      and configure)
- [x] Project tools: list/create/update/status/archive
- [x] Tag tools: list/create/update/delete
- [x] Folder tools: list/create/rename/move/delete
- [x] Perspective tools: list/create/update/delete
- [x] Settings → Appearance → Layout: column header and value alignment (left,
      centre, right) for the Columns layout, stored in the library and shared by
      every client.
- [x] Settings tools: get/update library defaults
- [x] `planned` and full JSON `filter` on `list_tasks`
- [x] Review list and complete
- [x] Search, stats, library info
- [x] Undo/redo
- [x] JSON/TaskPaper import/export
- [x] `structuredContent` and read-only library resource

## GUI

- [x] Full-height glass window with a blended header, persistent sidebar
      and optional inspector. The macOS traffic lights show over the header by
      default and Settings → Appearance can hide them (`W` toggles them while
      that section is open); the header reserves room for them when they are
      visible. It shows the app name, a search field and an **Add task** button
      with a plus icon, which focuses capture from any view.
- [x] Routines panel: check dots for the viewed day (today, or a past day
      stepped to with ‹ › / `[` `]` to backfill a missed check; click a dot
      to set the count up to it, click the last filled dot to step back),
      an inline new-routine form with a checks-per-day stepper, an inline
      editor per routine (title, notes, checks a day, weekday chips and
      start/end bounds in one undoable save), pause/resume/delete per row,
      and each row's best streak, 30-day completion and a 14-day strip.
      Keyboard: `j`/`k` move, `space` checks, `backspace` steps back, `e`
      edits, `t` returns to today
- [x] Pomodoro panel: large countdown with progress bar and cycle dots,
      phase controls, “focus on the selected task” (also a **Focus** button
      in the task inspector), setup steppers for focus/short/long lengths,
      sessions per long break, auto-start switches, a phase-end
      notification switch and one-click presets (Classic 25/5, Deep 50/10,
      Sprint 15/3, Ultradeep 90/20). `space` starts/pauses and `s` skips
      from the keyboard. The status bar shows the running phase and
      remaining time and opens the panel on click
- [x] Side island: a floating pill pinned to the left or right screen edge
      (header panel button, off by default, remembered per device) showing
      the countdown, routine totals and today's count. Clicking it expands
      the card — pomodoro controls, today's routine dots, the next due task
      — and moving the pointer away collapses it again; the side can be
      flipped from the card itself
- [x] Back and forward arrows sit beside the app name in the title bar and
      walk the views the window came through (`⌘[` / `⌘]`). Going from the
      Archive to a project and pressing back returns to the Archive; a new
      view drops the forward trail, and a vanished project is skipped instead
      of leaving a dead arrow. The arrows dim at the ends of the history.
- [x] Content header layout: the view title and the View/Available chips share
      one row, while a saved view's description sits on its own row; built-in
      views carry no subtitle and skip the row. A view name that cannot
      fit beside the controls is omitted instead of clipped. Search lives in
      the title bar at every window width, centered on the content pane with
      the inspector's column always reserved (so it stays put when the
      inspector toggles), and a × that clears the query. The title-bar theme (palette) icon is gone
      while its keyboard shortcuts remain.
- [x] Sidebar rows give their full width to the name. Rename, delete, project
      status and tag location live in the right-click menu, so no pencil or ×
      ever competes with the name. Long sidebar and review-card names end with
      an ellipsis, and the inspector wraps the full project name instead of
      truncating it. Library project rows carry the same boxed count as
      perspectives, aligned with the folder icon and the name. Once a project
      has work but nothing open, that count disappears; opening the project
      says “All caught up — no active tasks.” A new project keeps its 0 until
      it has a task.
- [x] Sidebar tags sort by live work, busiest first, then name ignoring case
      with the id as a stable tie-break. Nested tags follow the same rule inside
      their parent, and completed tasks do not lift a tag up the list.
- [x] Sidebar folders indent what they contain: subfolders and projects step
      right once per nesting level, and an empty folder shows “Empty” aligned
      with the names. Root-level projects keep their usual position. Folders
      launch folded, so a fresh window is quiet; clicking a folder name opens
      its view, while its chevron alone unfolds or folds the tree.
- [x] A folder's badge counts the projects under it that still want work: an
      open project whose tasks are all ticked, or a closed project, no longer
      inflates the number. Nested folders roll their live projects into their
      parent's badge, so the count reflects active work at any depth. Rows show
      their own name, with indentation carrying the path.
- [x] Rail sections fold from their headings. Perspectives stay as the fixed
      backbone, while Priorities, Library, Saved and Tags collapse without
      touching the view. The heading's chevron sits at the right edge and
      only appears while the pointer is on that heading, so a resting rail
      reads as calm labels. Keyboard focus and Settings both respect a folded
      or hidden section.
- [x] Projects in Forecast: project rows on their own due, defer and planned
      dates above the day's tasks, with status, progress and click-through.
- [x] Forecast month calendar above the list: Monday-first grid, previous /
      Today / next controls, an accent circle for today, tinted event pills,
      and `+N more` when a day overflows. One full-width month is shown, so
      the cells never stretch into empty slabs. Clicking a date filters the
      list to that day; click again or press `\` to clear, with `[`/`]` day
      steps and `{`/`}` month steps. A chip in the content header hides and
      restores the calendar, remembering whether it was the week strip or the
      full month; hiding clears any picked day so the list returns to the full
      agenda. While a day is picked, the header count names it — “1 task for
      23 Nov” — and returns to the plain “3 tasks” when cleared. A chevron
      beside the month name folds the full month to a
      Monday-first current-week strip (forward-only paging, day counts, a
      selected day that clears on a second click), and the strip's chevron
      opens the full month again.
      Dragging the full grid's bottom grip (or `-` / `=`) changes its height;
      the visibility, mode, week and height are saved with the session. Chips
      drag onto a day to reschedule through the ordinary command, so the move
      is undoable. The Forecast list keeps the normal task routes.
- [x] Sidebar perspectives, Trash, priority rows, custom perspectives and
      project/folder/tag trees. Badges count shown tasks only, so Trash never
      inflates another perspective.
- [x] Task rows describe themselves with the drawn icon set instead of emoji:
      a clock for a future defer date, a tick for checklist progress and the
      repeat glyph for a recurrence, so the metadata matches the rest of the
      chrome.
- [x] Content list with grouped rows, progress indicators and inline status
- [x] Quick Open (`⌘O`): one navigation palette for perspectives, folders,
      projects, tags and priorities, with live filtering, keyboard selection
      and a scrolling result list that stays inside the panel
- [x] Header titles under the icon buttons, with a Workflow
      setting to hide them. Search keeps only its placeholder.
- [x] Focus-aware sidebar counts for task perspectives, Inbox, folders,
      projects and saved views
- [x] Focus mode: scope every perspective, search, Forecast calendar and
      project dashboard to one or more projects/folders. Cmd-click selects
      sidebar rows; right-click a selected row to focus, change project status
      or delete the selection. A banner below the title bar clears focus, the
      header eye ends or restores it, Settings can hide the banner, and the
      sidebar dims outside the branch
- [x] Task capture with quick-entry syntax
- [x] Multi-select, range select, keyboard navigation
- [x] Batch task editing: project, tags, defer/planned/due, priority, flag and
      estimate apply to every selected task as one undo step
- [x] Full notification model: per-type defaults for Defer, Planned, Latest
      Start and Due; per-item remove/restore; relative alerts; absolute custom
      notifications; project and action-group schedules; CLI/MCP access.
      Per-date floating/fixed time zones are still a date-model gap.
- [x] Collapsible Properties sections: Title, Action, Notes & Attachments,
      Dates, Repeat, Tags and Notifications, plus the project sections.
- [x] Repeat controls with one editable interval box, a
      minutes/hours/day/week/month/year dropdown, a Sunday-to-Saturday weekday
      strip, dropdowns for **Repeat on**, **Schedule the next**, **Repeat
      from** and **Ends**, a typed **After** count, and a plain-language
      summary, plus a Review section with Next Review, cadence and Last
      Reviewed. The **Repeat on** choices spell out **Same date**, **1st
      Monday** through **5th Monday**, or **Last weekend day**.
- [x] Single-task inspector tabs: **Properties** and **Subtasks**.
- [x] Sheets show Save only; Escape still cancels.
- [x] Calendar events in Forecast, read-only from macOS Calendar, in their own
      Settings section with permission handling, per-calendar show/hide
      switches, agenda interleaving, month-grid chips and week-strip counts.
- [x] Forecast due-only mode, hiding defer-only and planned-only entries.
- [x] Settings reopens at the size it was last dragged to.
- [x] One Notifications section with an Add Notification menu and a per-row
      full-screen reminder checkbox; the separate Alerts text field is retired.
- [x] Tag chips in their own section, with a `+` add control.
- [x] Empty inspector sections start folded and populated ones start open.
- [x] Forecast tag and flagged undated actions: a designated tag and an
      optional Flagged section above the usual Forecast buckets
- [x] Complete/reopen, flag/unflag, delete, undo/redo and post-delete focus
- [x] Trash restore / delete forever, with retention set in Settings, plus a
      **Select all** button and `⌘A` for one-step restore or purge
- [x] Priority dropdown in the inspector and a priority filter in every view
- [x] Inline title/notes/tag/project/date/estimate/repeat editing. `Tab` and
      `Enter` save the current field and move to the next; a failed validation
      keeps the editor open, and `Enter` on the last field ends the session.
      A first-time task stays a draft (with its Delete/Complete actions hidden)
      until that whole field session ends.
- [x] Rich notes: the inspector renders a Markdown subset — headings, bold,
      italics, strikethrough, underline, inline code, lists, quotes and inline
      images —
      while notes without markup keep the plain-text view. The inspector is a
      capped read-only preview with **Open full view**; all writing happens in
      a centered, opaque, borderless editor with **Edit** and **Read** modes,
      a **Preview** chip left of them that remembers its last choice,
      adjustable persisted text size, word/character counts, reading time,
      Cancel and Done, and local
      note Undo/Redo (`⌘Z` / `⌘⇧Z`). Toolbar icons carry their titles underneath;
      nested lists, strikethrough and underline render in the preview. Lists
      indent one step at the top level, and nested numbered levels restart at
      letters then roman markers. Settings → Workflow has separate switches for colored
      notes, colored inspector Markdown and **Add files from notes to
      Attachments**; with the last one off, note files stay out of Attachments
      while inline images still render. Long notes and images are capped in
      the inspector, and the inline editor keeps a fixed height with scrolling;
      only the expanded editor shows the whole note and its images. Enter continues lists and quotes, Up/Down move between lines
      without losing the column, Tab indents, and the usual Markdown
      shortcuts format. Notes stay a plain Markdown string in the
      shared model. Images and links stay in Attachments; a single pasted link,
      existing file path or copied image attaches to the open item, and images
      also insert an inline reference.
- [x] Rename sheets select the whole name when they open, so typing replaces
      it and one Backspace clears it. Clicks and drags inside sheet fields
      place the caret or select a range with the mouse.
- [x] Planned dates: a third date beside Due and Defer that never changes
      availability. The inspector has a Planned calendar field, quick capture
      accepts `planned:` / `plan:`, Forecast shows Planned Today and planned
      days, Today includes planned-today tasks, slipped plans persist in Past,
      saved views can filter by Planned window, and sorting, grouping, CLI and
      MCP understand it. Projects carry a planned date and actions inherit it
      through parent actions; a task or parent action overrides it.
- [x] Date marks: Defer, Planned and Due carry distinct
      icons (turning arrow, signpost, clock-on-calendar) on task rows and
      inspector labels, with hover tooltips.
- [x] Calendar icons on the inspector's Defer, Planned and Due fields open a two-step
      picker. The first step is a month calendar: a clicked day is applied
      through the normal command layer (so it is undoable), an existing time
      of day survives a date change, and Today, Clear, month arrows, arrow
      keys, Enter and Esc all work. An All day / At time switch decides whether
      the chosen day carries a time; an all-day pick commits at once, while a
      timed one opens the second step. That step is an Android-style clock
      face: the hour comes first and picking one advances to minutes, the
      digital hour/minute readout and the AM/PM chips switch what is being set,
      and Back returns to the calendar. Done (or Enter) writes the timed stamp.
- [x] Inspector with checklist add/toggle/rename/reorder/delete and progress
- [x] Task subtitle type chips (parallel/sequential action groups)
- [x] Attachments in the task and project inspectors: add file paths and
      website links, open either, remove, plus a paperclip (or link) count
      badge on rows and the shared Attachments perspective
- [x] Convert a task and its subtasks into a project in one undo step
- [x] Project icon picker collapsed behind the current icon button in the
      inspector and New Project sheet, with the chosen icon in the sidebar
      and dashboard
- [x] Project and tag autocomplete: prefix-first `Folder / Project` and
      `Parent / Child` paths, `↑`/`↓` to highlight, `Tab` or click to accept.
      The project list opens only after typing; an unknown path asks before
      creating the project
- [x] Things 3-style quick capture (`⌃⌥Space`): a compact square-cornered
      floating panel opens in the middle of the screen over whatever is in
      front, without moving the main window's view, selection or scroll. It
      previews the parsed title and destination, files plain text into the
      Inbox, files an explicit `::Project` into that project, schedules a
      `due:` / `defer:` capture into Today or Forecast, and records a
      `planned:` date without changing availability. The panel stays above
      normal windows when another app comes forward, closes on `Enter`, stays
      open on `⇧⏎`, reveals the new task on `⌘⏎`, and every capture is undoable
      from the main window
- [x] Task progress badge for checklists
- [x] Drag/drop tasks into projects, tags, parents and sibling positions
- [x] Drag/drop projects into folders; drop one on the LIBRARY heading or on
      empty space under the tree to move it back to the root. The row or
      heading under the pointer highlights during the drag, and the list
      repaints as soon as the drop lands. The move is undoable like any other
      command; dropping a project where it already sits does nothing
- [x] Project dashboard with progress, status, review info and project type
- [x] New project/folder/tag/perspective modals (`⇧⌘N`, `⌥⌘N`,
      `⌃⌘N`, `⇧⌘P`). The New Project sheet carries a Review every (days)
      field pre-filled from the library default, so each project can keep its
      own cadence; the review line in the project banner and inspector opens
      the same value for later edits.
- [x] Removing an attachment asks first and leaves the file on disk; Undo
      restores the row.
- [x] Image and PDF attachments preview inside the window, with PDF page
      stepping, and `o` still opens the file externally.
- [x] Due reminders through macOS UserNotifications, with date-only tasks at
      09:00 and a 30-day horizon. The permission is requested on enable; an
      ad-hoc build shows the signing requirement, while an Apple Development or
      Developer ID signature enables delivery.
- [x] Full-screen reminders are opt-in per task, project or folder. Marking a
      task (or a parent, project or folder above it) opens a borderless
      screen-sized reminder when it comes due while Flowlist is running, with
      Complete, Snooze, Open task and Dismiss. An optional setting pauses system
      media while the reminder is on screen and resumes it on close; macOS
      requires Device control and data access for it. Quick capture accepts
      `fsr:1h30m` or `fsr:2d` (and bare `fsr` to follow due), and the
      project/folder sheets carry the mark at creation. Multiple reminders
      due together offer **View all**, which opens a temporary Full-screen
      list. It is not a sidebar perspective. A
      mark without a due or explicit reminder time is ignored.
- [x] Mac backgrounds: a background sits behind the main window with one
      opacity choice; a Settings toggle reveals separate light and dark
      pickers. The reminder background has the same optional split. The
      full-screen reminder has its own backdrop: six
      theme-synced abstract styles (Aurora, Dunes, Halo, Mesh, Tide, Ember)
      with visual previews, a Match-theme default, or a separate background with
      its own opacity.
- [x] Full-screen reminders can follow the due date and time or carry their
      own reminder date and time. The inspector (Mac) and task editor
      (Android) expose both choices, the picker is disabled while matching
      due, and “Send full-screen test” opens the reminder screen directly.
      Snooze length is 15, 30 or 60 minutes. On the Mac reminder, **S**
      cycles the length, **Enter** snoozes and **⌘Enter** completes.
      Reminder timestamps earlier than now are refused.
- [x] Releases ship a drag-to-Applications DMG beside the updater's zip.
- [x] The plus opens the capture panel over the window (the global shortcut
      stays screen-centered), the toast follows the visible middle pane, and
      inspector boxes sit on a solid surface with visible rounded borders.
- [x] Rich custom-perspective editor laid out like settings: labelled filter
      and layout rows that each open a menu of every value, a live match count,
      an explicit Clear filters, and unknown CLI conditions kept and counted
- [x] Per-project completion mode: an inspector switch decides whether the
      last completed action marks the project Done or leaves it active with the
      tick badge. Single-action lists stay manual.
- [x] Focus-aware rail counts for Inbox, priorities, tags, folders, projects
      and saved views, with out-of-focus tags dimmed.
- [x] Stalled projects have no rail badge; the project pane says “All caught
      up — no active tasks,” offers Mark done, and shows a Completed (n)
      shortcut with completed roots under their own heading. Projects with no
      dates show an Update project prompt in the Dates section.
- [x] On Hold projects show a pause marker, dim every task and subtask, and
      reject completion until the project is active again.
- [x] Projects carry an archive flag with an inspector icon and context-menu
      action; folders can archive all their projects. Settings → Workflow
      controls whether Done/Dropped archive automatically, otherwise they stay
      visible with a tick or ×. Archived projects and their actions leave the
      active perspectives, counts and reminders, while the Archive keeps them.
- [x] Empty saved perspectives leave the rail slot blank instead of showing a
      tick, and the first-use focus eye explains how to start a focus while
      restoring the last one afterwards.
- [x] Perspective editor polish: Simple-only text and estimate fields sit
      below the Simple/Comprehensive tabs; the None-conflict warning appears
      only on Comprehensive and only for a real sibling overlap; the review
      interval stepper glyphs are centred shapes.
- [x] Project-organized saved views: matching projects group by folder,
      project, due, defer, planned or review date, added or changed date, with
      their matching actions nested under each project. Project sorting covers
      name, dates and library order.
- [x] Rename project/folder/tag/perspective (`⌘R`, or Rename in the row's
      right-click menu); the menu also carries delete, status and location
- [x] Right-click any sidebar row for open/rename/delete, project status,
      tag location, new child items and Empty Trash
- [x] Tag locations from the sidebar (`⌖`) or `⇧L`: search for a city, address
      or place, or enter coordinates under Advanced, with validation and clear.
      A new tag has General and Geotag tabs; Geotag keeps the name and a live
      place search in one card, and any located tag can be set as home (⌂ in
      the rail) so Nearby measures from it
- [x] Nearby ranks tasks by the distance between the library and tag locations
      and shows them on a MapKit snapshot beside the list. One pin per located
      tag carries its nearby-task count; clicking a pin selects the tag and
      centres the map, clicking a row does the same, and Recenter returns to
      the library location. The map auto-fits the pins within the radius, has
      zoom controls, drag-to-pan over an overscanned snapshot, follows the
      app's light and dark appearance even when macOS uses the other one, and
      falls back to distance rings when offline. The
      map carries a floating place search bar and a status panel with the
      counts and All places; Full map lives in the view header and the map's
      right edge keeps only zoom. All places drops the radius, orders places by
      distance, lists every located task and fits one map
      across continents; a zoom burst waits for one snapshot, painted views are
      cached, and fast snapshots earn a wider preload margin. No location
      permission is requested; the location stays manual.
- [x] Delete folder/tag/perspective/project from the sidebar (`⌘⌫` or `dd`);
      projects and tags ask first, deleting a project moves its tasks to Trash,
      and every delete is undoable
- [x] Forecast badge can count only due items, ignoring planned and deferred
      work (Workflow settings)
- [x] Edit project from the sidebar context menu (name, notes, defer, planned
      and due dates, review cadence, type, icon) and edit a folder's name
      without leaving the rail
- [x] Project date inheritance: project defer gates availability, project due
      caps action deadlines, and action/parent dates can only be later or
      earlier respectively. Effective dates drive Today, Forecast, overdue,
      filters, grouping, sorting, badges and the task inspector
- [x] Strict date validation: contradictory task dates cannot be saved.
      Moves and project assignments ask first and adjust the stored dates in
      one undoable step; direct date edits stay open with an inline message;
      project date changes ask before clamping existing tasks. Same-day times
      are allowed, and Forecast orders a project’s own tasks first under a
      separate Tasks label
- [x] Inherited date labels in the task inspector: “Defer with project”,
      “Planned with project”, “Due with project” and the parent equivalents
- [x] Deleting a folder asks first: nested folders, their projects and every
      task inside move to Trash with it, the sheet names the folder and counts
      its projects, and one Undo restores the whole tree. The × button, the
      right-click menu and the sidebar's `⌘⌫` / `dd` share the confirmation.
- [x] Folder rows drag like projects: drop one on another folder to nest it,
      or on the LIBRARY heading or empty rail space to move it back to the
      root. A folder cannot be dropped into itself or its own subtree, and a
      drop is one undoable move.
- [x] Project status management (active/on hold/done/dropped)
- [x] Import modal (JSON or TaskPaper, merge or replace)
- [x] TaskPaper clipboard export (`⇧⌘E`)
- [x] Settings is a sectioned sheet: Appearance, Sidebar, Workflow, Nearby,
      Trash, Mobile and About sit in a fixed rail beside one scrolling pane, with `⌘1`–`⌘7`
      as the keyboard route. The Sidebar section chooses which rail sections
      appear and which ones carry count badges; the quiet default shows every
      section but only numbers the Library (and Today, which always carries its
      day count), so a one-task library does not look busy. The choice is
      library-wide and survives a relaunch.
- [x] Plain accent colours, kept to the Plain family. Nine curated preset
      pairs carry a light and a dark tone, so one choice keeps its character
      in both modes. A saturation/brightness square and hue strip edit the
      appearance on screen separately, keys `1`–`9` pick a preset, and a
      system eyedropper samples any pixel on screen (the background included).
      Every custom tone is luminance-clamped to preserve the 4.5:1 contract
      for accent text and primary-button labels. Escape restores the accent
      pair the sheet opened with; Save persists both tones in the library
      session.
- [x] Session persistence: view, selection, inspector, sort, grouping,
      per-view options, per-view priority filter, First Available, theme,
      Plain's accent pair, follow-system, vim mode and window size
- [x] Eleven theme families — Plain, Paper, Mist, Catppuccin, Nord, Gruvbox,
      Dracula, Tokyo Night, Vesper, Graphite and Midnight — each with a light
      and a dark palette, chosen in Settings or with the title-bar moon/sun
      button, `⌘T` / `⇧⌘T` / `⌥⌘T` (`⇧T` in vim mode). Plain opens on a pure
      white reading surface in light mode and a near-black one in dark mode,
      and is the first-run default. Clicking a swatch or appearance chip
      previews it on the live window; Esc puts back the theme the
      sheet opened with, and Save keeps the new one. Plain also carries the
      accent presets, custom picker and eyedropper; the other families keep
      their own accent as part of their identity.
- [x] Android backgrounds: the main window can show a custom background with
      its own opacity. Twelve ambient gradients, one tuned for each theme
      family, live on the full-screen reminder instead, with **Match theme**
      and free choice regardless of theme. The reminder can also use the
      background with a separate opacity.
- [x] Follow-system appearance: keep the theme family, take light/dark from
      the macOS window appearance. A manual light/dark switch turns this off so
      the chosen mode is not reverted on the next frame.
- [x] Blurred sidebar, inspector, header and status bar over an opaque reading
      surface. The window's `NSVisualEffectView` uses the
      `.underWindowBackground` material and is pinned to the palette's
      light/dark appearance, so a dark theme never inherits a light material
      from macOS. The sidebar and inspector run a vertical wash between two
      tint stops; the header and status bar use the flat glass tint so the
      chrome does not ramp from left to right.
- [x] Embedded SVG icon set with a shared grid, stroke and alignment
- [x] Keyboard help (`?`)
- [x] Toasts retire after a few seconds and dismiss on click

## Packaging and quality

- [x] `scripts/package.sh` builds `dist/Flowlist.app` with an icon,
      validated `Info.plist` and an ad-hoc signature
- [x] `scripts/make-icon.sh` draws and packs the app icon
- [x] `scripts/perf-check.sh` generates large libraries and times the CLI
      query paths
- [x] Cross-process tests spawn the real binary and verify reload in both
      directions
- [x] `scripts/gui-smoke.sh` drives the mouse-only New project and perspective
      context-menu flow with CoreGraphics events, and `scripts/gui/forecast-probe.sh`
      covers the Forecast calendar's fold, day filter and drag-to-resize
- [x] Accessibility pass: tooltips on every icon-only control, keyboard routes
      for hover-only actions, documented GPUI limitation
- [x] Packaging, performance, accessibility and GUI automation docs

## Deliberate design decisions

- Checklist items are not tasks. They have no project, dates or tags and do not
  appear in perspectives.
- Project deletion is expressed as the `Dropped` status, matching the CLI and
  MCP model; folder and tag deletion are explicit and undoable.
- Ids are ULIDs, not sequential integers, so they remain stable across sync and
  merge imports.
- The GUI, CLI and MCP server never maintain separate copies of the library.

## Interaction model

### Vim keybindings across the whole app

Vim mode is a first-class input layer for the entire GUI, not a per-screen
shortcut set.

- Normal mode is the default outside text fields. Text fields keep native
  editing; `Esc` returns to normal mode.
- Motions work in the content list, sidebar, inspector, forecast, review,
  nearby, completed and custom perspectives: `h`/`j`/`k`/`l`, `gg`/`G`,
  `Ctrl-d`/`Ctrl-u`, and numeric counts such as `3j`.
- Actions share one grammar everywhere: `x` complete, `o`/`O` new task below or
  above, `dd` delete, `yy` yank, `p` paste, `u`/`Ctrl-r` undo/redo, `r` rename,
  `i` inspector, `/` search with `n`/`N` match cycling, `Enter` open or edit.
- Sidebar: `j`/`k` move between perspectives and entities, `l` expand, `h`
  collapse, `Enter` open, `r` rename or edit, `⇧L` set a location. Inspector
  and checklist panes use the same motions.
- Existing macOS shortcuts stay available, and the help card plus README list
  both maps. A settings toggle disables vim mode for users who prefer arrows.

### Delayed tooltips for icon-only controls

- One reusable tooltip component that stays hidden for three seconds
  after hover begins. Clicking the button mutes its tooltip until the pointer
  leaves; hovering again later shows it normally.
- Applied to all icon-only controls: completion circles,
  flag toggles, checklist add/toggle/reorder/delete, project status chips,
  disclosure arrows, toolbar and modal close buttons.
- Tooltips name the action and show its shortcut where one exists, for example
  "Rename (⌘R)" and "Delete (⌘⌫)".
- Tooltips never cover the row they describe. Mouse-only controls also have
  keyboard routes (`r` and `⇧L` in the sidebar).
- [x] Visual design pass: row actions stay hidden until hover, every empty
      view shares one illustrated halo, counts read as prose (`1 task`,
      `6 tasks`), menus, the toast and sheets fade in over 120 ms, and theme
      swatches preview each family as a miniature window. Plain uses a lighter
      Dia-style translucent wash on the sidebar, inspector and header, so the
      desktop shows through without tinting the glass.

## Next refinements

Outstanding work lives in [backlog.md](backlog.md) and the durable
`flowlist.md` list in the project root. The short version:

- Additional automation coverage for mouse-only entity management flows.
