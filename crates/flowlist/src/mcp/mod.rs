//! A hand-rolled Model Context Protocol server over stdio.
//!
//! Supports the modern `2026-07-28` lifecycle (`server/discover`, per-request
//! `_meta`, `resultType`) and the legacy `initialize` handshake used by older
//! clients. stdout carries JSON-RPC lines only; diagnostics go to stderr.

use std::io::{BufRead, Write};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use flowlist_core::command::{
    Command as CoreCommand, ImportMode, NewProject, NewRoutine, NewTask, ProjectPatch,
    RoutinePatch, SettingsPatch, TagPatch, TaskPatch, TaskPlacement,
};
use flowlist_core::db::{ContainerPosition, Db, Position};
use flowlist_core::ids::{ChecklistId, ContainerId, FolderId, ProjectId, TagId, TaskId};
use flowlist_core::model::{
    BuiltinPerspective, Condition, DefaultNotification, FilterNode, Geo, GroupBy, IconSpec,
    Perspective, Priority, ProjectKind, ProjectStatus, SortBy, TagStatus, TaskAlert, TaskStatus,
};
use flowlist_core::parse::{parse_duration, parse_repeat, parse_stamp};
use flowlist_core::paths::DataPaths;
use flowlist_core::persist;
use flowlist_core::query::{self, Group};
use flowlist_core::store::Store;
use flowlist_core::time::{Stamp, local_date, now, parse_weekday};
use flowlist_core::{export, search as search_engine, stats, taskpaper};

use crate::render;

pub const SERVER_NAME: &str = "flowlist";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MODERN_PROTOCOL: &str = "2026-07-28";
pub const SUPPORTED_PROTOCOLS: [&str; 4] =
    [MODERN_PROTOCOL, "2025-11-25", "2025-06-18", "2024-11-05"];

pub fn serve(paths: DataPaths) -> Result<()> {
    let store = Store::open(paths).context("opening the library")?;
    if let Some(warning) = store.warning() {
        eprintln!("warning: {warning}");
    }
    let mut server = Server {
        store,
        protocol: SUPPORTED_PROTOCOLS[1].to_string(),
        shutting_down: false,
    };

    let stdin = std::io::stdin();
    let mut stdout = std::io::BufWriter::new(std::io::stdout());
    for line in stdin.lock().lines() {
        let line = line.context("reading stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(request) => server.handle(request),
            Err(error) => Some(error_response(
                Value::Null,
                -32700,
                &format!("parse error: {error}"),
            )),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut stdout, &response).context("writing response")?;
            stdout.write_all(b"\n").context("writing newline")?;
            stdout.flush().context("flushing stdout")?;
        }
        if server.shutting_down {
            break;
        }
    }
    Ok(())
}

struct Server {
    store: Store,
    protocol: String,
    shutting_down: bool,
}

