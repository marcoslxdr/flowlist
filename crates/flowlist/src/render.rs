//! JSON shapes shared by the CLI (`--json`) and the MCP server. Keeping one
//! renderer means scripts and agents see identical field names.

use serde_json::{Value, json};

use flowlist_core::db::Db;
use flowlist_core::ids::{ProjectId, TagId, TaskId};
use flowlist_core::model::{ProjectStatus, Routine, TaskAlert};
use flowlist_core::query::Group;
use flowlist_core::query::availability;
use flowlist_core::stats::Stats;
use flowlist_core::time::{local_date, now, weekday_short};

pub fn task_value(db: &Db, id: &TaskId) -> Value {
    let Some(task) = db.tasks.get(id) else {
        return Value::Null;
    };
    let status = availability::availability(db, id, now());
    let project_path = db
        .effective_project(id)
        .map(|project| db.project_path(&project));
    let tags: Vec<String> = task
        .tags
        .iter()
        .filter_map(|tag| tag_path(db, tag))
        .collect();
    json!({
        "id": task.id.to_string(),
        "short_id": task.id.short(),
        "title": task.title,
        "notes": task.notes,
        "project": task.project.as_ref().map(ToString::to_string),
        "project_path": project_path,
        "parent": task.parent.as_ref().map(ToString::to_string),
        "tags": tags,
        "checklist": task.checklist.iter().map(|item| json!({
            "id": item.id.to_string(),
            "short_id": item.id.short(),
            "title": item.title,
            "completed": item.completed,
        })).collect::<Vec<_>>(),
        "checklist_completed": task.checklist_progress().0,
        "checklist_total": task.checklist_progress().1,
        "due": task.due.map(|stamp| stamp.to_input_string()),
        "due_at": task.due.map(|stamp| stamp.at.to_rfc3339()),
        "defer": task.defer.map(|stamp| stamp.to_input_string()),
        "defer_at": task.defer.map(|stamp| stamp.at.to_rfc3339()),
        "planned": task.planned.map(|stamp| stamp.to_input_string()),
        "planned_at": task.planned.map(|stamp| stamp.at.to_rfc3339()),
        "alerts": task.alerts.iter().map(|alert| json!({
            "event": alert.event.slug(),
            "offset_minutes": alert.offset_minutes,
        })).collect::<Vec<_>>(),
        "alerts_text": TaskAlert::format_list(&task.alerts),
        "fullscreen_reminder": task.fullscreen_reminder,
        "fullscreen_notifications": task
            .fullscreen_notifications
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        "removed_notifications": task.removed_notifications.iter().map(|kind| kind.slug()).collect::<Vec<_>>(),
        "custom_notifications": task.custom_notifications.iter().map(|stamp| stamp.to_input_string()).collect::<Vec<_>>(),
        "estimate_min": task.estimate_min,
        "flagged": task.flagged,
        "priority": task.priority.map(|priority| priority.label()),
        "priority_key": task.priority.map(|priority| priority.slug()),
        "trashed_at": task.trashed_at.map(|at| at.to_rfc3339()),
        "trashed": task.is_trashed(),
        "completed": task.completed,
        "completed_at": task.completed_at.map(|at| at.to_rfc3339()),
        "repeat": task.repeat.as_ref().map(|rule| rule.description()),
        "repeat_series": task.repeat_series.as_ref().map(|id| id.to_string()),
        "sequential": task.sequential,
        "one_off": task.steps_one_off,
        "attachments": task.attachments,
        "availability": status.label(),
        "availability_detail": status.detail(db),
        "depth": db.task_depth(id),
        "created_at": task.created_at.to_rfc3339(),
        "modified_at": task.modified_at.to_rfc3339(),
    })
}