impl Server {
    fn handle(&mut self, request: Value) -> Option<Value> {
        let id = request.get("id").cloned();
        let method = request.get("method").and_then(Value::as_str).unwrap_or("");
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        let modern = is_modern(&params) || self.protocol == MODERN_PROTOCOL;

        if id.is_none() {
            // Notifications need no response.
            return None;
        }
        let id = id.unwrap();

        let result: Result<Value> = match method {
            "initialize" => Ok(self.initialize(&params)),
            "server/discover" => Ok(discover()),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tool_definitions()})),
            "tools/call" => self.call_tool(&params),
            "resources/list" => Ok(json!({"resources": resources_list()})),
            "resources/read" => self.read_resource(&params),
            "prompts/list" => Ok(json!({"prompts": []})),
            "logging/setLevel" => Ok(json!({})),
            "shutdown" => {
                self.shutting_down = true;
                Ok(json!({}))
            }
            other => {
                return Some(error_response(
                    id,
                    -32601,
                    &format!("method not found: {other}"),
                ));
            }
        };

        match result {
            Ok(mut value) => {
                if modern {
                    if let Some(object) = value.as_object_mut() {
                        object.insert("resultType".into(), json!("complete"));
                        // Cached listings carry an explicit freshness hint.
                        // Everything here is local and user-specific, so keep
                        // it private and immediately stale.
                        if matches!(
                            method,
                            "server/discover"
                                | "tools/list"
                                | "resources/list"
                                | "resources/read"
                                | "prompts/list"
                        ) {
                            object.insert("ttlMs".into(), json!(0));
                            object.insert("cacheScope".into(), json!("private"));
                        }
                    }
                }
                Some(json!({"jsonrpc": "2.0", "id": id, "result": value}))
            }
            Err(error) => Some(error_response(id, -32000, &format!("{error:#}"))),
        }
    }

    fn initialize(&mut self, params: &Value) -> Value {
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(MODERN_PROTOCOL);
        self.protocol = if SUPPORTED_PROTOCOLS.contains(&requested) {
            requested.to_string()
        } else {
            MODERN_PROTOCOL.to_string()
        };
        json!({
            "protocolVersion": self.protocol,
            "capabilities": capabilities(),
            "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
            "instructions": "Flowlist is a local-first task manager. Use list_tasks with a view or filter, then add_task/update_task/complete_task. Every mutation is undoable with undo.",
        })
    }

    fn call_tool(&mut self, params: &Value) -> Result<Value> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("tools/call requires a tool name"))?;
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Err(error) = self.store.refresh() {
            eprintln!("warning: could not refresh library: {error}");
        }
        match self.dispatch(name, &args) {
            Ok(value) => {
                let text = if let Some(text) = value.as_str() {
                    text.to_string()
                } else {
                    serde_json::to_string_pretty(&value).unwrap_or_default()
                };
                Ok(json!({
                    "content": [{"type": "text", "text": text}],
                    "structuredContent": value,
                    "isError": false,
                }))
            }
            Err(error) => Ok(json!({
                "content": [{"type": "text", "text": format!("Error: {error:#}")}],
                "isError": true,
            })),
        }
    }

    fn dispatch(&mut self, name: &str, args: &Value) -> Result<Value> {
        match name {
            "capture" | "add_task" => self.tool_add_task(args),
            "get_task" => self.tool_get_task(args),
            "update_task" => self.tool_update_task(args),
            "complete_task" => self.tool_complete_task(args),
            "delete_task" => self.tool_delete_task(args),
            "list_trash" => self.tool_list_trash(args),
            "restore_tasks" => self.tool_restore_tasks(args),
            "purge_tasks" => self.tool_purge_tasks(args),
            "empty_trash" => self.tool_empty_trash(args),
            "move_task" => self.tool_move_task(args),
            "convert_task_to_project" => self.tool_convert_task(args),
            "set_task_tags" => self.tool_set_task_tags(args),
            "list_checklist" => self.tool_list_checklist(args),
            "add_checklist_item" => self.tool_add_checklist_item(args),
            "update_checklist_item" => self.tool_update_checklist_item(args),
            "delete_checklist_item" => self.tool_delete_checklist_item(args),
            "move_checklist_item" => self.tool_move_checklist_item(args),
            "list_tasks" => self.tool_list_tasks(args),
            "search" => self.tool_search(args),
            "list_projects" => self.tool_list_projects(args),
            "create_project" => self.tool_create_project(args),
            "update_project" => self.tool_update_project(args),
            "set_project_status" => self.tool_set_project_status(args),
            "archive_projects" => self.tool_archive_projects(args),
            "archive_folder" => self.tool_archive_folder(args),
            "delete_project" => self.tool_delete_project(args),
            "list_tags" => self.tool_list_tags(args),
            "create_tag" => self.tool_create_tag(args),
            "update_tag" => self.tool_update_tag(args),
            "delete_tag" => self.tool_delete_tag(args),
            "list_folders" => self.tool_list_folders(args),
            "create_folder" => self.tool_create_folder(args),
            "rename_folder" => self.tool_rename_folder(args),
            "move_folder" => self.tool_move_folder(args),
            "delete_folder" => self.tool_delete_folder(args),
            "list_perspectives" => self.tool_list_perspectives(args),
            "create_perspective" => self.tool_create_perspective(args),
            "update_perspective" => self.tool_update_perspective(args),
            "delete_perspective" => self.tool_delete_perspective(args),
            "list_routines" => self.tool_list_routines(args),
            "create_routine" => self.tool_create_routine(args),
            "update_routine" => self.tool_update_routine(args),
            "check_routine" => self.tool_check_routine(args),
            "set_routine_checks" => self.tool_set_routine_checks(args),
            "delete_routine" => self.tool_delete_routine(args),
            "pomodoro_status" => self.tool_pomodoro_status(args),
            "pomodoro_control" => self.tool_pomodoro_control(args),
            "get_settings" => self.tool_get_settings(args),
            "update_settings" => self.tool_update_settings(args),
            "review_list" => self.tool_review_list(args),
            "complete_review" => self.tool_complete_review(args),
            "stats" => self.tool_stats(args),
            "undo" => self.tool_undo(args, false),
            "redo" => self.tool_undo(args, true),
            "export_library" => self.tool_export(args),
            "import_library" => self.tool_import(args),
            "library_info" => self.tool_library_info(args),
            other => bail!("unknown tool: {other}"),
        }
    }

    // ---------------------------------------------------------------- tasks

    fn tool_add_task(&mut self, args: &Value) -> Result<Value> {
        let title = require_string(args, "title")?;
        let reference = now();
        let mut new_task = NewTask::new(title);
        if let Some(notes) = string_arg(args, "notes")? {
            new_task.notes = notes;
        }
        if let Some(project) = string_arg(args, "project")? {
            new_task.project_path = Some(project);
        }
        if let Some(parent) = string_arg(args, "parent")? {
            new_task.parent = Some(self.store.db().resolve_task(&parent)?);
        }
        new_task.tag_paths = string_array(args, "tags")?;
        if let Some(due) = string_arg(args, "due")? {
            new_task.due = Some(parse_stamp(&due, reference)?);
        }
        if let Some(defer) = string_arg(args, "defer")? {
            new_task.defer = Some(parse_stamp(&defer, reference)?);
        }
        if let Some(planned) = string_arg(args, "planned")? {
            new_task.planned = Some(parse_stamp(&planned, reference)?);
        }
        if let Some(estimate) = estimate_patch(args)? {
            new_task.estimate_min = estimate;
        }
        if bool_arg(args, "flagged")?.unwrap_or(false) {
            new_task.flagged = true;
        }
        if let Some(priority) = string_arg(args, "priority")? {
            new_task.priority = Some(parse_priority(&priority)?);
        }
        if let Some(alerts) = string_arg(args, "alerts")? {
            new_task.alerts = if alerts.eq_ignore_ascii_case("none") {
                Vec::new()
            } else {
                TaskAlert::parse_list(&alerts).map_err(|error| anyhow!(error))?
            };
        }
        if let Some(values) = args.get("removed_notifications").and_then(Value::as_array) {
            for value in values {
                let slug = value
                    .as_str()
                    .ok_or_else(|| anyhow!("removed_notifications values must be strings"))?;
                let kind = DefaultNotification::from_slug(slug)
                    .ok_or_else(|| anyhow!("Unknown notification type: {slug}"))?;
                new_task.removed_notifications.insert(kind);
            }
        }
        if let Some(values) = args.get("custom_notifications").and_then(Value::as_array) {
            for value in values {
                let text = value
                    .as_str()
                    .ok_or_else(|| anyhow!("custom_notifications values must be strings"))?;
                new_task
                    .custom_notifications
                    .push(parse_stamp(text, reference)?);
            }
            new_task.custom_notifications.sort_by_key(|stamp| stamp.at);
        }
        if let Some(repeat) = repeat_patch(args, reference)? {
            new_task.repeat = repeat;
        }
        if bool_arg(args, "sequential")?.unwrap_or(false) {
            new_task.sequential = true;
        }
        if bool_arg(args, "fullscreen_reminder")?.unwrap_or(false) {
            new_task.fullscreen_reminder = true;
        }
        new_task.attachments = string_array(args, "attachments")?;
        let outcome = self.store.execute(CoreCommand::CreateTask(new_task))?;
        let created = outcome
            .created
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("task was not created"))?;
        let id = self.store.db().resolve_task(&created)?;
        Ok(render::task_value(self.store.db(), &id))
    }

    fn tool_get_task(&mut self, args: &Value) -> Result<Value> {
        let id = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let value = render::task_value(self.store.db(), &id);
        if value.is_null() {
            bail!("task not found: {id}");
        }
        Ok(value)
    }

    fn tool_update_task(&mut self, args: &Value) -> Result<Value> {
        let id = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let reference = now();
        let mut patch = TaskPatch::default();
        if let Some(title) = string_arg(args, "title")? {
            patch.title = Some(title);
        }
        if let Some(notes) = string_arg(args, "notes")? {
            patch.notes = Some(notes);
        }
        patch.due = stamp_patch(args, "due", reference)?;
        patch.defer = stamp_patch(args, "defer", reference)?;
        patch.planned = stamp_patch(args, "planned", reference)?;
        patch.estimate_min = estimate_patch(args)?;
        if let Some(flagged) = bool_arg(args, "flagged")? {
            patch.flagged = Some(flagged);
        }
        if let Some(priority) = string_arg(args, "priority")? {
            patch.priority = if priority.eq_ignore_ascii_case("none") {
                Some(None)
            } else {
                Some(Some(parse_priority(&priority)?))
            };
        }
        if let Some(alerts) = string_arg(args, "alerts")? {
            patch.alerts = Some(if alerts.eq_ignore_ascii_case("none") {
                Vec::new()
            } else {
                TaskAlert::parse_list(&alerts).map_err(|error| anyhow!(error))?
            });
        }
        if let Some(values) = args.get("removed_notifications").and_then(Value::as_array) {
            let mut removed = std::collections::BTreeSet::new();
            for value in values {
                let slug = value
                    .as_str()
                    .ok_or_else(|| anyhow!("removed_notifications values must be strings"))?;
                let kind = DefaultNotification::from_slug(slug)
                    .ok_or_else(|| anyhow!("Unknown notification type: {slug}"))?;
                removed.insert(kind);
            }
            patch.removed_notifications = Some(removed);
        }
        if let Some(values) = args.get("custom_notifications").and_then(Value::as_array) {
            let mut custom = Vec::new();
            for value in values {
                let text = value
                    .as_str()
                    .ok_or_else(|| anyhow!("custom_notifications values must be strings"))?;
                custom.push(parse_stamp(text, reference)?);
            }
            custom.sort_by_key(|stamp| stamp.at);
            patch.custom_notifications = Some(custom);
        }
        if let Some(repeat) = repeat_patch(args, reference)? {
            patch.repeat = Some(repeat);
        }
        if let Some(project) = project_patch(args)? {
            patch.project = Some(project);
        }
        if let Some(parent) = parent_patch(args)? {
            patch.parent = Some(parent);
        }
        if let Some(sequential) = bool_arg(args, "sequential")? {
            patch.sequential = Some(sequential);
        }
        if let Some(fullscreen) = bool_arg(args, "fullscreen_reminder")? {
            patch.fullscreen_reminder = Some(fullscreen);
        }
        if bool_arg(args, "clear_attachments")?.unwrap_or(false) {
            patch.attachments = Some(Vec::new());
        } else if args.get("attachments").is_some() {
            patch.attachments = Some(string_array(args, "attachments")?);
        }
        self.store.execute(CoreCommand::UpdateTask {
            id: id.clone(),
            patch,
        })?;
        if let Some(mode) = string_arg(args, "step_mode")? {
            let (sequential, one_off) = match mode.to_lowercase().as_str() {
                "parallel" => (false, false),
                "sequential" => (true, false),
                "one_off" | "one-off" | "checklist" => (false, true),
                other => bail!("unknown step_mode: {other}"),
            };
            self.store.execute(CoreCommand::SetTaskStepMode {
                id: id.clone(),
                sequential,
                steps_one_off: one_off,
            })?;
        }
        Ok(render::task_value(self.store.db(), &id))
    }

    fn tool_complete_task(&mut self, args: &Value) -> Result<Value> {
        let id = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let completed = bool_arg(args, "completed")?.unwrap_or(true);
        let outcome = self.store.execute(CoreCommand::CompleteTasks {
            ids: vec![id.clone()],
            completed,
        })?;
        Ok(json!({
            "task": render::task_value(self.store.db(), &id),
            "created": outcome.created,
            "completed": completed,
        }))
    }

    fn tool_delete_task(&mut self, args: &Value) -> Result<Value> {
        let id = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let series = bool_arg(args, "series")?.unwrap_or(false);
        if series {
            self.store.execute(CoreCommand::DeleteTaskSeries {
                ids: vec![id.clone()],
            })?;
        } else {
            self.store.execute(CoreCommand::DeleteTasks {
                ids: vec![id.clone()],
            })?;
        }
        Ok(json!({"deleted": id.to_string(), "series": series}))
    }

    fn tool_list_trash(&mut self, _args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let at = now();
        let groups = query::view(self.store.db(), BuiltinPerspective::Trash, at);
        Ok(render::groups_value(self.store.db(), &groups))
    }

    fn tool_restore_tasks(&mut self, args: &Value) -> Result<Value> {
        let ids = self.resolve_id_list(args)?;
        let outcome = self
            .store
            .execute(CoreCommand::RestoreTasks { ids: ids.clone() })?;
        Ok(json!({
            "restored": ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "message": outcome.message,
        }))
    }

    fn tool_purge_tasks(&mut self, args: &Value) -> Result<Value> {
        let ids = self.resolve_id_list(args)?;
        let outcome = self
            .store
            .execute(CoreCommand::PurgeTasks { ids: ids.clone() })?;
        Ok(json!({
            "purged": ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "message": outcome.message,
        }))
    }

    fn tool_empty_trash(&mut self, _args: &Value) -> Result<Value> {
        let outcome = self
            .store
            .execute(CoreCommand::PurgeExpiredTrash { before: now() })?;
        Ok(json!({"message": outcome.message}))
    }

    fn resolve_id_list(&self, args: &Value) -> Result<Vec<TaskId>> {
        let raw = id_list(args, "ids").or_else(|_| id_list(args, "id"))?;
        if raw.is_empty() {
            bail!("provide `ids` (or `id`) with at least one task");
        }
        let mut ids = Vec::with_capacity(raw.len());
        for spec in &raw {
            ids.push(self.store.db().resolve_task(spec)?);
        }
        Ok(ids)
    }

    fn tool_move_task(&mut self, args: &Value) -> Result<Value> {
        let id = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let position = if let Some(before) = string_arg(args, "before")? {
            Position::Before(self.store.db().resolve_task(&before)?)
        } else if let Some(after) = string_arg(args, "after")? {
            Position::After(self.store.db().resolve_task(&after)?)
        } else {
            Position::End
        };
        let placement = if bool_arg(args, "inbox")?.unwrap_or(false) {
            TaskPlacement::Inbox(position)
        } else if let Some(parent) = string_arg(args, "parent")? {
            TaskPlacement::Parent {
                parent: self.store.db().resolve_task(&parent)?,
                position,
            }
        } else if let Some(project) = string_arg(args, "project")? {
            let project = self
                .store
                .db()
                .find_project_by_path(&project)
                .or_else(|| self.store.db().find_project_by_name(&project))
                .ok_or_else(|| anyhow!("project not found: {project}"))?;
            TaskPlacement::Project { project, position }
        } else {
            bail!("move_task needs --project, --parent or inbox");
        };
        self.store.execute(CoreCommand::MoveTasks {
            ids: vec![id.clone()],
            placement,
        })?;
        Ok(render::task_value(self.store.db(), &id))
    }

    fn tool_set_task_tags(&mut self, args: &Value) -> Result<Value> {
        let specs = id_list(args, "id")?;
        let ids = specs
            .iter()
            .map(|spec| {
                self.store
                    .db()
                    .resolve_task(spec)
                    .map_err(|error| anyhow!("{error}"))
            })
            .collect::<Result<Vec<_>>>()?;
        let add = string_array(args, "add")?;
        let remove = string_array(args, "remove")?;
        let mut add_ids = Vec::new();
        for path in add {
            add_ids.push(self.ensure_tag_chain(&path)?);
        }
        let mut remove_ids = Vec::new();
        for spec in remove {
            remove_ids.push(resolve_tag(self.store.db(), &spec)?);
        }
        self.store.execute(CoreCommand::SetTaskTags {
            ids: ids.clone(),
            add: add_ids,
            remove: remove_ids,
        })?;
        Ok(json!({
            "tasks": ids.iter().map(|id| render::task_value(self.store.db(), id)).collect::<Vec<_>>()
        }))
    }

    fn tool_list_checklist(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let task_id = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let task = self
            .store
            .db()
            .tasks
            .get(&task_id)
            .ok_or_else(|| anyhow!("task not found"))?;
        Ok(json!({
            "task_id": task_id.to_string(),
            "task_title": task.title,
            "items": task.checklist.iter().map(|item| json!({
                "id": item.id.to_string(),
                "short_id": item.id.short(),
                "title": item.title,
                "completed": item.completed,
            })).collect::<Vec<_>>(),
            "completed": task.checklist_progress().0,
            "total": task.checklist_progress().1,
        }))
    }

    fn resolve_checklist_item(&self, task: &TaskId, spec: &str) -> Result<ChecklistId> {
        let task_entity = self
            .store
            .db()
            .tasks
            .get(task)
            .ok_or_else(|| anyhow!("task not found"))?;
        let matches: Vec<&ChecklistId> = task_entity
            .checklist
            .iter()
            .filter(|item| item.id.matches_spec(spec))
            .map(|item| &item.id)
            .collect();
        match matches.as_slice() {
            [] => bail!("checklist item not found: {spec}"),
            [item] => Ok((*item).clone()),
            _ => bail!("checklist item id is ambiguous: {spec}"),
        }
    }

    fn tool_add_checklist_item(&mut self, args: &Value) -> Result<Value> {
        let task = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let title = require_string(args, "title")?;
        let position = args
            .get("position")
            .and_then(Value::as_u64)
            .map(|value| value as usize);
        let outcome = self.store.execute(CoreCommand::AddChecklistItem {
            task: task.clone(),
            title,
            position,
        })?;
        let created = outcome.created.first().cloned().unwrap_or_default();
        Ok(json!({
            "task": render::task_value(self.store.db(), &task),
            "item_id": created,
        }))
    }

    fn tool_update_checklist_item(&mut self, args: &Value) -> Result<Value> {
        let task = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let item = self.resolve_checklist_item(&task, &require_string(args, "item")?)?;
        let title = string_arg(args, "title")?.unwrap_or_else(|| {
            self.store
                .db()
                .tasks
                .get(&task)
                .and_then(|task| task.checklist_item(&item))
                .map(|item| item.title.clone())
                .unwrap_or_default()
        });
        let completed = args.get("completed").and_then(Value::as_bool);
        self.store.execute(CoreCommand::UpdateChecklistItem {
            task: task.clone(),
            item,
            title,
            completed,
        })?;
        Ok(render::task_value(self.store.db(), &task))
    }

    fn tool_delete_checklist_item(&mut self, args: &Value) -> Result<Value> {
        let task = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let item = self.resolve_checklist_item(&task, &require_string(args, "item")?)?;
        self.store.execute(CoreCommand::DeleteChecklistItem {
            task: task.clone(),
            item,
        })?;
        Ok(render::task_value(self.store.db(), &task))
    }

    fn tool_move_checklist_item(&mut self, args: &Value) -> Result<Value> {
        let task = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let item = self.resolve_checklist_item(&task, &require_string(args, "item")?)?;
        let to = args
            .get("to")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("move_checklist_item requires `to`"))? as usize;
        self.store.execute(CoreCommand::MoveChecklistItem {
            task: task.clone(),
            item,
            to,
        })?;
        Ok(render::task_value(self.store.db(), &task))
    }

    fn tool_convert_task(&mut self, args: &Value) -> Result<Value> {
        let id = self.store.db().resolve_task(&require_string(args, "id")?)?;
        let folder = match string_arg(args, "folder")? {
            Some(path) => Some(self.ensure_folder(&path)?),
            None => None,
        };
        let outcome = self
            .store
            .execute(CoreCommand::ConvertTaskToProject { id, folder })?;
        let created = outcome.created.first().cloned().unwrap_or_default();
        let project = self.store.db().resolve_project(&created)?;
        Ok(render::project_value(self.store.db(), &project))
    }

    fn tool_list_tasks(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let at = now();
        let db = self.store.db();
        let view = string_arg(args, "view")?.unwrap_or_else(|| "all".to_string());
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|value| value as usize);

        let mut groups: Vec<Group> = match view.to_lowercase().as_str() {
            "inbox" => query::view(db, BuiltinPerspective::Inbox, at),
            "today" => query::view(db, BuiltinPerspective::Today, at),
            "projects" => query::view(db, BuiltinPerspective::Projects, at),
            "forecast" => query::view(db, BuiltinPerspective::Forecast, at),
            "flagged" => query::view(db, BuiltinPerspective::Flagged, at),
            "tags" => query::view(db, BuiltinPerspective::Tags, at),
            "completed" => query::view(db, BuiltinPerspective::Completed, at),
            "archive" => query::view(db, BuiltinPerspective::Archive, at),
            "nearby" => query::view(db, BuiltinPerspective::Nearby, at),
            "changed" => query::view(db, BuiltinPerspective::Changed, at),
            "attachments" => query::view(db, BuiltinPerspective::Attachments, at),
            "fullscreen" => query::view(db, BuiltinPerspective::Fullscreen, at),
            "trash" => query::view(db, BuiltinPerspective::Trash, at),
            "review" => Vec::new(),
            "custom" | "perspective" => {
                let spec = string_arg(args, "perspective")?
                    .ok_or_else(|| anyhow!("view=custom requires perspective"))?;
                let perspective = find_perspective(db, &spec)?;
                let perspective: Perspective = db.perspectives[&perspective].clone();
                query::custom(db, &perspective, at)
            }
            _ => {
                let mut conditions: Vec<Condition> = Vec::new();
                let mut show_completed = bool_arg(args, "show_completed")?.unwrap_or(false);
                if bool_arg(args, "flagged")?.unwrap_or(false) {
                    conditions.push(Condition::Flagged { value: true });
                }
                if bool_arg(args, "completed")?.unwrap_or(false) {
                    conditions.push(Condition::Status {
                        value: TaskStatus::Completed,
                    });
                    show_completed = true;
                }
                if bool_arg(args, "inbox")?.unwrap_or(false) {
                    conditions.push(Condition::InInbox);
                }
                if bool_arg(args, "available")?.unwrap_or(false) {
                    conditions.push(Condition::Status {
                        value: TaskStatus::Available,
                    });
                }
                if let Some(project) = string_arg(args, "project")? {
                    let id = db
                        .find_project_by_path(&project)
                        .or_else(|| db.find_project_by_name(&project))
                        .ok_or_else(|| anyhow!("project not found: {project}"))?;
                    conditions.push(Condition::Project { id });
                }
                if let Some(folder) = string_arg(args, "folder")? {
                    let id = db
                        .find_folder_path(&folder)
                        .ok_or_else(|| anyhow!("folder not found: {folder}"))?;
                    conditions.push(Condition::Folder {
                        id,
                        include_children: true,
                    });
                }
                for tag in string_array(args, "tags")? {
                    conditions.push(Condition::Tag {
                        id: resolve_tag(db, &tag)?,
                        include_children: true,
                    });
                }
                if let Some(due) = string_arg(args, "due")? {
                    conditions.push(Condition::Due {
                        window: due_window(&due, at)?,
                    });
                }
                if let Some(planned) = string_arg(args, "planned")? {
                    conditions.push(Condition::Planned {
                        window: due_window(&planned, at)?,
                    });
                }
                if let Some(priority) = string_arg(args, "priority")? {
                    conditions.push(Condition::Priority {
                        value: parse_priority(&priority)?,
                    });
                }
                let filter = if let Some(raw) = args.get("filter") {
                    match raw {
                        Value::Null => FilterNode::all_conditions(conditions),
                        Value::String(value) => serde_json::from_str(value)
                            .context("filter must be a JSON filter tree")?,
                        value => serde_json::from_value(value.clone())
                            .context("filter must be a JSON filter tree")?,
                    }
                } else {
                    FilterNode::all_conditions(conditions)
                };
                let sort = string_arg(args, "sort")?
                    .map(|value| parse_sort(&value))
                    .transpose()?
                    .unwrap_or(SortBy::Manual);
                let group_by = string_arg(args, "group")?
                    .map(|value| parse_group(&value))
                    .transpose()?
                    .unwrap_or(GroupBy::Project);
                query::run(db, &filter, sort, group_by, show_completed, at)
            }
        };

        if view.eq_ignore_ascii_case("review") {
            let projects = query::review_projects(db, at);
            return Ok(json!({
                "projects": projects.iter().map(|id| render::project_value(db, id)).collect::<Vec<_>>(),
            }));
        }

        if let Some(query_text) = string_arg(args, "search")? {
            let wanted: std::collections::HashSet<TaskId> =
                search_engine::task_ids(db, &query_text, 1000)
                    .into_iter()
                    .collect();
            groups = groups
                .into_iter()
                .map(|mut group| {
                    group.rows.retain(|row| wanted.contains(&row.id));
                    group
                })
                .filter(|group| !group.rows.is_empty())
                .collect();
        }
        if let Some(limit) = limit {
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
        Ok(render::groups_value(db, &groups))
    }

    fn tool_search(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let query = require_string(args, "query")?;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
        let hits = search_engine::search(self.store.db(), &query, limit);
        Ok(render::search_value(self.store.db(), &hits))
    }

    // ------------------------------------------------------------- projects

    fn tool_list_projects(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let include_closed = bool_arg(args, "include_closed")?.unwrap_or(false);
        let db = self.store.db();
        let ids: Vec<ProjectId> = db
            .flatten_containers()
            .into_iter()
            .filter_map(|row| match row.container {
                ContainerId::Project(id) => db
                    .projects
                    .get(&id)
                    .filter(|project| {
                        (include_closed || !project.is_archived())
                            && (include_closed || project.status.is_open())
                    })
                    .map(|_| id),
                ContainerId::Folder(_) => None,
            })
            .collect();
        Ok(json!({
            "projects": ids.iter().map(|id| render::project_value(db, id)).collect::<Vec<_>>(),
        }))
    }

    fn tool_create_project(&mut self, args: &Value) -> Result<Value> {
        let name = require_string(args, "name")?;
        let reference = now();
        let folder = match string_arg(args, "folder")? {
            Some(path) => Some(self.ensure_folder(&path)?),
            None => None,
        };
        let mut project = NewProject::new(name);
        project.folder = folder;
        project.notes = string_arg(args, "notes")?.unwrap_or_default();
        project.due = optional_stamp(args, "due", reference)?;
        project.defer = optional_stamp(args, "defer", reference)?;
        project.planned = optional_stamp(args, "planned", reference)?;
        project.review_interval_days = optional_u32(args, "review_interval_days")?;
        project.kind = string_arg(args, "kind")?
            .as_deref()
            .map(parse_project_kind)
            .transpose()?
            .unwrap_or(ProjectKind::Parallel);
        project.sequential = bool_arg(args, "sequential")?.unwrap_or(false)
            || project.kind == ProjectKind::Sequential;
        project.complete_with_last_action =
            bool_arg(args, "complete_with_last_action")?.unwrap_or(true);
        if let Some(icon) = string_arg(args, "icon")? {
            project.icon = parse_project_icon(&icon)?;
        }
        project.fullscreen_reminder = bool_arg(args, "fullscreen_reminder")?.unwrap_or(false);
        project.attachments = string_array(args, "attachments")?;
        let outcome = self.store.execute(CoreCommand::CreateProject(project))?;
        let created = outcome.created.first().cloned().unwrap_or_default();
        let id = self.store.db().resolve_project(&created)?;
        Ok(render::project_value(self.store.db(), &id))
    }

    fn tool_update_project(&mut self, args: &Value) -> Result<Value> {
        let id = self
            .store
            .db()
            .resolve_project(&require_string(args, "id")?)?;
        let reference = now();
        let mut patch = ProjectPatch::default();
        if let Some(name) = string_arg(args, "name")? {
            patch.name = Some(name);
        }
        if let Some(notes) = string_arg(args, "notes")? {
            patch.notes = Some(notes);
        }
        if let Some(folder) = folder_patch(args)? {
            match folder {
                Some(path) => patch.folder = Some(Some(self.ensure_folder(&path)?)),
                None => patch.folder = Some(None),
            }
        }
        patch.due = stamp_patch(args, "due", reference)?;
        patch.defer = stamp_patch(args, "defer", reference)?;
        patch.planned = stamp_patch(args, "planned", reference)?;
        if let Some(days) = optional_u32(args, "review_interval_days")? {
            patch.review_interval_days = Some(days);
        }
        if let Some(next) = string_arg(args, "next_review")? {
            patch.next_review = Some(flowlist_core::parse::parse_date(&next, reference)?);
        }
        if let Some(kind) = string_arg(args, "kind")? {
            patch.kind = Some(parse_project_kind(&kind)?);
        } else if let Some(sequential) = bool_arg(args, "sequential")? {
            patch.sequential = Some(sequential);
        }
        if let Some(complete) = bool_arg(args, "complete_with_last_action")? {
            patch.complete_with_last_action = Some(complete);
        }
        if let Some(archived) = bool_arg(args, "archived")? {
            patch.archived = Some(archived);
        }
        if let Some(icon) = string_arg(args, "icon")? {
            patch.icon = Some(parse_project_icon(&icon)?);
        }
        if let Some(fullscreen) = bool_arg(args, "fullscreen_reminder")? {
            patch.fullscreen_reminder = Some(fullscreen);
        }
        if bool_arg(args, "clear_attachments")?.unwrap_or(false) {
            patch.attachments = Some(Vec::new());
        } else if args.get("attachments").is_some() {
            patch.attachments = Some(string_array(args, "attachments")?);
        }
        if let Some(alerts) = string_arg(args, "alerts")? {
            patch.alerts = Some(if alerts.eq_ignore_ascii_case("none") {
                Vec::new()
            } else {
                TaskAlert::parse_list(&alerts).map_err(|error| anyhow!(error))?
            });
        }
        if let Some(values) = args.get("removed_notifications").and_then(Value::as_array) {
            let mut removed = std::collections::BTreeSet::new();
            for value in values {
                let slug = value
                    .as_str()
                    .ok_or_else(|| anyhow!("removed_notifications values must be strings"))?;
                let kind = DefaultNotification::from_slug(slug)
                    .ok_or_else(|| anyhow!("Unknown notification type: {slug}"))?;
                removed.insert(kind);
            }
            patch.removed_notifications = Some(removed);
        }
        if let Some(values) = args.get("custom_notifications").and_then(Value::as_array) {
            let mut custom = Vec::new();
            for value in values {
                let text = value
                    .as_str()
                    .ok_or_else(|| anyhow!("custom_notifications values must be strings"))?;
                custom.push(parse_stamp(text, reference)?);
            }
            custom.sort_by_key(|stamp| stamp.at);
            patch.custom_notifications = Some(custom);
        }
        self.store.execute(CoreCommand::UpdateProject {
            id: id.clone(),
            patch,
        })?;
        Ok(render::project_value(self.store.db(), &id))
    }

    fn tool_set_project_status(&mut self, args: &Value) -> Result<Value> {
        let id = self
            .store
            .db()
            .resolve_project(&require_string(args, "id")?)?;
        let status = parse_project_status(&require_string(args, "status")?)?;
        self.store.execute(CoreCommand::SetProjectStatus {
            id: id.clone(),
            status,
        })?;
        Ok(render::project_value(self.store.db(), &id))
    }

    fn tool_archive_projects(&mut self, args: &Value) -> Result<Value> {
        let specs = id_list(args, "ids")?;
        if specs.is_empty() {
            bail!("provide at least one project id");
        }
        let mut ids = Vec::new();
        for spec in specs {
            ids.push(self.store.db().resolve_project(&spec)?);
        }
        let archived = bool_arg(args, "archived")?.unwrap_or(true);
        let outcome = self.store.execute(CoreCommand::ArchiveProjects {
            ids: ids.clone(),
            archived,
        })?;
        Ok(json!({
            "archived": archived,
            "projects": ids.iter().map(|id| render::project_value(self.store.db(), id)).collect::<Vec<_>>(),
            "message": outcome.message,
        }))
    }

    fn tool_archive_folder(&mut self, args: &Value) -> Result<Value> {
        let folder = resolve_folder(self.store.db(), &require_string(args, "folder")?)?;
        let ids: Vec<ProjectId> = self
            .store
            .db()
            .projects
            .values()
            .filter(|project| {
                self.store
                    .db()
                    .project_is_in_folder(&project.id, &folder, true)
            })
            .map(|project| project.id.clone())
            .collect();
        let archived = bool_arg(args, "archived")?.unwrap_or(true);
        let outcome = self.store.execute(CoreCommand::ArchiveProjects {
            ids: ids.clone(),
            archived,
        })?;
        Ok(json!({
            "folder": self.store.db().folder_path(&folder),
            "archived": archived,
            "projects": ids.iter().map(|id| render::project_value(self.store.db(), id)).collect::<Vec<_>>(),
            "message": outcome.message,
        }))
    }

    fn tool_delete_project(&mut self, args: &Value) -> Result<Value> {
        let id = self
            .store
            .db()
            .resolve_project(&require_string(args, "id")?)?;
        self.store
            .execute(CoreCommand::DeleteProject { id: id.clone() })?;
        Ok(json!({ "deleted": id.to_string() }))
    }

    // ----------------------------------------------------------------- tags
    fn tool_list_tags(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let db = self.store.db();
        let ids: Vec<TagId> = db.flatten_tags().into_iter().map(|row| row.tag).collect();
        let _ = args;
        Ok(json!({
            "tags": ids.iter().map(|id| render::tag_value(db, id)).collect::<Vec<_>>(),
        }))
    }

    fn tool_create_tag(&mut self, args: &Value) -> Result<Value> {
        let path = require_string(args, "path")?;
        let id = self.ensure_tag_chain(&path)?;
        let mut patch = TagPatch::default();
        if let Some(status) = string_arg(args, "status")? {
            patch.status = Some(parse_tag_status(&status)?);
        }
        if let (Some(lat), Some(lon)) = (
            args.get("lat").and_then(Value::as_f64),
            args.get("lon").and_then(Value::as_f64),
        ) {
            patch.location = Some(Some(Geo { lat, lon }));
        }
        if patch.name.is_some()
            || patch.parent.is_some()
            || patch.status.is_some()
            || patch.location.is_some()
        {
            self.store.execute(CoreCommand::UpdateTag {
                id: id.clone(),
                patch,
            })?;
        }
        Ok(render::tag_value(self.store.db(), &id))
    }

    fn tool_update_tag(&mut self, args: &Value) -> Result<Value> {
        let id = resolve_tag(self.store.db(), &require_string(args, "id")?)?;
        let mut patch = TagPatch::default();
        if let Some(name) = string_arg(args, "name")? {
            patch.name = Some(name);
        }
        if let Some(parent) = string_arg(args, "parent")? {
            patch.parent = if parent.eq_ignore_ascii_case("none") {
                Some(None)
            } else {
                Some(Some(resolve_tag(self.store.db(), &parent)?))
            };
        }
        if let Some(status) = string_arg(args, "status")? {
            patch.status = Some(parse_tag_status(&status)?);
        }
        if bool_arg(args, "clear_location")?.unwrap_or(false) {
            patch.location = Some(None);
        } else if let (Some(lat), Some(lon)) = (
            args.get("lat").and_then(Value::as_f64),
            args.get("lon").and_then(Value::as_f64),
        ) {
            patch.location = Some(Some(Geo { lat, lon }));
        } else if args.get("lat").is_some() || args.get("lon").is_some() {
            bail!("lat and lon must be given together");
        }
        self.store.execute(CoreCommand::UpdateTag {
            id: id.clone(),
            patch,
        })?;
        Ok(render::tag_value(self.store.db(), &id))
    }

    fn tool_delete_tag(&mut self, args: &Value) -> Result<Value> {
        let id = resolve_tag(self.store.db(), &require_string(args, "id")?)?;
        self.store
            .execute(CoreCommand::DeleteTag { id: id.clone() })?;
        Ok(json!({"deleted": id.to_string()}))
    }

    // -------------------------------------------------------------- folders

    fn tool_list_folders(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let _ = args;
        let db = self.store.db();
        let folders: Vec<Value> = db
            .flatten_containers()
            .into_iter()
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
        Ok(json!({"folders": folders}))
    }

    fn tool_create_folder(&mut self, args: &Value) -> Result<Value> {
        let path = require_string(args, "path")?;
        let fullscreen = bool_arg(args, "fullscreen_reminder")?.unwrap_or(false);
        let id = self.ensure_folder_with_fullscreen(&path, fullscreen)?;
        Ok(json!({
            "id": id.to_string(),
            "short_id": id.short(),
            "path": self.store.db().folder_path(&id),
        }))
    }

    fn tool_rename_folder(&mut self, args: &Value) -> Result<Value> {
        let id = resolve_folder(self.store.db(), &require_string(args, "id")?)?;
        let name = require_string(args, "name")?;
        self.store.execute(CoreCommand::RenameFolder {
            id: id.clone(),
            name,
        })?;
        Ok(json!({
            "id": id.to_string(),
            "short_id": id.short(),
            "path": self.store.db().folder_path(&id),
        }))
    }

    fn tool_move_folder(&mut self, args: &Value) -> Result<Value> {
        let id = resolve_folder(self.store.db(), &require_string(args, "id")?)?;
        let parent = match string_arg(args, "parent")? {
            Some(path) if path.eq_ignore_ascii_case("none") => None,
            Some(path) => Some(resolve_folder(self.store.db(), &path)?),
            None => self
                .store
                .db()
                .folders
                .get(&id)
                .and_then(|folder| folder.parent.clone()),
        };
        let position = if let Some(before) = string_arg(args, "before")? {
            ContainerPosition::Before(ContainerId::Folder(resolve_folder(
                self.store.db(),
                &before,
            )?))
        } else if let Some(after) = string_arg(args, "after")? {
            ContainerPosition::After(ContainerId::Folder(resolve_folder(
                self.store.db(),
                &after,
            )?))
        } else if bool_arg(args, "start")?.unwrap_or(false) {
            ContainerPosition::Start
        } else {
            ContainerPosition::End
        };
        self.store.execute(CoreCommand::MoveFolder {
            id: id.clone(),
            placement: flowlist_core::command::ContainerPlacement { parent, position },
        })?;
        Ok(json!({
            "id": id.to_string(),
            "short_id": id.short(),
            "path": self.store.db().folder_path(&id),
        }))
    }

    fn tool_delete_folder(&mut self, args: &Value) -> Result<Value> {
        let id = resolve_folder(self.store.db(), &require_string(args, "id")?)?;
        self.store
            .execute(CoreCommand::DeleteFolder { id: id.clone() })?;
        Ok(json!({"deleted": id.to_string()}))
    }

    // --------------------------------------------------------- perspectives

    fn tool_list_perspectives(&mut self, _args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let db = self.store.db();
        let mut rows: Vec<&Perspective> = db.perspectives.values().collect();
        rows.sort_by_key(|perspective| perspective.position);
        Ok(json!({
            "perspectives": rows.iter().map(|perspective| perspective_value(perspective)).collect::<Vec<_>>(),
        }))
    }

    fn tool_create_perspective(&mut self, args: &Value) -> Result<Value> {
        let name = require_string(args, "name")?;
        let mut perspective = Perspective::new(name);
        apply_perspective_args(&mut perspective, args)?;
        let outcome = self
            .store
            .execute(CoreCommand::SavePerspective { perspective })?;
        let saved = outcome
            .affected
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("perspective was not saved"))?;
        let id = self.store.db().resolve_perspective(&saved)?;
        Ok(perspective_value(&self.store.db().perspectives[&id]))
    }

    fn tool_update_perspective(&mut self, args: &Value) -> Result<Value> {
        let id = find_perspective(self.store.db(), &require_string(args, "id")?)?;
        let mut perspective = self.store.db().perspectives[&id].clone();
        apply_perspective_args(&mut perspective, args)?;
        self.store
            .execute(CoreCommand::SavePerspective { perspective })?;
        Ok(perspective_value(&self.store.db().perspectives[&id]))
    }

    fn tool_delete_perspective(&mut self, args: &Value) -> Result<Value> {
        let id = find_perspective(self.store.db(), &require_string(args, "id")?)?;
        self.store
            .execute(CoreCommand::DeletePerspective { id: id.clone() })?;
        Ok(json!({"deleted": id.to_string()}))
    }

    // ----------------------------------------------------- routines & pomodoro

    fn sync_pomodoro(&mut self) {
        let at = now();
        let due = {
            let db = self.store.db();
            db.pomodoro.status == flowlist_core::model::PomodoroStatus::Running
                && db.pomodoro.remaining_at(at, &db.settings.pomodoro) == 0
        };
        if due {
            let _ = self.store.execute(CoreCommand::PomodoroTick);
        }
    }

    fn tool_list_routines(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let only_today = bool_arg(args, "today_only")?.unwrap_or(false);
        let today = local_date(now());
        let at = now();
        let routines: Vec<Value> = self
            .store
            .db()
            .routines
            .values()
            .filter(|routine| !only_today || routine.is_scheduled_on(today))
            .map(|routine| render::routine_value(self.store.db(), routine, at))
            .collect();
        Ok(json!({
            "date": today.format("%Y-%m-%d").to_string(),
            "routines": routines,
        }))
    }

    fn tool_create_routine(&mut self, args: &Value) -> Result<Value> {
        let title = require_string(args, "title")?;
        let mut routine = NewRoutine::new(title);
        if let Some(notes) = string_arg(args, "notes")? {
            routine.notes = notes;
        }
        if let Some(checks) = optional_u32(args, "checks_per_day")? {
            routine.checks_per_day = checks;
        }
        if args.get("weekdays").is_some_and(|value| !value.is_null()) {
            routine.weekdays = routine_weekday_mask(&string_array(args, "weekdays")?)?;
        } else if let Some(mask) = optional_u32(args, "weekdays_mask")? {
            routine.weekdays =
                u8::try_from(mask).map_err(|_| anyhow!("weekdays_mask must fit in a byte"))?;
        }
        if let Some(start) = string_arg(args, "start_date")? {
            routine.start_date = Some(parse_routine_date_arg(&start)?);
        }
        if let Some(end) = string_arg(args, "end_date")? {
            routine.end_date = Some(parse_routine_date_arg(&end)?);
        }
        if let Some(active) = bool_arg(args, "active")? {
            routine.active = active;
        }
        let outcome = self.store.execute(CoreCommand::CreateRoutine(routine))?;
        let id_spec = outcome
            .created
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("routine was not created"))?;
        let id = self.store.db().resolve_routine(&id_spec)?;
        let routine = self.store.db().routine(&id)?;
        Ok(render::routine_value(self.store.db(), routine, now()))
    }

    fn tool_update_routine(&mut self, args: &Value) -> Result<Value> {
        let spec = require_string(args, "id")?;
        let id = self.store.db().resolve_routine(&spec)?;
        let mut patch = RoutinePatch::default();
        patch.title = string_arg(args, "title")?;
        patch.notes = string_arg(args, "notes")?;
        patch.checks_per_day = optional_u32(args, "checks_per_day")?;
        if args.get("weekdays").is_some_and(|value| !value.is_null()) {
            patch.weekdays = Some(routine_weekday_mask(&string_array(args, "weekdays")?)?);
        } else if let Some(mask) = optional_u32(args, "weekdays_mask")? {
            patch.weekdays =
                Some(u8::try_from(mask).map_err(|_| anyhow!("weekdays_mask must fit in a byte"))?);
        }
        patch.active = bool_arg(args, "active")?;
        patch.start_date = routine_date_patch(args, "start_date")?;
        patch.end_date = routine_date_patch(args, "end_date")?;
        self.store.execute(CoreCommand::UpdateRoutine {
            id: id.clone(),
            patch,
        })?;
        let routine = self.store.db().routine(&id)?;
        Ok(render::routine_value(self.store.db(), routine, now()))
    }

    fn tool_check_routine(&mut self, args: &Value) -> Result<Value> {
        let spec = require_string(args, "id")?;
        let id = self.store.db().resolve_routine(&spec)?;
        let date = routine_date_arg(args, "date")?.unwrap_or_else(|| local_date(now()));
        self.store.execute(CoreCommand::CheckRoutine {
            id: id.clone(),
            date,
        })?;
        let routine = self.store.db().routine(&id)?;
        Ok(render::routine_value(self.store.db(), routine, now()))
    }

    fn tool_set_routine_checks(&mut self, args: &Value) -> Result<Value> {
        let spec = require_string(args, "id")?;
        let id = self.store.db().resolve_routine(&spec)?;
        let count = optional_u32(args, "count")?
            .ok_or_else(|| anyhow!("missing required argument: count"))?;
        let date = routine_date_arg(args, "date")?.unwrap_or_else(|| local_date(now()));
        self.store.execute(CoreCommand::SetRoutineChecks {
            id: id.clone(),
            date,
            count,
        })?;
        let routine = self.store.db().routine(&id)?;
        Ok(render::routine_value(self.store.db(), routine, now()))
    }

    fn tool_delete_routine(&mut self, args: &Value) -> Result<Value> {
        let spec = require_string(args, "id")?;
        let id = self.store.db().resolve_routine(&spec)?;
        self.store
            .execute(CoreCommand::DeleteRoutine { id: id.clone() })?;
        Ok(json!({"deleted": id.to_string(), "short_id": id.short()}))
    }

    fn tool_pomodoro_status(&mut self, _args: &Value) -> Result<Value> {
        self.sync_pomodoro();
        Ok(render::pomodoro_value(self.store.db(), now()))
    }

    fn tool_pomodoro_control(&mut self, args: &Value) -> Result<Value> {
        let action = require_string(args, "action")?;
        if action != "tick" {
            self.sync_pomodoro();
        }
        let command = match action.as_str() {
            "start" => {
                let task = match string_arg(args, "task")? {
                    Some(spec) if !spec.eq_ignore_ascii_case("none") => {
                        Some(self.store.db().resolve_task(&spec)?)
                    }
                    _ => None,
                };
                CoreCommand::PomodoroStart { task }
            }
            "pause" => CoreCommand::PomodoroPause,
            "resume" => CoreCommand::PomodoroResume,
            "skip" => CoreCommand::PomodoroSkip,
            "stop" => CoreCommand::PomodoroStop,
            "unlink" => CoreCommand::PomodoroUnlinkTask,
            "reset" => CoreCommand::PomodoroReset {
                all: bool_arg(args, "all")?.unwrap_or(false),
            },
            "tick" => CoreCommand::PomodoroTick,
            "configure" => {
                let mut config = self.store.db().settings.pomodoro.clone();
                if let Some(value) = optional_u32(args, "focus_min")? {
                    config.focus_min = value;
                }
                if let Some(value) = optional_u32(args, "short_break_min")? {
                    config.short_break_min = value;
                }
                if let Some(value) = optional_u32(args, "long_break_min")? {
                    config.long_break_min = value;
                }
                if let Some(value) = optional_u32(args, "cycles_before_long_break")? {
                    config.cycles_before_long_break = value;
                }
                if let Some(value) = bool_arg(args, "auto_start_breaks")? {
                    config.auto_start_breaks = value;
                }
                if let Some(value) = bool_arg(args, "auto_start_focus")? {
                    config.auto_start_focus = value;
                }
                CoreCommand::PomodoroSetConfig { config }
            }
            other => {
                bail!(
                    "unknown pomodoro action: {other} (start, pause, resume, skip, stop, unlink, reset, tick or configure)"
                )
            }
        };
        let outcome = self.store.execute(command)?;
        Ok(json!({
            "message": outcome.message,
            "pomodoro": render::pomodoro_value(self.store.db(), now()),
        }))
    }

    // -------------------------------------------------------------- settings

    fn tool_get_settings(&mut self, _args: &Value) -> Result<Value> {
        self.store.refresh()?;
        Ok(render::settings_value(self.store.db()))
    }

    fn tool_update_settings(&mut self, args: &Value) -> Result<Value> {
        let patch = settings_patch(args, self.store.db())?;
        self.store.execute(CoreCommand::UpdateSettings(patch))?;
        Ok(render::settings_value(self.store.db()))
    }

    // --------------------------------------------------------------- review

    fn tool_review_list(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let _ = args;
        let db = self.store.db();
        let ids = query::review_projects(db, now());
        Ok(json!({
            "projects": ids.iter().map(|id| render::project_value(db, id)).collect::<Vec<_>>(),
        }))
    }

    fn tool_complete_review(&mut self, args: &Value) -> Result<Value> {
        let id = self
            .store
            .db()
            .resolve_project(&require_string(args, "id")?)?;
        let reviewed_on = match string_arg(args, "on")? {
            Some(value) => flowlist_core::parse::parse_date(&value, now())?,
            None => local_date(now()),
        };
        self.store.execute(CoreCommand::CompleteReview {
            id: id.clone(),
            reviewed_on,
        })?;
        Ok(render::project_value(self.store.db(), &id))
    }

    // ------------------------------------------------------------- library

    fn tool_stats(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let _ = args;
        let counts = stats::compute(self.store.db(), now());
        Ok(render::stats_value(&counts))
    }

    fn tool_undo(&mut self, args: &Value, redo: bool) -> Result<Value> {
        let steps = args
            .get("steps")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as usize;
        let mut labels = Vec::new();
        for _ in 0..steps {
            let outcome = if redo {
                self.store.redo()?
            } else {
                self.store.undo()?
            };
            labels.push(outcome.label);
        }
        Ok(json!({"steps": labels}))
    }

    fn tool_export(&mut self, args: &Value) -> Result<Value> {
        let format = string_arg(args, "format")?.unwrap_or_else(|| "json".to_string());
        let content = match format.to_lowercase().as_str() {
            "json" => export::to_json(self.store.db())?,
            "taskpaper" | "tp" => taskpaper::export(self.store.db()),
            other => bail!("unknown export format: {other}"),
        };
        Ok(json!({"format": format, "content": content}))
    }

    fn tool_import(&mut self, args: &Value) -> Result<Value> {
        let data = require_string(args, "data")?;
        let format = string_arg(args, "format")?.unwrap_or_else(|| "auto".to_string());
        let normalised = format.to_lowercase();
        let resolved = match normalised.as_str() {
            "auto" => {
                if data.trim_start().starts_with('{') {
                    "json"
                } else {
                    "taskpaper"
                }
            }
            other => other,
        };
        let db = match resolved {
            "json" => export::from_json(&data)?,
            "taskpaper" | "tp" => taskpaper::import(&data)?,
            other => bail!("unknown import format: {other}"),
        };
        let mode = if bool_arg(args, "merge")?.unwrap_or(false) {
            ImportMode::Merge
        } else {
            ImportMode::Replace
        };
        let outcome = self.store.execute(CoreCommand::Import { db, mode })?;
        Ok(json!({
            "label": outcome.label,
            "message": outcome.message,
            "tasks": self.store.db().tasks.len(),
            "projects": self.store.db().projects.len(),
        }))
    }

    fn tool_library_info(&mut self, args: &Value) -> Result<Value> {
        self.store.refresh()?;
        let _ = args;
        let db = self.store.db();
        let counts = stats::compute(db, now());
        let paths = self.store.paths();
        Ok(json!({
            "name": "Flowlist",
            "version": SERVER_VERSION,
            "schema_version": persist::SCHEMA_VERSION,
            "revision": self.store.revision(),
            "root": paths.root.display().to_string(),
            "data_file": paths.data().display().to_string(),
            "history_file": paths.history().display().to_string(),
            "can_undo": self.store.can_undo(),
            "can_redo": self.store.can_redo(),
            "undo_label": self.store.undo_label(),
            "redo_label": self.store.redo_label(),
            "stats": render::stats_value(&counts),
            "builtin_perspectives": BuiltinPerspective::ALL.iter().map(|perspective| json!({
                "slug": perspective.slug(),
                "name": perspective.label(),
            })).collect::<Vec<_>>(),
        }))
    }

    // -------------------------------------------------------------- helpers

    fn ensure_folder(&mut self, path: &str) -> Result<FolderId> {
        self.ensure_folder_with_fullscreen(path, false)
    }

    fn ensure_folder_with_fullscreen(
        &mut self,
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
            let siblings = self.store.db().container_children(parent.clone()).to_vec();
            let existing = siblings.into_iter().find_map(|container| match container {
                ContainerId::Folder(id) => self
                    .store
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
                    let outcome = self.store.execute(CoreCommand::CreateFolder {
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
                    self.store.db().resolve_folder(&created)?
                }
            });
        }
        parent.ok_or_else(|| anyhow!("empty folder path"))
    }

    fn ensure_tag_chain(&mut self, path: &str) -> Result<TagId> {
        let mut parent: Option<TagId> = None;
        for part in path
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            let siblings: Vec<TagId> = match &parent {
                Some(id) => self.store.db().tag_children(id).to_vec(),
                None => self.store.db().tag_roots().to_vec(),
            };
            let existing = siblings.into_iter().find(|id| {
                self.store
                    .db()
                    .tags
                    .get(id)
                    .is_some_and(|tag| tag.name.eq_ignore_ascii_case(part))
            });
            parent = Some(match existing {
                Some(id) => id,
                None => {
                    let outcome = self.store.execute(CoreCommand::CreateTag {
                        name: part.to_string(),
                        parent: parent.clone(),
                        status: TagStatus::Available,
                        location: None,
                        position: Position::End,
                    })?;
                    let created = outcome.created.first().cloned().unwrap_or_default();
                    self.store.db().resolve_tag(&created)?
                }
            });
        }
        parent.ok_or_else(|| anyhow!("empty tag path"))
    }

    fn read_resource(&mut self, params: &Value) -> Result<Value> {
        let uri = params
            .get("uri")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("resources/read requires a uri"))?;
        match uri {
            "flowlist://library/summary" => {
                self.store.refresh()?;
                let db = self.store.db();
                let counts = stats::compute(db, now());
                let summary = json!({
                    "root": self.store.paths().root.display().to_string(),
                    "revision": self.store.revision(),
                    "counts": render::stats_value(&counts),
                    "review": query::review_projects(db, now()).iter().map(|id| render::project_value(db, id)).collect::<Vec<_>>(),
                });
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": serde_json::to_string_pretty(&summary)?,
                    }]
                }))
            }
            other => bail!("unknown resource: {other}"),
        }
    }
}

fn is_modern(params: &Value) -> bool {
    params
        .get("_meta")
        .and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion"))
        .is_some()
        || params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .is_some_and(|version| version >= MODERN_PROTOCOL)
}

fn capabilities() -> Value {
    json!({
        "tools": {"listChanged": false},
        "resources": {"subscribe": false, "listChanged": false},
        "prompts": {"listChanged": false},
        "logging": {},
    })
}

fn discover() -> Value {
    json!({
        "supportedVersions": SUPPORTED_PROTOCOLS,
        "capabilities": capabilities(),
        "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
    })
}

fn resources_list() -> Vec<Value> {
    vec![json!({
        "uri": "flowlist://library/summary",
        "name": "Library summary",
        "description": "Counts, review queue and library location",
        "mimeType": "application/json",
    })]
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message},
    })
}

// ------------------------------------------------------------------- schemas

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
    })
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn s(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

fn b(description: &str) -> Value {
    json!({"type": "boolean", "description": description})
}

fn n(description: &str) -> Value {
    json!({"type": "integer", "description": description})
}

fn arr(description: &str) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "description": description})
}

fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "capture",
            "Add a task. Supports quick-entry text in `title`, or explicit project/tags/due/defer/estimate fields.",
            schema(
                json!({
                    "title": s("Task title (quick-entry syntax allowed: #tag ::Project @1 due:tomorrow planned:(next monday) est:30m !; @1/@2/@3 set priority)"),
                    "notes": s("Notes"),
                    "project": s("Project or Folder/Project path; created when missing"),
                    "tags": arr("Tag paths such as [\"Errands\", \"Errands/Phone\"]"),
                    "parent": s("Parent task id"),
                    "due": s("Natural-language due date, e.g. tomorrow, next friday 5pm, 2026-12-01"),
                    "defer": s("Natural-language defer date"),
                    "planned": s("Natural-language planned date (never changes availability)"),
                    "estimate_min": n("Estimated minutes"),
                    "flagged": b("Flag the task"),
                    "priority": s("low | medium | high, or null to clear"),
                    "alerts": s("Alerts such as due:-15m, defer, planned:+1h"),
                    "repeat": s("Repeat rule, e.g. every 2 weeks after completion"),
                    "sequential": b("Work through subtasks in order"),
                    "fullscreen_reminder": b("Opt this task into full-screen reminders"),
                    "attachments": arr("Local file paths or http(s) links to reference"),
                }),
                &["title"],
            ),
        ),
        tool(
            "add_task",
            "Alias of capture.",
            schema(
                json!({
                    "title": s("Task title"),
                    "notes": s("Notes"),
                    "project": s("Project path"),
                    "tags": arr("Tag paths"),
                    "parent": s("Parent task id"),
                    "due": s("Due date"),
                    "defer": s("Defer date"),
                    "planned": s("Planned date"),
                    "estimate_min": n("Estimated minutes"),
                    "flagged": b("Flag the task"),
                    "priority": s("low | medium | high"),
                    "alerts": s("Extra relative alerts such as due:-15m, defer"),
                    "removed_notifications": arr("Default notification types to remove: defer, planned, latest_start, due"),
                    "custom_notifications": arr("Absolute custom notification dates"),
                    "repeat": s("Repeat rule"),
                    "sequential": b("Sequential children"),
                    "fullscreen_reminder": b("Opt this task into full-screen reminders"),
                }),
                &["title"],
            ),
        ),
        tool(
            "get_task",
            "Fetch one task by id or unique id prefix.",
            schema(json!({"id": s("Task id or prefix")}), &["id"]),
        ),
        tool(
            "update_task",
            "Update a task. Omit a field to leave it unchanged; send null (or \"none\") to clear a date, estimate, project or parent.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "title": s("New title"),
                    "notes": s("New notes"),
                    "due": s("Due date, or null to clear"),
                    "defer": s("Defer date, or null to clear"),
                    "planned": s("Planned date, or null to clear"),
                    "estimate_min": n("Estimated minutes, or null to clear"),
                    "estimate": s("Duration string such as 1h30m"),
                    "flagged": b("Flag state"),
                    "priority": s("low | medium | high, or null to clear"),
                    "alerts": s("Extra relative alerts such as due:-15m, defer; none clears them"),
                    "removed_notifications": arr("Default notification types to remove: defer, planned, latest_start, due"),
                    "custom_notifications": arr("Absolute custom notification dates, or null/[] to clear"),
                    "repeat": s("Repeat rule, or null to clear"),
                    "project": s("Project path, or null to move to the inbox"),
                    "parent": s("Parent task id, or null to clear"),
                    "sequential": b("Sequential children"),
                    "step_mode": s("parallel | sequential | one_off"),
                    "fullscreen_reminder": b("Opt this task into full-screen reminders"),
                    "attachments": arr("Replace the task's attachment paths and links"),
                    "clear_attachments": b("Remove every attachment"),
                }),
                &["id"],
            ),
        ),
        tool(
            "complete_task",
            "Complete a task (or reopen it with completed=false). Completing a repeating task creates its next occurrence.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "completed": b("Defaults to true; false reopens the task"),
                }),
                &["id"],
            ),
        ),
        tool(
            "delete_task",
            "Move a task and all of its subtasks to Trash. Set series to move every occurrence of a repeating task too. Use purge_tasks to delete permanently.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "series": b("Move the whole repeating series to Trash"),
                }),
                &["id"],
            ),
        ),
        tool(
            "list_trash",
            "List tasks currently in Trash.",
            schema(json!({}), &[]),
        ),
        tool(
            "restore_tasks",
            "Restore one or more tasks (and their subtrees) from Trash.",
            schema(json!({"ids": arr("Task ids or prefixes")}), &["ids"]),
        ),
        tool(
            "purge_tasks",
            "Permanently delete one or more tasks from Trash.",
            schema(json!({"ids": arr("Task ids or prefixes")}), &["ids"]),
        ),
        tool(
            "empty_trash",
            "Permanently delete every task currently in Trash.",
            schema(json!({}), &[]),
        ),
        tool(
            "move_task",
            "Move a task to the inbox, a project or another task.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "project": s("Destination project path"),
                    "parent": s("Destination parent task id"),
                    "inbox": b("Move to the inbox"),
                    "before": s("Place before this sibling task id"),
                    "after": s("Place after this sibling task id"),
                }),
                &["id"],
            ),
        ),
        tool(
            "convert_task_to_project",
            "Turn a task and its top-level subtasks into a project, in one undoable step.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "folder": s("Folder path for the new project"),
                }),
                &["id"],
            ),
        ),
        tool(
            "set_task_tags",
            "Add or remove tags on a task.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "add": arr("Tag paths to add"),
                    "remove": arr("Tag paths or ids to remove"),
                }),
                &["id"],
            ),
        ),
        tool(
            "list_checklist",
            "List the checklist items of a task with their ids and completion state.",
            schema(json!({"id": s("Task id or prefix")}), &["id"]),
        ),
        tool(
            "add_checklist_item",
            "Append a checklist item to a task. Checklist items are lightweight steps and never appear as tasks.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "title": s("Checklist item title"),
                    "position": n("Insert before this zero-based index; omit to append"),
                }),
                &["id", "title"],
            ),
        ),
        tool(
            "update_checklist_item",
            "Rename a checklist item or mark it complete/incomplete.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "item": s("Checklist item id or prefix"),
                    "title": s("New title"),
                    "completed": b("Completion state"),
                }),
                &["id", "item"],
            ),
        ),
        tool(
            "delete_checklist_item",
            "Remove a checklist item from a task.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "item": s("Checklist item id or prefix"),
                }),
                &["id", "item"],
            ),
        ),
        tool(
            "move_checklist_item",
            "Move a checklist item to a zero-based index.",
            schema(
                json!({
                    "id": s("Task id or prefix"),
                    "item": s("Checklist item id or prefix"),
                    "to": n("Destination index"),
                }),
                &["id", "item", "to"],
            ),
        ),
        tool(
            "list_tasks",
            "List tasks using a built-in view (inbox, today, projects, forecast, flagged, tags, completed, changed, attachments, nearby, review) or a filter.",
            schema(
                json!({
                    "view": s("all | inbox | today | projects | forecast | flagged | tags | completed | changed | attachments | nearby | review | trash | custom"),
                    "perspective": s("Custom perspective name or id (with view=custom)"),
                    "project": s("Project path filter"),
                    "folder": s("Folder path filter (includes child folders)"),
                    "tags": arr("Tag paths; all must match"),
                    "search": s("Text search filter"),
                    "available": b("Only currently available tasks"),
                    "flagged": b("Only flagged tasks"),
                    "inbox": b("Only inbox tasks"),
                    "completed": b("Only completed tasks"),
                    "priority": s("low | medium | high"),
                    "due": s("Due window: today, overdue, tomorrow, next7, next30, none, or a date"),
                    "planned": s("Planned window: today, overdue, tomorrow, next7, next30, none, or a date"),
                    "filter": s("A JSON FilterNode tree, used instead of the shorthand filters"),
                    "sort": s("manual | due | defer | planned | name | priority | flagged | estimate | created | completed | due_flagged | tag | added | changed | dropped | review"),
                    "group": s("none | project | folder | tag | tags_combined | due | defer | planned | completed | dropped | added | changed | review | flagged | estimate"),
                    "show_completed": b("Include completed tasks"),
                    "limit": n("Maximum number of rows"),
                }),
                &[],
            ),
        ),
        tool(
            "search",
            "Search tasks, projects, folders, tags and perspectives.",
            schema(
                json!({
                    "query": s("Search text"),
                    "limit": n("Maximum hits (default 25)"),
                }),
                &["query"],
            ),
        ),
        tool(
            "list_projects",
            "List projects in library order.",
            schema(
                json!({"include_closed": b("Include done, dropped and archived projects")}),
                &[],
            ),
        ),
        tool(
            "create_project",
            "Create a project, optionally inside a folder path.",
            schema(
                json!({
                    "name": s("Project name or Folder/Project path"),
                    "folder": s("Folder path; created when missing"),
                    "notes": s("Project notes"),
                    "due": s("Due date"),
                    "defer": s("Defer date"),
                    "planned": s("Planned date; never changes availability"),
                    "review_interval_days": n("Review interval in days"),
                    "kind": s("parallel | sequential | single_actions"),
                    "sequential": b("Work through top-level tasks in order"),
                    "complete_with_last_action": b("Mark the project done when its last task is completed"),
                    "archived": b("Hide the project in Archive; false restores it"),
                    "fullscreen_reminder": b("Opt the project into full-screen reminders"),
                    "icon": s("project | folder | star | briefcase | home | heart | book | code | rocket | coffee, or one emoji"),
                    "attachments": arr("Local file paths or http(s) links to reference"),
                }),
                &["name"],
            ),
        ),
        tool(
            "update_project",
            "Update a project.",
            schema(
                json!({
                    "id": s("Project id or prefix"),
                    "name": s("New name"),
                    "notes": s("New notes"),
                    "folder": s("Folder path, or null to move to the root"),
                    "due": s("Due date, or null"),
                    "defer": s("Defer date, or null"),
                    "planned": s("Planned date, or null"),
                    "review_interval_days": n("Review interval in days"),
                    "next_review": s("Next review date"),
                    "kind": s("parallel | sequential | single_actions"),
                    "sequential": b("Sequential tasks"),
                    "complete_with_last_action": b("Mark the project done when its last task is completed"),
                    "fullscreen_reminder": b("Opt the project into full-screen reminders"),
                    "icon": s("project | folder | star | briefcase | home | heart | book | code | rocket | coffee, or one emoji"),
                    "attachments": arr("Replace the project's attachment paths and links"),
                    "clear_attachments": b("Remove every attachment"),
                    "alerts": s("Extra relative alerts such as due:-15m, defer; none clears them"),
                    "removed_notifications": arr("Default notification types to remove: defer, planned, latest_start, due"),
                    "custom_notifications": arr("Absolute custom notification dates, or null/[] to clear"),
                }),
                &["id"],
            ),
        ),
        tool(
            "set_project_status",
            "Set a project to active, on-hold, done or dropped.",
            schema(
                json!({
                    "id": s("Project id or prefix"),
                    "status": s("active | on-hold | done | dropped"),
                }),
                &["id", "status"],
            ),
        ),
        tool(
            "archive_projects",
            "Archive projects, or unarchive them with archived: false.",
            schema(
                json!({
                    "ids": arr("Project ids or unambiguous prefixes"),
                    "archived": b("true archives (default), false unarchives"),
                }),
                &["ids"],
            ),
        ),
        tool(
            "archive_folder",
            "Archive every project inside a folder, or unarchive them with archived: false.",
            schema(
                json!({
                    "folder": s("Folder id, prefix or path"),
                    "archived": b("true archives (default), false unarchives"),
                }),
                &["folder"],
            ),
        ),
        tool(
            "delete_project",
            "Delete a project and move its tasks to Trash.",
            schema(
                json!({
                    "id": s("Project id or prefix"),
                }),
                &["id"],
            ),
        ),
        tool(
            "list_tags",
            "List tags with usage counts.",
            schema(json!({}), &[]),
        ),
        tool(
            "create_tag",
            "Create a tag (nested paths supported).",
            schema(
                json!({
                    "path": s("Tag path such as Errands/Phone"),
                    "status": s("available | blocked | on-hold"),
                    "lat": json!({"type": "number", "description": "Latitude"}),
                    "lon": json!({"type": "number", "description": "Longitude"}),
                }),
                &["path"],
            ),
        ),
        tool(
            "update_tag",
            "Rename a tag or change its parent, status or location.",
            schema(
                json!({
                    "id": s("Tag id or path"),
                    "name": s("New tag name"),
                    "parent": s("Parent tag path, or null/none for the root"),
                    "status": s("available | blocked | on-hold"),
                    "lat": json!({"type": "number", "description": "Latitude"}),
                    "lon": json!({"type": "number", "description": "Longitude"}),
                    "clear_location": b("Remove the stored location"),
                }),
                &["id"],
            ),
        ),
        tool(
            "delete_tag",
            "Delete a tag and remove it from tasks.",
            schema(json!({"id": s("Tag id or path")}), &["id"]),
        ),
        tool(
            "list_folders",
            "List folders and their project counts.",
            schema(json!({}), &[]),
        ),
        tool(
            "create_folder",
            "Create a folder (nested paths supported).",
            schema(
                json!({
                    "path": s("Folder path"),
                    "fullscreen_reminder": b("Opt every project and task in the folder into full-screen reminders"),
                }),
                &["path"],
            ),
        ),
        tool(
            "rename_folder",
            "Rename a folder without moving it.",
            schema(
                json!({
                    "id": s("Folder id, prefix or path"),
                    "name": s("New folder name"),
                }),
                &["id", "name"],
            ),
        ),
        tool(
            "move_folder",
            "Move or reorder a folder in the container tree.",
            schema(
                json!({
                    "id": s("Folder id, prefix or path"),
                    "parent": s("Destination parent folder path, or null/none for the root"),
                    "before": s("Place before this sibling folder id"),
                    "after": s("Place after this sibling folder id"),
                    "start": b("Place first in the destination"),
                }),
                &["id"],
            ),
        ),
        tool(
            "delete_folder",
            "Delete a folder, its nested folders and their projects; tasks move to Trash.",
            schema(json!({"id": s("Folder id, prefix or path")}), &["id"]),
        ),
        tool(
            "list_perspectives",
            "List custom saved perspectives with their filter, grouping, sort and presentation.",
            schema(json!({}), &[]),
        ),
        tool(
            "create_perspective",
            "Create a custom saved perspective.",
            schema(
                json!({
                    "name": s("Perspective name"),
                    "filter": s("A JSON FilterNode tree"),
                    "group_by": s("none | project | folder | tag | tags_combined | due | defer | planned | completed | dropped | added | changed | review | flagged | estimate"),
                    "sort": s("manual | due | defer | planned | name | priority | flagged | estimate | created | completed | due_flagged | tag | added | changed | dropped | review"),
                    "project_group_by": s("How matching projects group"),
                    "project_sort": s("How matching projects sort"),
                    "show_completed": b("Include completed tasks"),
                    "position": n("Rail position"),
                    "pinned": b("Keep this view above the saved views"),
                    "icon": s("A named icon or one emoji, or null to clear"),
                    "description": s("One-line description shown under the view title"),
                }),
                &["name"],
            ),
        ),
        tool(
            "update_perspective",
            "Update a saved perspective. Omit a field to leave it unchanged.",
            schema(
                json!({
                    "id": s("Perspective id, short id or name"),
                    "name": s("New name"),
                    "filter": s("A JSON FilterNode tree"),
                    "group_by": s("Grouping"),
                    "sort": s("Sort order"),
                    "project_group_by": s("How matching projects group"),
                    "project_sort": s("How matching projects sort"),
                    "show_completed": b("Include completed tasks"),
                    "position": n("Rail position"),
                    "pinned": b("Pin the view"),
                    "icon": s("A named icon or one emoji, or null to clear"),
                    "description": s("One-line description"),
                }),
                &["id"],
            ),
        ),
        tool(
            "delete_perspective",
            "Delete a saved perspective.",
            schema(
                json!({"id": s("Perspective id, short id or name")}),
                &["id"],
            ),
        ),
        tool(
            "get_settings",
            "Read library-wide settings.",
            schema(json!({}), &[]),
        ),
        tool(
            "update_settings",
            "Change library-wide settings. Omit a field to leave it unchanged.",
            schema(
                json!({
                    "default_review_days": n("Default project review interval"),
                    "show_completed_days": n("Days completed tasks stay in the Completed view"),
                    "changed_days": n("Days the Changed view looks back"),
                    "week_starts_on": n("0 = Monday … 6 = Sunday"),
                    "due_soon_days": n("Days ahead that count as Due Soon"),
                    "default_due_time": s("HH:MM or null"),
                    "default_defer_time": s("HH:MM or null"),
                    "current_location": s("lat,lon or an object with lat and lon, or null"),
                    "nearby_radius_km": json!({"type": "number", "description": "Nearby radius in kilometres"}),
                    "trash_retention_days": n("0 keeps Trash forever"),
                    "forecast_due_counts": b("Count only due work in Forecast badges"),
                    "forecast_tag": s("Tag path whose undated actions enter Forecast, or null"),
                    "forecast_flagged": b("Show flagged undated actions in Forecast"),
                    "default_defer_notification": b("Notify on defer dates by default"),
                    "default_planned_notification": b("Notify on planned dates by default"),
                    "default_latest_start_notification": b("Notify at the latest start time by default"),
                    "default_due_notification": b("Notify on due dates by default"),
                    "default_custom_notification_time": s("HH:MM used by date-only custom notifications, or null"),
                    "auto_archive_closed_projects": b("Move done/dropped projects to Archive"),
                    "column_header_align": s("Columns header alignment: left, center or right"),
                    "column_value_align": s("Columns value alignment: left, center or right"),
                }),
                &[],
            ),
        ),
        tool(
            "review_list",
            "List projects that are due for review.",
            schema(json!({}), &[]),
        ),
        tool(
            "complete_review",
            "Mark a project reviewed and schedule the next review.",
            schema(
                json!({
                    "id": s("Project id or prefix"),
                    "on": s("Review date (defaults to today)"),
                }),
                &["id"],
            ),
        ),
        tool(
            "stats",
            "Library counters: open, available, flagged, due, overdue, projects and review queue.",
            schema(json!({}), &[]),
        ),
        tool(
            "undo",
            "Undo the most recent change(s).",
            schema(json!({"steps": n("Number of undo steps (default 1)")}), &[]),
        ),
        tool(
            "redo",
            "Redo undone change(s).",
            schema(json!({"steps": n("Number of redo steps (default 1)")}), &[]),
        ),
        tool(
            "export_library",
            "Export the whole library as JSON or TaskPaper.",
            schema(json!({"format": s("json | taskpaper")}), &[]),
        ),
        tool(
            "import_library",
            "Import a JSON or TaskPaper library, replacing or merging.",
            schema(
                json!({
                    "data": s("Document contents"),
                    "format": s("auto | json | taskpaper"),
                    "merge": b("Merge instead of replacing"),
                }),
                &["data"],
            ),
        ),
        tool(
            "list_routines",
            "List daily routines with today's check progress and streaks. today_only restricts to routines scheduled today.",
            schema(
                json!({"today_only": b("Only routines scheduled today")}),
                &[],
            ),
        ),
        tool(
            "create_routine",
            "Create a daily routine that expects several checks per scheduled day, e.g. brush teeth 3 times a day.",
            schema(
                json!({
                    "title": s("Routine title, e.g. Brush teeth"),
                    "notes": s("Notes"),
                    "checks_per_day": n("Checks expected each scheduled day, 1-12"),
                    "weekdays": arr("Weekday codes the routine runs on: mon, tue, wed, thu, fri, sat, sun (omit for daily)"),
                    "weekdays_mask": n("Alternative weekday bitmask, Monday first (bit 0 = Monday)"),
                    "start_date": s("First scheduled date, YYYY-MM-DD"),
                    "end_date": s("Last scheduled date, YYYY-MM-DD"),
                    "active": b("Whether the routine is active (default true)"),
                }),
                &["title"],
            ),
        ),
        tool(
            "update_routine",
            "Update a routine. Omit a field to leave it unchanged; send null start_date/end_date to clear a bound.",
            schema(
                json!({
                    "id": s("Routine id or prefix"),
                    "title": s("New title"),
                    "notes": s("New notes"),
                    "checks_per_day": n("Checks expected each scheduled day, 1-12"),
                    "weekdays": arr("Weekday codes: mon, tue, wed, thu, fri, sat, sun"),
                    "weekdays_mask": n("Alternative weekday bitmask, Monday first"),
                    "start_date": s("First scheduled date YYYY-MM-DD, or null to clear"),
                    "end_date": s("Last scheduled date YYYY-MM-DD, or null to clear"),
                    "active": b("Pause (false) or resume (true) the routine"),
                }),
                &["id"],
            ),
        ),
        tool(
            "check_routine",
            "Record one more check on a routine for a date (default today). Reaching checks_per_day completes the day.",
            schema(
                json!({
                    "id": s("Routine id or prefix"),
                    "date": s("Local date YYYY-MM-DD (default today)"),
                }),
                &["id"],
            ),
        ),
        tool(
            "set_routine_checks",
            "Set a routine's check count for a date directly (default today).",
            schema(
                json!({
                    "id": s("Routine id or prefix"),
                    "count": n("Checks done that day, 0 up to checks_per_day"),
                    "date": s("Local date YYYY-MM-DD (default today)"),
                }),
                &["id", "count"],
            ),
        ),
        tool(
            "delete_routine",
            "Delete a routine and its check history (undoable).",
            schema(json!({"id": s("Routine id or prefix")}), &["id"]),
        ),
        tool(
            "pomodoro_status",
            "Show the pomodoro timer: phase, status, remaining time, cycle, completed sessions, linked task and config. Advances a due phase first.",
            schema(json!({}), &[]),
        ),
        tool(
            "pomodoro_control",
            "Control the pomodoro timer. action: start (optional task to link), pause, resume, skip, stop, unlink, reset (all=true starts a new set), tick (advance if due), or configure (focus_min, short_break_min, long_break_min, cycles_before_long_break, auto_start_breaks, auto_start_focus).",
            schema(
                json!({
                    "action": s("start | pause | resume | skip | stop | unlink | reset | tick | configure"),
                    "task": s("Task id or prefix to link on start; omit to keep the current link"),
                    "all": b("For reset: true starts a completely new set"),
                    "focus_min": n("Focus minutes for configure, 1-180"),
                    "short_break_min": n("Short break minutes for configure, 1-180"),
                    "long_break_min": n("Long break minutes for configure, 1-180"),
                    "cycles_before_long_break": n("Focus sessions before a long break, 1-12"),
                    "auto_start_breaks": b("Auto-start breaks after a completed focus"),
                    "auto_start_focus": b("Auto-start focus after a break"),
                }),
                &["action"],
            ),
        ),
        tool(
            "library_info",
            "Paths, schema revision, undo state, counters and built-in perspectives.",
            schema(json!({}), &[]),
        ),
    ]
}