pub fn groups_value(db: &Db, groups: &[Group]) -> Value {
    json!({
        "groups": groups.iter().map(|group| json!({
            "key": group.key,
            "title": group.title,
            "projects": group.projects.iter().map(|id| project_value(db, id)).collect::<Vec<_>>(),
            "tasks": group.rows.iter().map(|row| {
                let mut value = task_value(db, &row.id);
                if let Some(object) = value.as_object_mut() {
                    object.insert("group".into(), json!(group.title));
                    object.insert("depth".into(), json!(row.depth));
                }
                value
            }).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "count": groups.iter().map(|group| group.rows.len() + group.projects.len()).sum::<usize>(),
    })
}

pub fn project_value(db: &Db, id: &ProjectId) -> Value {
    let Some(project) = db.projects.get(id) else {
        return Value::Null;
    };
    let (completed, total) = db.project_progress(id);
    json!({
        "id": project.id.to_string(),
        "short_id": project.id.short(),
        "name": project.name,
        "path": db.project_path(id),
        "notes": project.notes,
        "status": project.status.label(),
        "status_key": status_key(project.status),
        "flagged": project.flagged,
        "completed_at": project.completed_at.map(|at| at.to_rfc3339()),
        "dropped_at": project.dropped_at.map(|at| at.to_rfc3339()),
        "folder": project.folder.as_ref().map(ToString::to_string),
        "folder_path": project.folder.as_ref().map(|folder| db.folder_path(folder)),
        "tags": project.tags.iter().filter_map(|tag| tag_path(db, tag)).collect::<Vec<_>>(),
        "due": project.due.map(|stamp| stamp.to_input_string()),
        "defer": project.defer.map(|stamp| stamp.to_input_string()),
        "planned": project.planned.map(|stamp| stamp.to_input_string()),
        "alerts": project.alerts,
        "alerts_text": TaskAlert::format_list(&project.alerts),
        "fullscreen_reminder": project.fullscreen_reminder,
        "removed_notifications": project.removed_notifications.iter().map(|kind| kind.slug()).collect::<Vec<_>>(),
        "custom_notifications": project.custom_notifications.iter().map(|stamp| stamp.to_input_string()).collect::<Vec<_>>(),
        "review_interval_days": project.review_interval_days,
        "next_review": project.next_review.format("%Y-%m-%d").to_string(),
        "last_reviewed": project.last_reviewed.map(|date| date.format("%Y-%m-%d").to_string()),
        "review_due": project.is_due_for_review(flowlist_core::time::local_date(now())),
        "sequential": project.sequential,
        "kind": project.effective_kind().label(),
        "kind_key": project.effective_kind().slug(),
        "complete_with_last_action": project.complete_with_last_action,
        "archived": project.is_archived(),
        "icon": &project.icon,
        "attachments": project.attachments,
        "completed_tasks": completed,
        "total_tasks": total,
        "created_at": project.created_at.to_rfc3339(),
        "modified_at": project.modified_at.to_rfc3339(),
    })
}

pub fn project_values(db: &Db, ids: &[ProjectId]) -> Value {
    Value::Array(ids.iter().map(|id| project_value(db, id)).collect())
}

pub fn tag_value(db: &Db, id: &TagId) -> Value {
    let Some(tag) = db.tags.get(id) else {
        return Value::Null;
    };
    json!({
        "id": tag.id.to_string(),
        "short_id": tag.id.short(),
        "name": tag.name,
        "path": db.tag_path(id),
        "status": tag.status.label(),
        "status_key": tag_status_key(tag.status),
        "parent": tag.parent.as_ref().map(ToString::to_string),
        "location": tag.location.map(|geo| json!({"lat": geo.lat, "lon": geo.lon})),
        "usage": db.tag_usage_count(id, true),
    })
}

pub fn tag_values(db: &Db, ids: &[TagId]) -> Value {
    Value::Array(ids.iter().map(|id| tag_value(db, id)).collect())
}

pub fn stats_value(stats: &Stats) -> Value {
    json!({
        "total_tasks": stats.total_tasks,
        "open_tasks": stats.open_tasks,
        "completed_tasks": stats.completed_tasks,
        "inbox": stats.inbox,
        "available": stats.available,
        "blocked": stats.blocked,
        "deferred": stats.deferred,
        "flagged": stats.flagged,
        "due_today": stats.due_today,
        "overdue": stats.overdue,
        "completed_today": stats.completed_today,
        "active_projects": stats.active_projects,
        "on_hold_projects": stats.on_hold_projects,
        "projects_due_review": stats.projects_due_review,
        "tags": stats.tags,
        "folders": stats.folders,
        "trashed_tasks": stats.trashed_tasks,
    })
}

pub fn search_value(_db: &Db, hits: &[flowlist_core::search::SearchHit]) -> Value {
    json!({
        "hits": hits.iter().map(|hit| json!({
            "kind": hit.kind.label(),
            "id": hit.id,
            "short_id": hit.short_id(),
            "title": hit.title,
            "subtitle": hit.subtitle,
            "score": hit.score,
        })).collect::<Vec<_>>(),
        "count": hits.len(),
    })
}

/// Library-wide settings shared by the GUI, CLI and MCP server.
pub fn settings_value(db: &Db) -> Value {
    let settings = &db.settings;
    let time =
        |value: Option<chrono::NaiveTime>| value.map(|time| time.format("%H:%M").to_string());
    json!({
        "default_review_days": settings.default_review_days,
        "show_completed_days": settings.show_completed_days,
        "changed_days": settings.changed_days,
        "week_starts_on": settings.week_starts_on,
        "due_soon_days": settings.due_soon_days,
        "default_due_time": time(settings.default_due_time),
        "default_defer_time": time(settings.default_defer_time),
        "current_location": settings.current_location,
        "current_location_name": settings.current_location_name,
        "home_tag": settings.home_tag,
        "nearby_radius_km": settings.nearby_radius_km,
        "trash_retention_days": settings.trash_retention_days,
        "forecast_due_counts": settings.forecast_due_counts,
        "forecast_tag": settings.forecast_tag.as_ref().map(|id| db.tag_path(id)),
        "forecast_flagged": settings.forecast_flagged,
        "default_defer_notification": settings.default_defer_notification,
        "default_planned_notification": settings.default_planned_notification,
        "default_latest_start_notification": settings.default_latest_start_notification,
        "default_due_notification": settings.default_due_notification,
        "default_custom_notification_time": time(settings.default_custom_notification_time),
        "auto_archive_closed_projects": settings.auto_archive_closed_projects,
        "column_header_align": settings.column_header_align.slug(),
        "column_value_align": settings.column_value_align.slug(),
    })
}

pub fn tag_path(db: &Db, id: &TagId) -> Option<String> {
    db.tags.get(id).map(|_| db.tag_path(id))
}

pub fn status_key(status: ProjectStatus) -> &'static str {
    match status {
        ProjectStatus::Active => "active",
        ProjectStatus::OnHold => "on_hold",
        ProjectStatus::Done => "done",
        ProjectStatus::Dropped => "dropped",
    }
}

pub fn tag_status_key(status: flowlist_core::model::TagStatus) -> &'static str {
    use flowlist_core::model::TagStatus;
    match status {
        TagStatus::Available => "available",
        TagStatus::Blocked => "blocked",
        TagStatus::OnHold => "on_hold",
        TagStatus::Dropped => "dropped",
    }
}
/// One routine plus today's derived status, as shown by the CLI and MCP.
pub fn routine_value(_db: &Db, routine: &Routine, at: chrono::DateTime<chrono::Utc>) -> Value {
    let today = local_date(at);
    let status = routine.status_on(today);
    let weekdays = [
        chrono::Weekday::Mon,
        chrono::Weekday::Tue,
        chrono::Weekday::Wed,
        chrono::Weekday::Thu,
        chrono::Weekday::Fri,
        chrono::Weekday::Sat,
        chrono::Weekday::Sun,
    ]
    .into_iter()
    .enumerate()
    .filter(|(index, _)| routine.weekdays & (1u8 << index) != 0)
    .map(|(_, day)| weekday_short(day))
    .collect::<Vec<_>>();
    let checks_by_date: serde_json::Map<String, Value> = routine
        .checks
        .iter()
        .filter(|(_, stamps)| !stamps.is_empty())
        .map(|(day, stamps)| (day.clone(), json!(stamps.len())))
        .collect();
    json!({
        "id": routine.id.to_string(),
        "short_id": routine.id.short(),
        "title": routine.title,
        "notes": routine.notes,
        "checks_per_day": routine.checks_per_day,
        "weekdays_mask": routine.weekdays,
        "weekdays": weekdays,
        "start_date": routine.start_date.map(|date| date.format("%Y-%m-%d").to_string()),
        "end_date": routine.end_date.map(|date| date.format("%Y-%m-%d").to_string()),
        "active": routine.active,
        "date": status.date,
        "scheduled_today": status.scheduled,
        "target_today": status.target,
        "done_today": status.done,
        "remaining_today": status.remaining,
        "complete_today": status.complete,
        "streak": status.streak,
        "best_streak": status.best_streak,
        "recent_completed_30d": status.recent_completed,
        "recent_scheduled_30d": status.recent_scheduled,
        "checks_by_date": checks_by_date,
        "created_at": routine.created_at.to_rfc3339(),
        "modified_at": routine.updated_at.to_rfc3339(),
    })
}

/// The shared pomodoro state plus its config and derived countdown.
pub fn pomodoro_value(db: &Db, at: chrono::DateTime<chrono::Utc>) -> Value {
    let state = &db.pomodoro;
    let config = &db.settings.pomodoro;
    let remaining = state.remaining_at(at, config);
    let linked_task = state.task_id.as_ref().and_then(|id| db.tasks.get(id));
    json!({
        "phase": state.phase.slug(),
        "phase_label": state.phase.label(),
        "status": state.status.slug(),
        "remaining_secs": remaining,
        "remaining": state.format_remaining(at, config),
        "phase_total_secs": state.phase_total_secs(config),
        "progress": state.progress_at(at, config),
        "cycle": state.cycle,
        "completed_focus_sessions": state.completed_focus_sessions,
        "task_id": state.task_id.as_ref().map(ToString::to_string),
        "task_short_id": state.task_id.as_ref().map(|id| id.short().to_string()),
        "task_title": linked_task.map(|task| task.title.clone()),
        "ends_at": state.ends_at.map(|ends| ends.to_rfc3339()),
        "started_at": state.started_at.map(|started| started.to_rfc3339()),
        "config": {
            "focus_min": config.focus_min,
            "short_break_min": config.short_break_min,
            "long_break_min": config.long_break_min,
            "cycles_before_long_break": config.cycles_before_long_break,
            "auto_start_breaks": config.auto_start_breaks,
            "auto_start_focus": config.auto_start_focus,
            "notify_on_phase_end": config.notify_on_phase_end,
        },
    })
}