// ------------------------------------------------------------------- helpers

fn routine_weekday_mask(values: &[String]) -> Result<u8> {
    let mut mask = 0u8;
    for value in values {
        let day = parse_weekday(value)
            .ok_or_else(|| anyhow!("unknown weekday “{value}” (use mon, tue, wed, …)"))?;
        mask |= 1u8 << day.num_days_from_monday();
    }
    Ok(mask)
}

fn parse_routine_date_arg(value: &str) -> Result<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .map_err(|_| anyhow!("date must be YYYY-MM-DD, got “{value}”"))
}

fn routine_date_arg(args: &Value, key: &str) -> Result<Option<chrono::NaiveDate>> {
    match string_arg(args, key)? {
        Some(value) => Ok(Some(parse_routine_date_arg(&value)?)),
        None => Ok(None),
    }
}

/// A present `null` clears the bound; an absent field leaves it unchanged.
fn routine_date_patch(args: &Value, key: &str) -> Result<Option<Option<chrono::NaiveDate>>> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) => Ok(Some(Some(parse_routine_date_arg(value)?))),
        Some(_) => bail!("{key} must be a YYYY-MM-DD string or null"),
    }
}

fn require_string(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow!("missing required argument: {key}"))
}

fn string_arg(args: &Value, key: &str) -> Result<Option<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => bail!("{key} must be a string or null"),
    }
}

fn bool_arg(args: &Value, key: &str) -> Result<Option<bool>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        _ => bail!("{key} must be true, false or null"),
    }
}

fn string_array(args: &Value, key: &str) -> Result<Vec<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| anyhow!("{key} values must be strings"))
            })
            .collect(),
        _ => bail!("{key} must be an array of strings"),
    }
}

fn optional_u32(args: &Value, key: &str) -> Result<Option<u32>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => {
            let value = number
                .as_u64()
                .ok_or_else(|| anyhow!("{key} must be a whole number"))?;
            u32::try_from(value)
                .map(Some)
                .map_err(|_| anyhow!("{key} is too large"))
        }
        _ => bail!("{key} must be a whole number or null"),
    }
}

fn id_list(args: &Value, key: &str) -> Result<Vec<String>> {
    match args.get(key) {
        Some(Value::String(value)) => Ok(vec![value.clone()]),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| anyhow!("{key} values must be strings"))
            })
            .collect(),
        _ => bail!("missing required argument: {key}"),
    }
}

fn stamp_patch(
    args: &Value,
    key: &str,
    reference: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Option<Stamp>>> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("none") => Ok(Some(None)),
        Some(Value::String(value)) => Ok(Some(Some(parse_stamp(value, reference)?))),
        _ => bail!("{key} must be a date string or null"),
    }
}

fn repeat_patch(
    args: &Value,
    reference: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Option<flowlist_core::model::RepeatRule>>> {
    match args.get("repeat") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("none") => Ok(Some(None)),
        Some(Value::String(value)) => Ok(Some(Some(parse_repeat(value, reference)?))),
        _ => bail!("repeat must be a string or null"),
    }
}

fn estimate_patch(args: &Value) -> Result<Option<Option<u32>>> {
    match args.get("estimate_min") {
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::Number(number)) => {
            let value = number
                .as_u64()
                .ok_or_else(|| anyhow!("estimate_min must be a whole number of minutes"))?;
            let value = u32::try_from(value).map_err(|_| anyhow!("estimate_min is too large"))?;
            if value == 0 {
                bail!("estimate_min must be greater than zero");
            }
            Ok(Some(Some(value)))
        }
        Some(Value::String(value)) => {
            if value.eq_ignore_ascii_case("none") {
                Ok(Some(None))
            } else {
                Ok(Some(Some(parse_duration(value)?)))
            }
        }
        None => match args.get("estimate") {
            Some(Value::String(value)) => {
                if value.eq_ignore_ascii_case("none") {
                    Ok(Some(None))
                } else {
                    Ok(Some(Some(parse_duration(value)?)))
                }
            }
            _ => Ok(None),
        },
        _ => bail!("estimate_min must be a number or null"),
    }
}

fn project_patch(args: &Value) -> Result<Option<Option<ProjectId>>> {
    match args.get("project") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("inbox") => Ok(Some(None)),
        Some(Value::String(_)) => Ok(Some(None)),
        _ => bail!("project must be a path or null"),
    }
}

fn parent_patch(args: &Value) -> Result<Option<Option<TaskId>>> {
    match args.get("parent") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("none") => Ok(Some(None)),
        Some(Value::String(_)) => Ok(Some(None)),
        _ => bail!("parent must be a task id or null"),
    }
}

fn folder_patch(args: &Value) -> Result<Option<Option<String>>> {
    match args.get("folder") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) => Ok(Some(Some(value.clone()))),
        _ => bail!("folder must be a path or null"),
    }
}

fn optional_stamp(
    args: &Value,
    key: &str,
    reference: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Stamp>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(parse_stamp(value, reference)?)),
        _ => bail!("{key} must be a date string"),
    }
}

fn perspective_value(perspective: &Perspective) -> Value {
    json!({
        "id": perspective.id.to_string(),
        "short_id": perspective.id.short(),
        "name": perspective.name,
        "filter": perspective.filter,
        "group_by": perspective.group_by.slug(),
        "sort": perspective.sort.slug(),
        "project_group_by": perspective.project_group_by.slug(),
        "project_sort": perspective.project_sort.slug(),
        "show_completed": perspective.show_completed,
        "position": perspective.position,
        "pinned": perspective.pinned,
        "icon": perspective.icon,
        "description": perspective.description,
    })
}

fn apply_perspective_args(perspective: &mut Perspective, args: &Value) -> Result<()> {
    if let Some(name) = string_arg(args, "name")? {
        perspective.name = name;
    }
    if let Some(filter) = args.get("filter") {
        perspective.filter = match filter {
            Value::Null => FilterNode::All(Vec::new()),
            Value::String(value) => {
                serde_json::from_str(value).context("filter must be a JSON filter tree")?
            }
            value => serde_json::from_value(value.clone())
                .context("filter must be a JSON filter tree")?,
        };
    }
    if let Some(group) = string_arg(args, "group_by")? {
        perspective.group_by = parse_group(&group)?;
    }
    if let Some(sort) = string_arg(args, "sort")? {
        perspective.sort = parse_sort(&sort)?;
    }
    if let Some(group) = string_arg(args, "project_group_by")? {
        perspective.project_group_by = parse_group(&group)?;
    }
    if let Some(sort) = string_arg(args, "project_sort")? {
        perspective.project_sort = parse_sort(&sort)?;
    }
    if let Some(show_completed) = bool_arg(args, "show_completed")? {
        perspective.show_completed = show_completed;
    }
    if let Some(pinned) = bool_arg(args, "pinned")? {
        perspective.pinned = pinned;
    }
    if let Some(position) = optional_u32(args, "position")? {
        perspective.position = position;
    }
    if let Some(description) = string_arg(args, "description")? {
        perspective.description = description;
    }
    match args.get("icon") {
        None | Some(Value::Null) => {}
        Some(Value::String(value)) if value.eq_ignore_ascii_case("none") => {
            perspective.icon = None;
        }
        Some(Value::String(value)) => perspective.icon = Some(parse_project_icon(value)?),
        _ => bail!("icon must be a string or null"),
    }
    Ok(())
}

fn settings_patch(args: &Value, db: &Db) -> Result<SettingsPatch> {
    let mut patch = SettingsPatch::default();
    patch.default_review_days = optional_u32(args, "default_review_days")?;
    patch.show_completed_days = optional_u32(args, "show_completed_days")?;
    patch.changed_days = optional_u32(args, "changed_days")?;
    patch.due_soon_days = optional_u32(args, "due_soon_days")?;
    patch.trash_retention_days = optional_u32(args, "trash_retention_days")?;
    for (key, target) in [("column_header_align", 0), ("column_value_align", 1)] {
        if let Some(value) = args.get(key) {
            let text = value
                .as_str()
                .ok_or_else(|| anyhow!("{key} must be left, center or right"))?;
            let align = flowlist_core::model::ColumnAlign::from_slug(text)
                .ok_or_else(|| anyhow!("{key} must be left, center or right"))?;
            if target == 0 {
                patch.column_header_align = Some(align);
            } else {
                patch.column_value_align = Some(align);
            }
        }
    }
    if let Some(value) = args.get("week_starts_on") {
        let week = value
            .as_u64()
            .ok_or_else(|| anyhow!("week_starts_on must be 0–6"))?;
        if week > 6 {
            bail!("week_starts_on must be 0–6");
        }
        patch.week_starts_on = Some(week as u8);
    }
    patch.default_due_time = optional_time_arg(args, "default_due_time")?;
    patch.default_defer_time = optional_time_arg(args, "default_defer_time")?;
    patch.default_custom_notification_time =
        optional_time_arg(args, "default_custom_notification_time")?;
    if args.get("current_location").is_some() {
        patch.current_location = Some(match args.get("current_location") {
            Some(Value::Null) => None,
            Some(Value::String(value)) if value.eq_ignore_ascii_case("none") => None,
            Some(Value::String(value)) => {
                let (lat, lon) = value
                    .split_once(',')
                    .ok_or_else(|| anyhow!("current_location must be lat,lon or null"))?;
                Some(Geo {
                    lat: lat.trim().parse()?,
                    lon: lon.trim().parse()?,
                })
            }
            Some(Value::Object(map)) => Some(Geo {
                lat: map
                    .get("lat")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| anyhow!("current_location.lat is required"))?,
                lon: map
                    .get("lon")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| anyhow!("current_location.lon is required"))?,
            }),
            _ => bail!("current_location must be lat,lon or null"),
        });
    }
    if let Some(radius) = args.get("nearby_radius_km") {
        let radius = radius
            .as_f64()
            .ok_or_else(|| anyhow!("nearby_radius_km must be a number"))?;
        if radius <= 0.0 {
            bail!("nearby_radius_km must be greater than zero");
        }
        patch.nearby_radius_km = Some(radius);
    }
    if args.get("forecast_tag").is_some() {
        patch.forecast_tag = Some(match string_arg(args, "forecast_tag")? {
            Some(value) if !value.eq_ignore_ascii_case("none") => Some(resolve_tag(db, &value)?),
            _ => None,
        });
    }
    patch.forecast_due_counts = bool_arg(args, "forecast_due_counts")?;
    patch.forecast_flagged = bool_arg(args, "forecast_flagged")?;
    patch.default_defer_notification = bool_arg(args, "default_defer_notification")?;
    patch.default_planned_notification = bool_arg(args, "default_planned_notification")?;
    patch.default_latest_start_notification = bool_arg(args, "default_latest_start_notification")?;
    patch.default_due_notification = bool_arg(args, "default_due_notification")?;
    patch.auto_archive_closed_projects = bool_arg(args, "auto_archive_closed_projects")?;
    Ok(patch)
}

fn optional_time_arg(args: &Value, key: &str) -> Result<Option<Option<chrono::NaiveTime>>> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("none") => Ok(Some(None)),
        Some(Value::String(value)) => {
            let time = chrono::NaiveTime::parse_from_str(value.trim(), "%H:%M")
                .map_err(|_| anyhow!("{key} must be HH:MM or null"))?;
            Ok(Some(Some(time)))
        }
        _ => bail!("{key} must be HH:MM or null"),
    }
}

fn find_perspective(db: &Db, spec: &str) -> Result<flowlist_core::ids::PerspectiveId> {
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

fn resolve_folder(db: &Db, spec: &str) -> Result<FolderId> {
    if let Ok(id) = db.resolve_folder(spec) {
        return Ok(id);
    }
    db.find_folder_path(spec)
        .ok_or_else(|| anyhow!("folder not found: {spec}"))
}

fn resolve_tag(db: &Db, spec: &str) -> Result<TagId> {
    if let Some(id) = db.find_tag_path(spec) {
        return Ok(id);
    }
    db.resolve_tag(spec).map_err(|error| anyhow!("{error}"))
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

fn parse_priority(value: &str) -> Result<Priority> {
    Priority::from_slug(&value.trim().to_lowercase())
        .or_else(|| {
            Priority::ALL
                .into_iter()
                .find(|priority| priority.label().eq_ignore_ascii_case(value.trim()))
        })
        .ok_or_else(|| anyhow!("priority must be low, medium or high"))
}

fn parse_project_icon(value: &str) -> Result<IconSpec> {
    IconSpec::parse(value).map_err(|message| anyhow!(message))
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

fn due_window(
    value: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<flowlist_core::model::DueWindow> {
    let today = local_date(at);
    if let Some(window) = query::perspective::window_from_keyword(value, today) {
        return Ok(window);
    }
    Ok(flowlist_core::model::DueWindow::On(
        parse_stamp(value, at)?.local_date(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn server() -> (TempDir, Server) {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths::new(dir.path().join("library"));
        let store = Store::open(paths).unwrap();
        (
            dir,
            Server {
                store,
                protocol: MODERN_PROTOCOL.to_string(),
                shutting_down: false,
            },
        )
    }

    #[test]
    fn modern_tools_list_carries_cache_hints() {
        let (_dir, mut server) = server();
        let response = server
            .handle(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .unwrap();
        let result = &response["result"];
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["ttlMs"], 0);
        assert_eq!(result["cacheScope"], "private");
        assert_eq!(
            result["tools"].as_array().unwrap().len(),
            tool_definitions().len()
        );
    }

    #[test]
    fn add_task_rejects_invalid_estimate_types() {
        let (_dir, mut server) = server();
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "estimate_min": "abc"}))
                .is_err()
        );
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "estimate_min": 1e30}))
                .is_err()
        );
    }

    #[test]
    fn add_task_rejects_wrong_scalar_types() {
        let (_dir, mut server) = server();
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "project": 5}))
                .is_err()
        );
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "flagged": "yes"}))
                .is_err()
        );
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "due": 123}))
                .is_err()
        );
    }

    #[test]
    fn add_task_rejects_invalid_repeat_shapes_and_ranges() {
        let (_dir, mut server) = server();
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "repeat": {"every": 0}}))
                .is_err()
        );
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "repeat": "every 0 days"}))
                .is_err()
        );
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "repeat": "every 1000 days"}))
                .is_err()
        );
    }

    #[test]
    fn project_tools_reject_bad_review_ranges() {
        let (_dir, mut server) = server();
        assert!(
            server
                .tool_create_project(&json!({
                    "name": "P",
                    "review_interval_days": 4_294_967_297u64,
                }))
                .is_err()
        );
        assert!(
            server
                .tool_create_project(&json!({
                    "name": "P",
                    "review_interval_days": "weekly",
                }))
                .is_err()
        );
    }

    #[test]
    fn add_task_rejects_wrong_array_element_types() {
        let (_dir, mut server) = server();
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "tags": ["ok", 4]}))
                .is_err()
        );
        assert!(
            server
                .tool_add_task(&json!({"title": "Bad", "attachments": "not-an-array"}))
                .is_err()
        );
    }

    #[test]
    fn archive_tools_hide_and_restore_projects() {
        let (_dir, mut server) = server();
        server.tool_create_folder(&json!({"path": "Work"})).unwrap();
        let alpha = server
            .tool_create_project(&json!({"name": "Alpha", "folder": "Work"}))
            .unwrap();
        let beta = server
            .tool_create_project(&json!({"name": "Beta", "folder": "Work"}))
            .unwrap();
        let alpha_id = alpha["id"].as_str().unwrap().to_string();
        let beta_id = beta["id"].as_str().unwrap().to_string();

        let archived = server
            .tool_archive_projects(&json!({
                "ids": [alpha_id.clone(), beta_id.clone()],
                "archived": true,
            }))
            .unwrap();
        assert_eq!(archived["archived"], true);
        assert_eq!(archived["projects"].as_array().unwrap().len(), 2);
        let alpha_key = server.store.db().resolve_project(&alpha_id).unwrap();
        assert!(server.store.db().projects[&alpha_key].is_archived());

        let restored = server
            .tool_update_project(&json!({"id": alpha_id.clone(), "archived": false}))
            .unwrap();
        assert_eq!(restored["archived"], false);
        assert!(!server.store.db().projects[&alpha_key].is_archived());

        let folder = server
            .tool_archive_folder(&json!({"folder": "Work", "archived": true}))
            .unwrap();
        assert_eq!(folder["projects"].as_array().unwrap().len(), 2);
        let beta_key = server.store.db().resolve_project(&beta_id).unwrap();
        assert!(server.store.db().projects[&beta_key].is_archived());

        let folder = server
            .tool_archive_folder(&json!({"folder": "Work", "archived": false}))
            .unwrap();
        assert_eq!(folder["projects"].as_array().unwrap().len(), 2);
        assert!(!server.store.db().projects[&beta_key].is_archived());
    }
    #[test]
    fn perspective_tools_round_trip() {
        let (_dir, mut server) = server();
        let created = server
            .tool_create_perspective(&json!({
                "name": "Bugs",
                "filter": {"type": "condition", "condition": {"type": "flagged", "value": true}},
                "group_by": "project",
                "sort": "priority",
            }))
            .unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["name"], "Bugs");
        assert_eq!(created["group_by"], "project");

        let updated = server
            .tool_update_perspective(&json!({
                "id": id.clone(),
                "name": "Open bugs",
                "pinned": true,
                "description": "Flagged work",
            }))
            .unwrap();
        assert_eq!(updated["name"], "Open bugs");
        assert_eq!(updated["pinned"], true);
        assert_eq!(updated["description"], "Flagged work");

        let listed = server.tool_list_perspectives(&json!({})).unwrap();
        assert!(
            listed["perspectives"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == id)
        );

        server.tool_delete_perspective(&json!({"id": id})).unwrap();
        assert!(
            !server.tool_list_perspectives(&json!({})).unwrap()["perspectives"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "Open bugs")
        );
    }

    #[test]
    fn routine_and_pomodoro_tools_round_trip() {
        let (_dir, mut server) = server();
        let created = server
            .tool_create_routine(&json!({"title": "Brush teeth", "checks_per_day": 3}))
            .unwrap();
        assert_eq!(created["checks_per_day"], 3);
        assert_eq!(created["done_today"], 0);
        let id = created["id"].as_str().unwrap().to_string();

        let mut after = json!(null);
        for done in 1..=3 {
            after = server.tool_check_routine(&json!({"id": id})).unwrap();
            assert_eq!(after["done_today"], done);
        }
        assert_eq!(after["complete_today"], true);

        let listed = server
            .tool_list_routines(&json!({"today_only": true}))
            .unwrap();
        let routines = listed["routines"].as_array().unwrap();
        assert_eq!(routines.len(), 1);
        assert_eq!(routines[0]["remaining_today"], 0);

        let reset = server
            .tool_set_routine_checks(&json!({"id": id, "count": 1}))
            .unwrap();
        assert_eq!(reset["done_today"], 1);

        let task = server.tool_add_task(&json!({"title": "Deep work"})).unwrap();
        let task_id = task["id"].as_str().unwrap().to_string();
        let started = server
            .tool_pomodoro_control(&json!({"action": "start", "task": task_id}))
            .unwrap();
        assert_eq!(started["pomodoro"]["status"], "running");
        assert_eq!(started["pomodoro"]["task_title"], "Deep work");
        let paused = server
            .tool_pomodoro_control(&json!({"action": "pause"}))
            .unwrap();
        assert_eq!(paused["pomodoro"]["status"], "paused");
        let status = server.tool_pomodoro_status(&json!({})).unwrap();
        assert_eq!(status["status"], "paused");
        assert_eq!(status["phase"], "focus");

        assert!(
            server
                .tool_create_routine(&json!({"title": "Bad", "checks_per_day": 0}))
                .is_err()
        );
        server.tool_delete_routine(&json!({"id": id})).unwrap();
        let listed = server.tool_list_routines(&json!({})).unwrap();
        assert_eq!(listed["routines"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn tag_and_folder_management_tools_work() {
        let (_dir, mut server) = server();
        let tag = server
            .tool_create_tag(&json!({"path": "area/alpha"}))
            .unwrap();
        let tag_id = tag["id"].as_str().unwrap().to_string();
        let renamed = server
            .tool_update_tag(&json!({"id": tag_id, "name": "beta", "status": "blocked"}))
            .unwrap();
        assert_eq!(renamed["name"], "beta");
        assert_eq!(renamed["status_key"], "blocked");

        server.tool_create_folder(&json!({"path": "Work"})).unwrap();
        server
            .tool_create_folder(&json!({"path": "Work/Client"}))
            .unwrap();
        let renamed = server
            .tool_rename_folder(&json!({"id": "Work/Client", "name": "Client2"}))
            .unwrap();
        assert_eq!(renamed["path"], "Work / Client2");
        let moved = server
            .tool_move_folder(&json!({"id": "Work/Client2", "parent": "none"}))
            .unwrap();
        assert_eq!(moved["path"], "Client2");
        server
            .tool_delete_folder(&json!({"id": "Client2"}))
            .unwrap();
        assert!(
            !server.tool_list_folders(&json!({})).unwrap()["folders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|folder| folder["path"] == "Client2")
        );
    }

    #[test]
    fn settings_tool_round_trip() {
        let (_dir, mut server) = server();
        let updated = server
            .tool_update_settings(&json!({
                "trash_retention_days": 30,
                "forecast_flagged": true,
                "default_due_time": "17:00",
                "week_starts_on": 0,
                "column_header_align": "left",
                "column_value_align": "right",
            }))
            .unwrap();
        assert_eq!(updated["trash_retention_days"], 30);
        assert_eq!(updated["forecast_flagged"], true);
        assert_eq!(updated["default_due_time"], "17:00");
        assert_eq!(updated["column_header_align"], "left");
        assert_eq!(updated["column_value_align"], "right");
        let read = server.tool_get_settings(&json!({})).unwrap();
        assert_eq!(read["trash_retention_days"], 30);
        assert_eq!(read["column_value_align"], "right");
        let rejected = server.tool_update_settings(&json!({"column_header_align": "diagonal"}));
        assert!(rejected.is_err());
    }

    #[test]
    fn task_step_mode_and_fullscreen_round_trip() {
        let (_dir, mut server) = server();
        let task = server
            .tool_add_task(&json!({"title": "Mode", "fullscreen_reminder": true}))
            .unwrap();
        assert_eq!(task["fullscreen_reminder"], true);
        let id = task["id"].as_str().unwrap().to_string();
        let updated = server
            .tool_update_task(&json!({"id": id, "step_mode": "one_off"}))
            .unwrap();
        assert_eq!(updated["sequential"], false);
        assert_eq!(updated["one_off"], true);
    }

    #[test]
    fn list_tasks_accepts_planned_and_filter_trees() {
        let (_dir, mut server) = server();
        server
            .tool_add_task(&json!({"title": "Planned", "planned": "today"}))
            .unwrap();
        let planned = server
            .tool_list_tasks(&json!({"planned": "today"}))
            .unwrap();
        assert!(planned.to_string().contains("Planned"));

        let filtered = server
            .tool_list_tasks(&json!({
                "filter": {"type": "condition", "condition": {"type": "flagged", "value": true}}
            }))
            .unwrap();
        assert!(filtered.to_string().contains("groups"));
    }
}
