//! The normalized task library: entity maps plus explicit ordering arrays.
//!
//! Ordering is stored in parent arrays (`Project::task_order`,
//! `Task::child_order`, `Folder::child_order`, `Db::root`, ...). That makes
//! drag/drop, indentation and reparenting a matter of splicing arrays, and it
//! gives the JSON file a stable, diff-friendly shape.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::error::{Error, Result};
use crate::ids::{
    ChecklistId, ContainerId, FolderId, PerspectiveId, ProjectId, RoutineId, TagId, TaskId,
};
use crate::model::routine::{EVERY_DAY, MAX_CHECKS_PER_DAY, parse_date_key};
use crate::model::{
    Folder, Geo, Perspective, PomodoroState, PomodoroStatus, Project, ProjectStatus, RepeatEnd,
    Routine, Settings, Tag, TagStatus, Task,
};
use crate::time::{Stamp, now};

pub type TaskMap = BTreeMap<TaskId, Task>;
pub type ProjectMap = BTreeMap<ProjectId, Project>;
pub type FolderMap = BTreeMap<FolderId, Folder>;
pub type TagMap = BTreeMap<TagId, Tag>;
pub type PerspectiveMap = BTreeMap<PerspectiveId, Perspective>;
pub type RoutineMap = BTreeMap<RoutineId, Routine>;

/// One task whose stored dates violate its container's dates.
#[derive(Clone, Debug)]
pub struct DateConflict {
    pub task: TaskId,
    pub title: String,
    /// The project or parent that supplies the limit. `true` means a parent
    /// action group, `false` a project.
    pub container: Option<(String, bool)>,
    /// (from, to)
    pub due: Option<(Stamp, Stamp)>,
    /// (from, to)
    pub defer: Option<(Stamp, Stamp)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Db {
    #[serde(default)]
    pub tasks: TaskMap,
    #[serde(default)]
    pub projects: ProjectMap,
    #[serde(default)]
    pub folders: FolderMap,
    #[serde(default)]
    pub tags: TagMap,
    #[serde(default)]
    pub perspectives: PerspectiveMap,
    /// Daily routines (habits with N checks per scheduled day). Keyed like
    /// every other entity; ULID order is creation order.
    #[serde(default)]
    pub routines: RoutineMap,
    /// The shared pomodoro timer state; its lengths live in `settings`.
    #[serde(default)]
    pub pomodoro: PomodoroState,
    /// Projects and folders at the top level of the library.
    #[serde(default)]
    pub root: Vec<ContainerId>,
    /// Top-level tags.
    #[serde(default)]
    pub tag_roots: Vec<TagId>,
    /// Inbox tasks that are not subtasks.
    #[serde(default)]
    pub inbox_order: Vec<TaskId>,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default = "now")]
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(default = "now")]
    pub modified_at: chrono::DateTime<chrono::Utc>,
}

/// Where an ordered list of tasks lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrderKey {
    Inbox,
    Project(ProjectId),
    Parent(TaskId),
}

/// Insertion point inside a sibling list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Position {
    Start,
    End,
    Before(TaskId),
    After(TaskId),
    Index(usize),
}

/// Insertion point inside a folder's container list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerPosition {
    Start,
    End,
    Before(ContainerId),
    After(ContainerId),
    Index(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerRow {
    pub container: ContainerId,
    pub depth: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectTaskRow {
    pub task: TaskId,
    pub depth: u32,
}

/// Open/done/total counts for one project, computed in a single tree walk
/// with `project_outline`'s reachability rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectTaskCounts {
    /// Tasks the outline without completed work would show: not completed,
    /// and with no completed ancestor (a completed task prunes its subtree).
    pub open: usize,
    /// Completed tasks in the tree.
    pub done: usize,
    /// Every non-trashed task in the tree.
    pub total: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagRow {
    pub tag: TagId,
    pub depth: u32,
}

impl Default for Db {
    fn default() -> Self {
        Self::new()
    }
}

impl Db {
    pub fn new() -> Self {
        Self {
            tasks: BTreeMap::new(),
            projects: BTreeMap::new(),
            folders: BTreeMap::new(),
            tags: BTreeMap::new(),
            perspectives: BTreeMap::new(),
            routines: BTreeMap::new(),
            pomodoro: PomodoroState::default(),
            root: Vec::new(),
            tag_roots: Vec::new(),
            inbox_order: Vec::new(),
            settings: Settings::default(),
            created_at: now(),
            modified_at: now(),
        }
    }

    pub fn touch(&mut self) {
        self.modified_at = now();
    }

    // ---------------------------------------------------------------- lookups

    pub fn task(&self, id: &TaskId) -> Result<&Task> {
        self.tasks
            .get(id)
            .ok_or_else(|| Error::not_found(TaskId::label(), id.to_string()))
    }

    pub fn task_mut(&mut self, id: &TaskId) -> Result<&mut Task> {
        self.tasks
            .get_mut(id)
            .ok_or_else(|| Error::not_found(TaskId::label(), id.to_string()))
    }

    pub fn routine(&self, id: &RoutineId) -> Result<&Routine> {
        self.routines
            .get(id)
            .ok_or_else(|| Error::not_found(RoutineId::label(), id.to_string()))
    }

    pub fn routine_mut(&mut self, id: &RoutineId) -> Result<&mut Routine> {
        self.routines
            .get_mut(id)
            .ok_or_else(|| Error::not_found(RoutineId::label(), id.to_string()))
    }

    pub fn project(&self, id: &ProjectId) -> Result<&Project> {
        self.projects
            .get(id)
            .ok_or_else(|| Error::not_found(ProjectId::label(), id.to_string()))
    }

    pub fn project_mut(&mut self, id: &ProjectId) -> Result<&mut Project> {
        self.projects
            .get_mut(id)
            .ok_or_else(|| Error::not_found(ProjectId::label(), id.to_string()))
    }

    pub fn folder(&self, id: &FolderId) -> Result<&Folder> {
        self.folders
            .get(id)
            .ok_or_else(|| Error::not_found(FolderId::label(), id.to_string()))
    }

    pub fn folder_mut(&mut self, id: &FolderId) -> Result<&mut Folder> {
        self.folders
            .get_mut(id)
            .ok_or_else(|| Error::not_found(FolderId::label(), id.to_string()))
    }

    pub fn tag(&self, id: &TagId) -> Result<&Tag> {
        self.tags
            .get(id)
            .ok_or_else(|| Error::not_found(TagId::label(), id.to_string()))
    }

    pub fn tag_mut(&mut self, id: &TagId) -> Result<&mut Tag> {
        self.tags
            .get_mut(id)
            .ok_or_else(|| Error::not_found(TagId::label(), id.to_string()))
    }

    pub fn perspective(&self, id: &PerspectiveId) -> Result<&Perspective> {
        self.perspectives
            .get(id)
            .ok_or_else(|| Error::not_found(PerspectiveId::label(), id.to_string()))
    }

    fn resolve_ids<'a>(
        prefix: &str,
        kind: &'static str,
        ids: impl Iterator<Item = &'a str>,
    ) -> Result<String> {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Err(Error::invalid(format!("empty {kind} id")));
        }
        let matches: Vec<&str> = ids
            .filter(|id| id.starts_with(prefix) || id.ends_with(prefix))
            .collect();
        match matches.as_slice() {
            [] => Err(Error::not_found(kind, prefix.to_string())),
            [single] => Ok((*single).to_string()),
            many => Err(Error::Ambiguous {
                prefix: prefix.to_string(),
                matches: many.len(),
            }),
        }
    }

    pub fn resolve_task(&self, prefix: &str) -> Result<TaskId> {
        Self::resolve_ids(
            prefix,
            TaskId::label(),
            self.tasks.keys().map(|id| id.as_str()),
        )
        .map(TaskId::from)
    }

    pub fn resolve_routine(&self, prefix: &str) -> Result<RoutineId> {
        Self::resolve_ids(
            prefix,
            RoutineId::label(),
            self.routines.keys().map(|id| id.as_str()),
        )
        .map(RoutineId::from)
    }

    pub fn resolve_project(&self, prefix: &str) -> Result<ProjectId> {
        Self::resolve_ids(
            prefix,
            ProjectId::label(),
            self.projects.keys().map(|id| id.as_str()),
        )
        .map(ProjectId::from)
    }

    pub fn resolve_folder(&self, prefix: &str) -> Result<FolderId> {
        Self::resolve_ids(
            prefix,
            FolderId::label(),
            self.folders.keys().map(|id| id.as_str()),
        )
        .map(FolderId::from)
    }

    pub fn resolve_tag(&self, prefix: &str) -> Result<TagId> {
        Self::resolve_ids(
            prefix,
            TagId::label(),
            self.tags.keys().map(|id| id.as_str()),
        )
        .map(TagId::from)
    }

    pub fn resolve_perspective(&self, prefix: &str) -> Result<PerspectiveId> {
        Self::resolve_ids(
            prefix,
            PerspectiveId::label(),
            self.perspectives.keys().map(|id| id.as_str()),
        )
        .map(PerspectiveId::from)
    }

    pub fn resolve_container(&self, prefix: &str) -> Result<ContainerId> {
        let projects: Vec<ContainerId> = self
            .projects
            .keys()
            .filter(|id| id.matches_spec(prefix))
            .map(|id| ContainerId::Project((*id).clone()))
            .collect();
        let folders: Vec<ContainerId> = self
            .folders
            .keys()
            .filter(|id| id.matches_spec(prefix))
            .map(|id| ContainerId::Folder((*id).clone()))
            .collect();
        match projects.len() + folders.len() {
            0 => Err(Error::not_found("container", prefix.to_string())),
            1 => Ok(projects.into_iter().chain(folders).next().unwrap()),
            count => Err(Error::Ambiguous {
                prefix: prefix.to_string(),
                matches: count,
            }),
        }
    }

    // ------------------------------------------------------------- task order

    pub fn order_key_for(&self, task_id: &TaskId) -> Option<OrderKey> {
        let task = self.tasks.get(task_id)?;
        if let Some(parent) = &task.parent {
            Some(OrderKey::Parent(parent.clone()))
        } else if let Some(project) = &task.project {
            Some(OrderKey::Project(project.clone()))
        } else {
            Some(OrderKey::Inbox)
        }
    }

    pub fn ordered_tasks(&self, key: OrderKey) -> &[TaskId] {
        match key {
            OrderKey::Inbox => &self.inbox_order,
            OrderKey::Project(id) => self
                .projects
                .get(&id)
                .map(|project| project.task_order.as_slice())
                .unwrap_or(&[]),
            OrderKey::Parent(id) => self
                .tasks
                .get(&id)
                .map(|task| task.child_order.as_slice())
                .unwrap_or(&[]),
        }
    }

    fn ordered_tasks_mut(&mut self, key: OrderKey) -> Option<&mut Vec<TaskId>> {
        match key {
            OrderKey::Inbox => Some(&mut self.inbox_order),
            OrderKey::Project(id) => self.projects.get_mut(&id).map(|p| &mut p.task_order),
            OrderKey::Parent(id) => self.tasks.get_mut(&id).map(|t| &mut t.child_order),
        }
    }

    pub fn detach_task(&mut self, task_id: &TaskId) {
        if let Some(key) = self.order_key_for(task_id) {
            if let Some(list) = self.ordered_tasks_mut(key) {
                list.retain(|id| id != task_id);
            }
        }
    }

    pub fn insert_task_at(&mut self, key: OrderKey, task_id: TaskId, position: Position) {
        let target = match &position {
            Position::Before(id) => self
                .ordered_tasks(key.clone())
                .iter()
                .position(|candidate| candidate == id)
                .unwrap_or(usize::MAX),
            Position::After(id) => self
                .ordered_tasks(key.clone())
                .iter()
                .position(|candidate| candidate == id)
                .map(|index| index + 1)
                .unwrap_or(usize::MAX),
            Position::Start => 0,
            Position::End => usize::MAX,
            Position::Index(index) => *index,
        };
        if let Some(list) = self.ordered_tasks_mut(key) {
            let index = target.min(list.len());
            list.insert(index, task_id);
        }
    }

    /// Every task id in the subtree rooted at `task_id`, in pre-order.
    pub fn task_subtree(&self, task_id: &TaskId) -> Vec<TaskId> {
        let mut out = Vec::new();
        self.collect_subtree(task_id, &mut out);
        out
    }

    fn collect_subtree(&self, task_id: &TaskId, out: &mut Vec<TaskId>) {
        if out.contains(task_id) {
            return;
        }
        out.push(task_id.clone());
        if let Some(task) = self.tasks.get(task_id) {
            for child in &task.child_order {
                self.collect_subtree(child, out);
            }
        }
    }

    /// Every task that belongs to the same repeating series as `task_id`,
    /// including the task itself. A task without a recorded series is its own
    /// series, so older libraries keep working.
    pub fn series_task_ids(&self, task_id: &TaskId) -> Vec<TaskId> {
        let Some(task) = self.tasks.get(task_id) else {
            return Vec::new();
        };
        let series = task
            .repeat_series
            .clone()
            .unwrap_or_else(|| task.id.clone());
        let mut ids: Vec<TaskId> = self
            .tasks
            .values()
            .filter(|candidate| {
                candidate.id == series || candidate.repeat_series.as_ref() == Some(&series)
            })
            .map(|candidate| candidate.id.clone())
            .collect();
        ids.sort_by_key(|id| self.tasks[id].created_at);
        ids
    }

    pub fn task_ancestors(&self, task_id: &TaskId) -> Vec<TaskId> {
        let mut out = Vec::new();
        let mut current = self.tasks.get(task_id).and_then(|task| task.parent.clone());
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 64 {
                break;
            }
            out.push(id.clone());
            current = self.tasks.get(&id).and_then(|task| task.parent.clone());
        }
        out
    }

    /// Whether a task should use a full-screen reminder. A mark on the task,
    /// any parent task, its project or any folder above the project opts it in.
    pub fn wants_fullscreen_reminder(&self, task_id: &TaskId) -> bool {
        if self
            .tasks
            .get(task_id)
            .is_some_and(|task| task.fullscreen_reminder)
        {
            return true;
        }
        let mut current = self.tasks.get(task_id).and_then(|task| task.parent.clone());
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 64 {
                break;
            }
            if let Some(task) = self.tasks.get(&id) {
                if task.fullscreen_reminder {
                    return true;
                }
                current = task.parent.clone();
            } else {
                break;
            }
        }
        let Some(project_id) = self.effective_project(task_id) else {
            return false;
        };
        let Some(project) = self.projects.get(&project_id) else {
            return false;
        };
        if project.fullscreen_reminder {
            return true;
        }
        let mut folder = project.folder.clone();
        let mut guard = 0;
        while let Some(id) = folder {
            guard += 1;
            if guard > 64 {
                break;
            }
            let Some(node) = self.folders.get(&id) else {
                break;
            };
            if node.fullscreen_reminder {
                return true;
            }
            folder = node.parent.clone();
        }
        false
    }

    /// The stamp a full-screen reminder should use. A task can follow its due
    /// date or carry an independent reminder time.
    pub fn reminder_stamp(&self, task_id: &TaskId) -> Option<Stamp> {
        let task = self.tasks.get(task_id)?;
        if task.reminder_match_due {
            task.due
        } else {
            task.reminder_at
        }
    }

    /// Every notification time that should take over the screen for a task.
    /// A multi-select set on the task comes first; a legacy task-level mark
    /// (or an inherited mark from a parent/project/folder) falls back to the
    /// old single reminder stamp.
    pub fn fullscreen_reminder_stamps(&self, task_id: &TaskId) -> Vec<Stamp> {
        let Some(task) = self.tasks.get(task_id) else {
            return Vec::new();
        };
        let mut stamps: Vec<Stamp> = if task.fullscreen_notifications.is_empty() {
            if self.wants_fullscreen_reminder(task_id) {
                self.reminder_stamp(task_id).into_iter().collect()
            } else {
                Vec::new()
            }
        } else {
            task.fullscreen_notifications
                .iter()
                .filter_map(|seconds| {
                    chrono::DateTime::<chrono::Utc>::from_timestamp(*seconds, 0).map(|at| Stamp {
                        at,
                        has_time: true,
                    })
                })
                .collect()
        };
        stamps.sort_by_key(|stamp| stamp.at);
        stamps.dedup_by_key(|stamp| stamp.at);
        stamps
    }

    pub fn effective_project(&self, task_id: &TaskId) -> Option<ProjectId> {
        let mut current = self.tasks.get(task_id).and_then(|task| task.parent.clone());
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 64 {
                break;
            }
            if let Some(task) = self.tasks.get(&id) {
                if let Some(project) = &task.project {
                    return Some(project.clone());
                }
                current = task.parent.clone();
            } else {
                break;
            }
        }
        self.tasks
            .get(task_id)
            .and_then(|task| task.project.clone())
    }

    /// True when the task's project is archived. An archived project leaves
    /// the active library, so its actions must leave the active perspectives
    /// with it even though the tasks stay in the database for the Archive.
    pub fn task_project_is_archived(&self, task_id: &TaskId) -> bool {
        self.effective_project(task_id)
            .and_then(|project| self.projects.get(&project))
            .is_some_and(|project| project.is_archived())
    }

    /// True when the task has no project or its project is open and unarchived.
    /// Closed projects keep their history, but their actions do not belong in
    /// Today or Forecast.
    pub fn task_project_is_open(&self, task_id: &TaskId) -> bool {
        match self.effective_project(task_id) {
            Some(project) => self
                .projects
                .get(&project)
                .is_none_or(|project| project.status.is_open() && !project.is_archived()),
            None => true,
        }
    }

    /// The planned date a task actually shows: its own, otherwise the nearest
    /// parent action's, otherwise its project's. Planned dates never affect
    /// availability.
    pub fn effective_planned(&self, task_id: &TaskId) -> Option<Stamp> {
        let mut current = Some(task_id.clone());
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 64 {
                break;
            }
            let Some(task) = self.tasks.get(&id) else {
                break;
            };
            if let Some(planned) = task.planned {
                return Some(planned);
            }
            current = task.parent.clone();
        }
        self.effective_project(task_id)
            .and_then(|project| self.projects.get(&project))
            .and_then(|project| project.planned)
    }

    /// The defer date imposed by the task's containers, excluding its own.
    fn container_defer(&self, task_id: &TaskId) -> Option<Stamp> {
        let task = self.tasks.get(task_id)?;
        let mut latest: Option<Stamp> = None;
        let mut ancestor = task.parent.clone();
        let mut guard = 0;
        while let Some(id) = ancestor {
            guard += 1;
            if guard > 64 {
                break;
            }
            let Some(parent) = self.tasks.get(&id) else {
                break;
            };
            if let Some(defer) = parent.defer {
                latest = match latest {
                    Some(current) if current.at >= defer.at => Some(current),
                    _ => Some(defer),
                };
            }
            ancestor = parent.parent.clone();
        }
        if let Some(project) = self
            .effective_project(task_id)
            .and_then(|project| self.projects.get(&project))
        {
            if let Some(defer) = project.defer {
                latest = match latest {
                    Some(current) if current.at >= defer.at => Some(current),
                    _ => Some(defer),
                };
            }
        }
        latest
    }

    /// The due date imposed by the task's containers, excluding its own.
    fn container_due(&self, task_id: &TaskId) -> Option<Stamp> {
        let task = self.tasks.get(task_id)?;
        let mut earliest: Option<Stamp> = None;
        let mut ancestor = task.parent.clone();
        let mut guard = 0;
        while let Some(id) = ancestor {
            guard += 1;
            if guard > 64 {
                break;
            }
            let Some(parent) = self.tasks.get(&id) else {
                break;
            };
            if let Some(due) = parent.due {
                earliest = match earliest {
                    Some(current) if current.at <= due.at => Some(current),
                    _ => Some(due),
                };
            }
            ancestor = parent.parent.clone();
        }
        if let Some(project) = self
            .effective_project(task_id)
            .and_then(|project| self.projects.get(&project))
        {
            if let Some(due) = project.due {
                earliest = match earliest {
                    Some(current) if current.at <= due.at => Some(current),
                    _ => Some(due),
                };
            }
        }
        earliest
    }

    /// Clamp one task's stored dates to its current container. Used only after
    /// an explicit Adjust dates confirmation.
    pub fn clamp_task_to_container(&mut self, task_id: &TaskId) -> bool {
        let container_due = self.container_due(task_id);
        let container_defer = self.container_defer(task_id);
        let Some(task) = self.tasks.get_mut(task_id) else {
            return false;
        };
        let mut changed = false;
        if let (Some(due), Some(limit)) = (task.due, container_due) {
            if due.local_date() > limit.local_date() {
                task.due = Some(limit);
                changed = true;
            }
        }
        if let (Some(defer), Some(limit)) = (task.defer, container_defer) {
            if defer.local_date() < limit.local_date() {
                task.defer = Some(limit);
                changed = true;
            }
        }
        changed
    }

    /// Clamp every task in a project to the project's dates.
    pub fn clamp_tasks_in_project(&mut self, project: &ProjectId) -> usize {
        let ids: Vec<TaskId> = self
            .tasks
            .values()
            .filter(|task| task.project.as_ref() == Some(project))
            .map(|task| task.id.clone())
            .collect();
        ids.iter()
            .filter(|id| self.clamp_task_to_container(id))
            .count()
    }

    /// Stored dates that a container would change. Used by moves and edits.
    pub fn date_conflicts(&self, ids: &[TaskId]) -> Vec<DateConflict> {
        let mut out = Vec::new();
        for id in ids {
            let Some(task) = self.tasks.get(id) else {
                continue;
            };
            if task.completed || task.is_trashed() {
                continue;
            }
            let container_due = self.container_due(id);
            let container_defer = self.container_defer(id);
            let due = match (task.due, container_due) {
                (Some(from), Some(to)) if from.local_date() > to.local_date() => Some((from, to)),
                _ => None,
            };
            let defer = match (task.defer, container_defer) {
                (Some(from), Some(to)) if from.local_date() < to.local_date() => Some((from, to)),
                _ => None,
            };
            if due.is_some() || defer.is_some() {
                let container = task.parent.as_ref().and_then(|parent| {
                    self.tasks
                        .get(parent)
                        .map(|parent| (parent.title.clone(), true))
                });
                out.push(DateConflict {
                    task: id.clone(),
                    title: task.title.clone(),
                    container,
                    due,
                    defer,
                });
            }
        }
        out
    }

    /// The latest defer date in the task's container chain. A project or
    /// parent action cannot be started before its own defer date, so the
    /// effective defer is the maximum of the task, its ancestors and its
    /// project.
    pub fn effective_defer(&self, task_id: &TaskId) -> Option<Stamp> {
        let task = self.tasks.get(task_id)?;
        let mut latest = task.defer;
        let mut ancestor = task.parent.clone();
        let mut guard = 0;
        while let Some(id) = ancestor {
            guard += 1;
            if guard > 64 {
                break;
            }
            let Some(parent) = self.tasks.get(&id) else {
                break;
            };
            if let Some(defer) = parent.defer {
                latest = match latest {
                    Some(current) if current.at >= defer.at => Some(current),
                    _ => Some(defer),
                };
            }
            ancestor = parent.parent.clone();
        }
        if let Some(project) = self
            .effective_project(task_id)
            .and_then(|project| self.projects.get(&project))
        {
            if let Some(defer) = project.defer {
                latest = match latest {
                    Some(current) if current.at >= defer.at => Some(current),
                    _ => Some(defer),
                };
            }
        }
        latest
    }

    /// The earliest due date in the task's container chain. A project or
    /// parent action must be finished by its own due date, so the effective
    /// due is the minimum of the task, its ancestors and its project.
    pub fn effective_due(&self, task_id: &TaskId) -> Option<Stamp> {
        let task = self.tasks.get(task_id)?;
        let mut earliest = task.due;
        let mut ancestor = task.parent.clone();
        let mut guard = 0;
        while let Some(id) = ancestor {
            guard += 1;
            if guard > 64 {
                break;
            }
            let Some(parent) = self.tasks.get(&id) else {
                break;
            };
            if let Some(due) = parent.due {
                earliest = match earliest {
                    Some(current) if current.at <= due.at => Some(current),
                    _ => Some(due),
                };
            }
            ancestor = parent.parent.clone();
        }
        if let Some(project) = self
            .effective_project(task_id)
            .and_then(|project| self.projects.get(&project))
        {
            if let Some(due) = project.due {
                earliest = match earliest {
                    Some(current) if current.at <= due.at => Some(current),
                    _ => Some(due),
                };
            }
        }
        earliest
    }

    pub fn task_depth(&self, task_id: &TaskId) -> u32 {
        self.task_ancestors(task_id).len() as u32
    }

    /// Flattened project outline, skipping completed subtrees when asked.
    pub fn project_outline(
        &self,
        project: &ProjectId,
        include_completed: bool,
    ) -> Vec<ProjectTaskRow> {
        self.project_outline_with(project, include_completed, false)
    }

    /// Like [`Db::project_outline`], but finished subtasks can stay in the
    /// outline even while completed root tasks are hidden. The GUI uses this
    /// for the per-device "Keep completed subtasks" preference.
    pub fn project_outline_with(
        &self,
        project: &ProjectId,
        include_completed: bool,
        keep_completed_subtasks: bool,
    ) -> Vec<ProjectTaskRow> {
        let mut out = Vec::new();
        let Some(project) = self.projects.get(project) else {
            return out;
        };
        for task_id in &project.task_order {
            self.collect_outline(
                task_id,
                0,
                include_completed,
                keep_completed_subtasks,
                &mut out,
            );
        }
        out
    }

    fn collect_outline(
        &self,
        task_id: &TaskId,
        depth: u32,
        include_completed: bool,
        keep_completed_subtasks: bool,
        out: &mut Vec<ProjectTaskRow>,
    ) {
        let Some(task) = self.tasks.get(task_id) else {
            return;
        };
        if task.is_trashed() {
            return;
        }
        let keep_completed = include_completed || (keep_completed_subtasks && depth > 0);
        if task.completed && !keep_completed {
            return;
        }
        out.push(ProjectTaskRow {
            task: task_id.clone(),
            depth,
        });
        for child in &task.child_order {
            self.collect_outline(
                child,
                depth + 1,
                include_completed,
                keep_completed_subtasks,
                out,
            );
        }
    }

    pub fn inbox_outline(&self, include_completed: bool) -> Vec<ProjectTaskRow> {
        let mut out = Vec::new();
        for task_id in &self.inbox_order {
            self.collect_outline(task_id, 0, include_completed, false, &mut out);
        }
        out
    }

    /// Inbox roots that have no schedule, with their subtasks. Scheduling a
    /// task to a day is how it leaves the Inbox, the way Things 3 files
    /// scheduled work into Today/Upcoming. Root order is unchanged, so an
    /// unscheduled task keeps its place when a dated one leaves.
    pub fn inbox_unscheduled_outline(&self, include_completed: bool) -> Vec<ProjectTaskRow> {
        let mut out = Vec::new();
        for task_id in &self.inbox_order {
            let Some(task) = self.tasks.get(task_id) else {
                continue;
            };
            if task.due.is_some() || task.defer.is_some() {
                continue;
            }
            self.collect_outline(task_id, 0, include_completed, false, &mut out);
        }
        out
    }

    pub fn tasks_in_project(&self, project: &ProjectId, include_completed: bool) -> Vec<TaskId> {
        self.project_outline(project, include_completed)
            .into_iter()
            .map(|row| row.task)
            .collect()
    }

    /// Open (not completed) tasks in a project, including subtasks.
    pub fn project_open_count(&self, project: &ProjectId) -> usize {
        self.project_counts(project).open
    }

    /// Counts for one project from a single tree walk (see
    /// [`ProjectTaskCounts`] for the open-count pruning rule).
    fn project_counts(&self, project: &ProjectId) -> ProjectTaskCounts {
        let mut counts = ProjectTaskCounts::default();
        if let Some(project) = self.projects.get(project) {
            for root in &project.task_order {
                self.collect_project_counts(root, false, &mut counts);
            }
        }
        counts
    }

    fn collect_project_counts(
        &self,
        task_id: &TaskId,
        ancestor_completed: bool,
        counts: &mut ProjectTaskCounts,
    ) {
        let Some(task) = self.tasks.get(task_id) else {
            return;
        };
        if task.is_trashed() {
            return;
        }
        counts.total += 1;
        if task.completed {
            counts.done += 1;
        }
        if !task.completed && !ancestor_completed {
            counts.open += 1;
        }
        let below_completed = ancestor_completed || task.completed;
        for child in &task.child_order {
            self.collect_project_counts(child, below_completed, counts);
        }
    }

    /// Every project's counts, one walk per project. For callers that need
    /// all projects per frame (the sidebar badges) instead of two outline
    /// rebuilds per project.
    pub fn project_task_counts(&self) -> BTreeMap<ProjectId, ProjectTaskCounts> {
        self.projects
            .keys()
            .map(|id| (id.clone(), self.project_counts(id)))
            .collect()
    }

    /// Projects inside a folder that still want attention, matching the
    /// sidebar. Closed projects stay in the library but are hidden from the
    /// rail, and a project showing a tick (tasks, but none left open) no longer
    /// counts as active, so a folder badge reports live work rather than how
    /// many projects happen to live under it.
    pub fn folder_active_project_count(&self, folder: &FolderId) -> usize {
        let mut count = 0;
        for child in self.container_children(Some(folder.clone())) {
            match child {
                ContainerId::Project(id) => {
                    if self
                        .projects
                        .get(id)
                        .is_some_and(|project| {
                            !project.is_archived() && project.status.is_open()
                        })
                        && !self.project_is_ticked(id)
                    {
                        count += 1;
                    }
                }
                ContainerId::Folder(id) => count += self.folder_active_project_count(id),
            }
        }
        count
    }

    pub fn project_progress(&self, project: &ProjectId) -> (usize, usize) {
        let counts = self.project_counts(project);
        (counts.done, counts.total)
    }

    /// True when the project has tasks but none left open, which is exactly
    /// when the sidebar replaces its number with a tick.
    pub fn project_is_ticked(&self, project: &ProjectId) -> bool {
        let (done, total) = self.project_progress(project);
        total > 0 && done == total
    }

    // ------------------------------------------------------------- containers

    pub fn container_children(&self, parent: Option<FolderId>) -> &[ContainerId] {
        match parent {
            None => &self.root,
            Some(folder) => self
                .folders
                .get(&folder)
                .map(|folder| folder.child_order.as_slice())
                .unwrap_or(&[]),
        }
    }

    fn container_children_mut(
        &mut self,
        parent: Option<FolderId>,
    ) -> Option<&mut Vec<ContainerId>> {
        match parent {
            None => Some(&mut self.root),
            Some(folder) => self.folders.get_mut(&folder).map(|f| &mut f.child_order),
        }
    }

    pub fn detach_container(&mut self, container: &ContainerId) {
        let parent = match container {
            ContainerId::Folder(id) => self
                .folders
                .get(id)
                .and_then(|folder| folder.parent.clone()),
            ContainerId::Project(id) => self
                .projects
                .get(id)
                .and_then(|project| project.folder.clone()),
        };
        if let Some(list) = self.container_children_mut(parent) {
            list.retain(|item| item != container);
        }
        match container {
            ContainerId::Folder(id) => {
                if let Some(folder) = self.folders.get_mut(id) {
                    folder.parent = None;
                }
            }
            ContainerId::Project(id) => {
                if let Some(project) = self.projects.get_mut(id) {
                    project.folder = None;
                }
            }
        }
    }

    pub fn insert_container(
        &mut self,
        parent: Option<FolderId>,
        container: ContainerId,
        position: ContainerPosition,
    ) {
        let target = match &position {
            ContainerPosition::Start => 0,
            ContainerPosition::End => usize::MAX,
            ContainerPosition::Index(index) => *index,
            ContainerPosition::Before(id) => self
                .container_children(parent.clone())
                .iter()
                .position(|item| item == id)
                .unwrap_or(usize::MAX),
            ContainerPosition::After(id) => self
                .container_children(parent.clone())
                .iter()
                .position(|item| item == id)
                .map(|index| index + 1)
                .unwrap_or(usize::MAX),
        };
        match &container {
            ContainerId::Folder(id) => {
                if let Some(folder) = self.folders.get_mut(id) {
                    folder.parent = parent.clone();
                }
            }
            ContainerId::Project(id) => {
                if let Some(project) = self.projects.get_mut(id) {
                    project.folder = parent.clone();
                }
            }
        }
        if let Some(list) = self.container_children_mut(parent) {
            let index = target.min(list.len());
            list.insert(index, container);
        }
    }

    pub fn flatten_containers(&self) -> Vec<ContainerRow> {
        let mut out = Vec::new();
        for container in &self.root {
            self.collect_container(container, 0, &mut out);
        }
        out
    }

    fn collect_container(&self, container: &ContainerId, depth: u32, out: &mut Vec<ContainerRow>) {
        out.push(ContainerRow {
            container: container.clone(),
            depth,
        });
        if let ContainerId::Folder(folder_id) = container {
            if let Some(folder) = self.folders.get(folder_id) {
                for child in &folder.child_order {
                    self.collect_container(child, depth + 1, out);
                }
            }
        }
    }

    /// Every folder and project inside `folder`, depth-first, so Settings can
    /// hide a whole subtree with one click.
    pub fn folder_containers(&self, folder: &FolderId) -> Vec<ContainerId> {
        let mut out = Vec::new();
        self.collect_containers(folder, &mut out);
        out
    }

    fn collect_containers(&self, folder: &FolderId, out: &mut Vec<ContainerId>) {
        if let Some(folder) = self.folders.get(folder) {
            for child in &folder.child_order {
                if out.contains(child) {
                    continue;
                }
                out.push(child.clone());
                if let ContainerId::Folder(id) = child {
                    self.collect_containers(id, out);
                }
            }
        }
    }

    pub fn folder_descendants(&self, folder: &FolderId) -> Vec<FolderId> {
        let mut out = Vec::new();
        if let Some(folder) = self.folders.get(folder) {
            for child in &folder.child_order {
                if let ContainerId::Folder(id) = child
                    && !out.contains(id)
                {
                    out.push(id.clone());
                    out.extend(self.folder_descendants(id));
                }
            }
        }
        out
    }

    pub fn project_is_in_folder(
        &self,
        project: &ProjectId,
        folder: &FolderId,
        include_children: bool,
    ) -> bool {
        let Some(project) = self.projects.get(project) else {
            return false;
        };
        let Some(parent) = project.folder.clone() else {
            return false;
        };
        if &parent == folder {
            return true;
        }
        if include_children {
            return self.folder_descendants(folder).contains(&parent);
        }
        false
    }

    pub fn folder_path(&self, folder: &FolderId) -> String {
        let mut parts = Vec::new();
        let mut current = Some(folder.clone());
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 64 {
                break;
            }
            if let Some(folder) = self.folders.get(&id) {
                parts.push(folder.name.clone());
                current = folder.parent.clone();
            } else {
                break;
            }
        }
        parts.reverse();
        parts.join(" / ")
    }

    pub fn project_path(&self, project: &ProjectId) -> String {
        let Some(project) = self.projects.get(project) else {
            return String::new();
        };
        match &project.folder {
            Some(folder) => format!("{} / {}", self.folder_path(folder), project.name),
            None => project.name.clone(),
        }
    }

    // ------------------------------------------------------------------- tags

    pub fn tag_roots(&self) -> &[TagId] {
        &self.tag_roots
    }

    pub fn tag_children(&self, tag: &TagId) -> &[TagId] {
        self.tags
            .get(tag)
            .map(|tag| tag.child_order.as_slice())
            .unwrap_or(&[])
    }

    pub fn tag_descendants(&self, tag: &TagId) -> Vec<TagId> {
        let mut out = Vec::new();
        if let Some(tag) = self.tags.get(tag) {
            for child in &tag.child_order {
                if !out.contains(child) {
                    out.push(child.clone());
                    out.extend(self.tag_descendants(child));
                }
            }
        }
        out
    }

    /// The folders above `folder`, nearest first.
    pub fn folder_ancestors(&self, folder: &FolderId) -> Vec<FolderId> {
        let mut out = Vec::new();
        let mut current = self.folders.get(folder).and_then(|folder| folder.parent.clone());
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 64 {
                break;
            }
            out.push(id.clone());
            current = self.folders.get(&id).and_then(|folder| folder.parent.clone());
        }
        out
    }

    pub fn tag_ancestors(&self, tag: &TagId) -> Vec<TagId> {
        let mut out = Vec::new();
        let mut current = self.tags.get(tag).and_then(|tag| tag.parent.clone());
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 64 {
                break;
            }
            out.push(id.clone());
            current = self.tags.get(&id).and_then(|tag| tag.parent.clone());
        }
        out
    }

    /// The home tag's location, when one is set and located.
    pub fn home_location(&self) -> Option<crate::model::Geo> {
        self.settings
            .home_tag
            .as_ref()
            .and_then(|id| self.tags.get(id))
            .and_then(|tag| tag.location)
    }

    /// Where Nearby measures from: the home tag, otherwise the chosen place.
    pub fn nearby_origin(&self) -> Option<crate::model::Geo> {
        self.home_location().or(self.settings.current_location)
    }

    /// The name shown beside the distance: the home tag path, otherwise the
    /// chosen place's name.
    pub fn nearby_origin_name(&self) -> Option<String> {
        let home = self
            .settings
            .home_tag
            .as_ref()
            .and_then(|id| self.tags.get(id))
            .filter(|tag| tag.location.is_some())
            .map(|tag| self.tag_path(&tag.id));
        home.or_else(|| self.settings.current_location_name.clone())
    }

    pub fn tag_path(&self, tag: &TagId) -> String {
        let mut parts = Vec::new();
        let mut current = Some(tag.clone());
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            if guard > 64 {
                break;
            }
            if let Some(tag) = self.tags.get(&id) {
                parts.push(tag.name.clone());
                current = tag.parent.clone();
            } else {
                break;
            }
        }
        parts.reverse();
        parts.join(" / ")
    }

    pub fn flatten_tags(&self) -> Vec<TagRow> {
        let mut out = Vec::new();
        for tag in &self.tag_roots {
            self.collect_tag(tag, 0, &mut out);
        }
        out
    }

    fn collect_tag(&self, tag: &TagId, depth: u32, out: &mut Vec<TagRow>) {
        out.push(TagRow {
            tag: tag.clone(),
            depth,
        });
        if let Some(tag) = self.tags.get(tag) {
            for child in &tag.child_order {
                self.collect_tag(child, depth + 1, out);
            }
        }
    }

    /// Tag availability including inherited blocked/on-hold state.
    pub fn tag_is_available(&self, tag: &TagId) -> bool {
        let Some(tag) = self.tags.get(tag) else {
            return true;
        };
        if tag.status != TagStatus::Available {
            return false;
        }
        tag.parent
            .as_ref()
            .map(|parent| self.tag_is_available(parent))
            .unwrap_or(true)
    }

    pub fn tag_usage_count(&self, tag: &TagId, include_children: bool) -> usize {
        let mut ids = BTreeSet::from([tag.clone()]);
        if include_children {
            ids.extend(self.tag_descendants(tag));
        }
        self.tasks
            .values()
            .filter(|task| {
                !task.completed
                    && !task.is_trashed()
                    && !self.task_project_is_archived(&task.id)
                    && task.tags.iter().any(|t| ids.contains(t))
            })
            .count()
    }

    /// Usage counts for every tag in one pass over the tasks: each
    /// qualifying task (open, not trashed, project not archived) counts once
    /// toward each of its tags and every ancestor of those tags — exactly
    /// `tag_usage_count(tag, true)` for every tag, without rescanning the
    /// task list per tag.
    pub fn tag_usage_counts(&self) -> BTreeMap<TagId, usize> {
        let mut counts: BTreeMap<TagId, usize> = BTreeMap::new();
        for task in self.tasks.values() {
            if task.completed
                || task.is_trashed()
                || self.task_project_is_archived(&task.id)
            {
                continue;
            }
            let mut touched: BTreeSet<TagId> = BTreeSet::new();
            for tag in &task.tags {
                let mut current = Some(tag.clone());
                let mut guard = 0;
                while let Some(id) = current {
                    guard += 1;
                    if guard > 64 || !touched.insert(id.clone()) {
                        break;
                    }
                    current = self.tags.get(&id).and_then(|tag| tag.parent.clone());
                }
            }
            for tag in touched {
                *counts.entry(tag).or_default() += 1;
            }
        }
        counts
    }

    /// Tags in sidebar order: busiest first, then case-insensitive name, with
    /// the id as a stable tie-break. `parent` selects a level of the tree.
    pub fn tags_sorted_by_usage(&self, parent: Option<&TagId>) -> Vec<TagId> {
        let mut tags = match parent {
            Some(tag) => self.tag_children(tag).to_vec(),
            None => self.tag_roots().to_vec(),
        };
        let counts = self.tag_usage_counts();
        tags.sort_by_cached_key(|tag| {
            (
                std::cmp::Reverse(counts.get(tag).copied().unwrap_or(0)),
                self.tag_name_key(tag),
                tag.clone(),
            )
        });
        tags
    }

    fn tag_name_key(&self, tag: &TagId) -> String {
        self.tags
            .get(tag)
            .map(|tag| tag.name.to_lowercase())
            .unwrap_or_default()
    }

    pub fn ensure_tag_path(&mut self, path: &str, create: bool) -> Result<TagId> {
        let parts: Vec<&str> = path
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            return Err(Error::invalid("empty tag name"));
        }
        let mut parent: Option<TagId> = None;
        for (index, part) in parts.iter().enumerate() {
            let siblings = match &parent {
                Some(id) => self.tag_children(id).to_vec(),
                None => self.tag_roots.clone(),
            };
            let found = siblings.into_iter().find(|id| {
                self.tags
                    .get(id)
                    .is_some_and(|tag| tag.name.eq_ignore_ascii_case(part))
            });
            match found {
                Some(id) => parent = Some(id),
                None if create => {
                    let mut tag = Tag::new(*part);
                    tag.parent = parent.clone();
                    let id = tag.id.clone();
                    self.tags.insert(id.clone(), tag);
                    match &parent {
                        Some(parent_id) => {
                            if let Some(parent_tag) = self.tags.get_mut(parent_id) {
                                parent_tag.child_order.push(id.clone());
                            }
                        }
                        None => self.tag_roots.push(id.clone()),
                    }
                    parent = Some(id);
                }
                None => {
                    return Err(Error::not_found("tag", parts[..=index].join(" / ")));
                }
            }
        }
        parent.ok_or_else(|| Error::invalid("empty tag path"))
    }

    pub fn find_tag_path(&self, path: &str) -> Option<TagId> {
        let mut parent: Option<TagId> = None;
        let parts: Vec<&str> = path
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            return None;
        }
        for part in parts {
            let siblings = match &parent {
                Some(id) => self.tag_children(id).to_vec(),
                None => self.tag_roots.clone(),
            };
            let found = siblings.into_iter().find(|id| {
                self.tags
                    .get(id)
                    .is_some_and(|tag| tag.name.eq_ignore_ascii_case(part))
            })?;
            parent = Some(found);
        }
        parent
    }

    // -------------------------------------------------------------- projects

    pub fn find_project_by_name(&self, name: &str) -> Option<ProjectId> {
        let target = name.trim();
        let mut matches = self
            .projects
            .values()
            .filter(|project| project.name.eq_ignore_ascii_case(target))
            .map(|project| project.id.clone());
        let first = matches.next()?;
        match matches.next() {
            Some(_) => None,
            None => Some(first),
        }
    }

    pub fn find_project_by_path(&self, path: &str) -> Option<ProjectId> {
        let path = path.trim();
        if let Some((folder_path, name)) = path.rsplit_once('/') {
            let folder_id = self.find_folder_path(folder_path)?;
            return self
                .projects
                .values()
                .find(|project| {
                    project.folder.as_ref() == Some(&folder_id)
                        && project.name.eq_ignore_ascii_case(name.trim())
                })
                .map(|project| project.id.clone());
        }
        self.find_project_by_name(path)
    }

    pub fn find_folder_path(&self, path: &str) -> Option<FolderId> {
        let mut parent: Option<FolderId> = None;
        let parts: Vec<&str> = path
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            return None;
        }
        for part in parts {
            let siblings = self.container_children(parent.clone()).to_vec();
            let found = siblings.into_iter().find_map(|container| match container {
                ContainerId::Folder(id)
                    if self
                        .folders
                        .get(&id)
                        .is_some_and(|folder| folder.name.eq_ignore_ascii_case(part)) =>
                {
                    Some(id)
                }
                _ => None,
            })?;
            parent = Some(found);
        }
        parent
    }

    pub fn ensure_folder_path(&mut self, path: &str) -> Result<FolderId> {
        let mut parent: Option<FolderId> = None;
        let parts: Vec<&str> = path
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            return Err(Error::invalid("empty folder name"));
        }
        for part in parts {
            let found = self
                .container_children(parent.clone())
                .iter()
                .find_map(|c| {
                    if let ContainerId::Folder(id) = c {
                        self.folders
                            .get(id)
                            .filter(|folder| folder.name.eq_ignore_ascii_case(part))
                            .map(|_| id.clone())
                    } else {
                        None
                    }
                });
            match found {
                Some(id) => parent = Some(id),
                None => {
                    let mut folder = Folder::new(part);
                    folder.parent = parent.clone();
                    let id = folder.id.clone();
                    self.folders.insert(id.clone(), folder);
                    self.insert_container(
                        parent.clone(),
                        ContainerId::Folder(id.clone()),
                        ContainerPosition::End,
                    );
                    parent = Some(id);
                }
            }
        }
        parent.ok_or_else(|| Error::invalid("empty folder path"))
    }

    pub fn ensure_project_path(&mut self, path: &str) -> Result<ProjectId> {
        if let Some(id) = self.find_project_by_path(path) {
            return Ok(id);
        }
        let (folder, name) = match path.rsplit_once('/') {
            Some((folder_path, name)) => (
                Some(self.ensure_folder_path(folder_path)?),
                name.trim().to_string(),
            ),
            None => (None, path.trim().to_string()),
        };
        if name.is_empty() {
            return Err(Error::invalid("empty project name"));
        }
        let mut project = Project::new(name);
        project.review_interval_days = self.settings.default_review_days.max(1);
        project.next_review = crate::time::local_date(now())
            + chrono::Duration::days(project.review_interval_days as i64);
        project.folder = folder.clone();
        let id = project.id.clone();
        self.projects.insert(id.clone(), project);
        self.insert_container(
            folder,
            ContainerId::Project(id.clone()),
            ContainerPosition::End,
        );
        Ok(id)
    }

    pub fn project_count(&self, folder: &FolderId) -> usize {
        let mut count = 0;
        for child in self.container_children(Some(folder.clone())) {
            match child {
                ContainerId::Project(_) => count += 1,
                ContainerId::Folder(id) => count += self.project_count(id),
            }
        }
        count
    }

    // -------------------------------------------------------------- utilities

    pub fn tasks_tagged(&self, tag: &TagId, include_children: bool) -> Vec<TaskId> {
        let mut tags = BTreeSet::from([tag.clone()]);
        if include_children {
            tags.extend(self.tag_descendants(tag));
        }
        let mut out: Vec<TaskId> = self
            .tasks
            .values()
            .filter(|task| !task.is_trashed() && task.tags.iter().any(|t| tags.contains(t)))
            .map(|task| task.id.clone())
            .collect();
        out.sort_by_cached_key(|id| {
            let task = &self.tasks[id];
            (
                task.completed,
                task.due.map(|s| s.at),
                task.title.to_lowercase(),
            )
        });
        out
    }

    pub fn all_open_tasks(&self) -> impl Iterator<Item = &Task> {
        self.tasks
            .values()
            .filter(|task| !task.completed && !task.is_trashed())
    }

    /// Root-level tasks currently in Trash, newest first. Ancestors are not
    /// shown separately so a deleted branch stays one restorable row.
    pub fn trashed_roots(&self) -> Vec<TaskId> {
        let mut roots: Vec<&Task> = self
            .tasks
            .values()
            .filter(|task| {
                task.is_trashed()
                    && task
                        .parent
                        .as_ref()
                        .and_then(|parent| self.tasks.get(parent))
                        .is_none_or(|parent| !parent.is_trashed())
            })
            .collect();
        roots.sort_by_key(|task| std::cmp::Reverse(task.trashed_at));
        roots.into_iter().map(|task| task.id.clone()).collect()
    }

    pub fn trash_count(&self) -> usize {
        self.trashed_roots().len()
    }

    pub fn is_review_due(&self, project: &ProjectId, today: NaiveDate) -> bool {
        self.projects
            .get(project)
            .is_some_and(|project| project.is_due_for_review(today))
    }

    pub fn add_tag_location(&mut self, tag: &TagId, location: Option<Geo>) -> Result<()> {
        self.tag_mut(tag)?.location = location;
        self.touch();
        Ok(())
    }

    // ------------------------------------------------------------ validation

    /// Structural validation. The store refuses to save an invalid database,
    /// so every mutation is checked before it reaches disk.
    pub fn validate(&self) -> Result<()> {
        let mut problems: Vec<String> = Vec::new();

        for (id, task) in &self.tasks {
            if id != &task.id {
                problems.push(format!("task map key {id} does not match id {}", task.id));
            }
            let mut seen: HashSet<TaskId> = HashSet::new();
            let mut current = Some(task.id.clone());
            while let Some(cursor) = current {
                if !seen.insert(cursor.clone()) {
                    problems.push(format!("task {id} has a parent cycle"));
                    break;
                }
                current = self
                    .tasks
                    .get(&cursor)
                    .and_then(|task| task.parent.clone());
            }
            if task.completed && task.completed_at.is_none() {
                problems.push(format!("completed task {id} has no completion date"));
            }
            if let Some(rule) = &task.repeat {
                if !(1..=999).contains(&rule.every) {
                    problems.push(format!("task {id} has a repeat interval outside 1–999"));
                }
                if let RepeatEnd::AfterCount(count) = rule.end
                    && !(1..=999).contains(&count)
                {
                    problems.push(format!("task {id} has a repeat count outside 1–999"));
                }
            }
            let mut checklist_ids: HashSet<ChecklistId> = HashSet::new();
            for item in &task.checklist {
                if item.title.trim().is_empty() {
                    problems.push(format!("task {id} has an empty checklist item"));
                }
                if !checklist_ids.insert(item.id.clone()) {
                    problems.push(format!(
                        "task {id} has a duplicate checklist item {}",
                        item.id
                    ));
                }
            }
        }

        for (id, project) in &self.projects {
            if id != &project.id {
                problems.push(format!(
                    "project map key {id} does not match id {}",
                    project.id
                ));
            }
            if !(1..=365).contains(&project.review_interval_days) {
                problems.push(format!(
                    "project {id} has a review interval outside 1–365"
                ));
            }
        }
        for (id, routine) in &self.routines {
            if id != &routine.id {
                problems.push(format!(
                    "routine map key {id} does not match id {}",
                    routine.id
                ));
            }
            if let Err(message) = routine.validate() {
                problems.push(format!("routine {id}: {message}"));
            }
        }
        if let Err(message) = self.pomodoro.validate(&self.settings.pomodoro) {
            problems.push(format!("pomodoro: {message}"));
        }
        if let Some(task_id) = &self.pomodoro.task_id
            && !self.tasks.contains_key(task_id)
        {
            problems.push(format!(
                "pomodoro is linked to missing task {task_id}"
            ));
        }
        if !(1..=365).contains(&self.settings.default_review_days) {
            problems.push("settings default review days is outside 1–365".to_string());
        }
        for (label, value) in [
            ("show completed days", self.settings.show_completed_days),
            ("changed days", self.settings.changed_days),
            ("due soon days", self.settings.due_soon_days),
            ("trash retention days", self.settings.trash_retention_days),
        ] {
            if value > 3650 {
                problems.push(format!("settings {label} is larger than 3650"));
            }
        }
        for (id, folder) in &self.folders {
            if id != &folder.id {
                problems.push(format!(
                    "folder map key {id} does not match id {}",
                    folder.id
                ));
            }
            let mut seen: HashSet<FolderId> = HashSet::new();
            let mut current = Some(folder.id.clone());
            while let Some(cursor) = current {
                if !seen.insert(cursor.clone()) {
                    problems.push(format!("folder {id} has a parent cycle"));
                    break;
                }
                current = self
                    .folders
                    .get(&cursor)
                    .and_then(|folder| folder.parent.clone());
            }
        }
        for (id, tag) in &self.tags {
            if id != &tag.id {
                problems.push(format!("tag map key {id} does not match id {}", tag.id));
            }
            let mut seen: HashSet<TagId> = HashSet::new();
            let mut current = Some(tag.id.clone());
            while let Some(cursor) = current {
                if !seen.insert(cursor.clone()) {
                    problems.push(format!("tag {id} has a parent cycle"));
                    break;
                }
                current = self.tags.get(&cursor).and_then(|tag| tag.parent.clone());
            }
        }
        for (id, perspective) in &self.perspectives {
            if id != &perspective.id {
                problems.push(format!(
                    "perspective map key {id} does not match id {}",
                    perspective.id
                ));
            }
            if perspective.filter.depth() > 64 {
                problems.push(format!("perspective {id} has an over-deep filter"));
            }
        }

        // Task order arrays.
        let mut ordered: HashSet<TaskId> = HashSet::new();
        for task in self.tasks.values() {
            for child in &task.child_order {
                if !ordered.insert(child.clone()) {
                    problems.push(format!("task {child} appears more than once in task order"));
                }
                match self.tasks.get(child) {
                    None => problems.push(format!("missing child task {child}")),
                    Some(child_task) => {
                        if child_task.parent.as_ref() != Some(&task.id) {
                            problems.push(format!(
                                "task {child} is ordered under {} but has a different parent",
                                task.id
                            ));
                        }
                        if child_task.project != task.project {
                            problems
                                .push(format!("task {child} project differs from parent project"));
                        }
                    }
                }
            }
        }
        for project in self.projects.values() {
            for task_id in &project.task_order {
                if !ordered.insert(task_id.clone()) {
                    problems.push(format!(
                        "task {task_id} appears more than once in task order"
                    ));
                }
                match self.tasks.get(task_id) {
                    None => problems.push(format!("missing project task {task_id}")),
                    Some(task) => {
                        if task.parent.is_some() {
                            problems
                                .push(format!("project task {task_id} unexpectedly has a parent"));
                        }
                        if task.project.as_ref() != Some(&project.id) {
                            problems.push(format!(
                                "project task {task_id} has the wrong project reference"
                            ));
                        }
                    }
                }
            }
        }
        for task_id in &self.inbox_order {
            if !ordered.insert(task_id.clone()) {
                problems.push(format!(
                    "task {task_id} appears more than once in task order"
                ));
            }
            match self.tasks.get(task_id) {
                None => problems.push(format!("missing inbox task {task_id}")),
                Some(task) => {
                    if task.parent.is_some() || task.project.is_some() {
                        problems.push(format!("inbox task {task_id} has a parent or project"));
                    }
                }
            }
        }
        for task_id in self.tasks.keys() {
            if !ordered.contains(task_id) {
                problems.push(format!("task {task_id} is orphaned (not in any order)"));
            }
        }

        // Folder/container tree.
        let mut containers: HashSet<ContainerId> = HashSet::new();
        for container in &self.root {
            if !containers.insert(container.clone()) {
                problems.push(format!("container {container} appears twice in root"));
            }
            match container {
                ContainerId::Folder(id) => match self.folders.get(id) {
                    None => problems.push(format!("missing root folder {id}")),
                    Some(folder) if folder.parent.is_some() => {
                        problems.push(format!("root folder {id} has a parent"))
                    }
                    _ => {}
                },
                ContainerId::Project(id) => match self.projects.get(id) {
                    None => problems.push(format!("missing root project {id}")),
                    Some(project) if project.folder.is_some() => {
                        problems.push(format!("root project {id} has a folder"))
                    }
                    _ => {}
                },
            }
        }
        for folder in self.folders.values() {
            for child in &folder.child_order {
                if !containers.insert(child.clone()) {
                    problems.push(format!("container {child} appears twice"));
                }
                match child {
                    ContainerId::Folder(id) => match self.folders.get(id) {
                        None => problems.push(format!("missing folder {id}")),
                        Some(child_folder) if child_folder.parent.as_ref() != Some(&folder.id) => {
                            problems.push(format!("folder {id} parent mismatch"))
                        }
                        _ => {}
                    },
                    ContainerId::Project(id) => match self.projects.get(id) {
                        None => problems.push(format!("missing project {id}")),
                        Some(project) if project.folder.as_ref() != Some(&folder.id) => {
                            problems.push(format!("project {id} folder mismatch"))
                        }
                        _ => {}
                    },
                }
            }
        }
        for id in self.folders.keys() {
            if !containers.contains(&ContainerId::Folder(id.clone())) {
                problems.push(format!("folder {id} is orphaned"));
            }
        }
        for id in self.projects.keys() {
            if !containers.contains(&ContainerId::Project(id.clone())) {
                problems.push(format!("project {id} is orphaned"));
            }
        }

        // Tag tree.
        let mut tags_seen: HashSet<TagId> = HashSet::new();
        for id in &self.tag_roots {
            if !tags_seen.insert(id.clone()) {
                problems.push(format!("tag {id} appears twice in roots"));
            }
            match self.tags.get(id) {
                None => problems.push(format!("missing root tag {id}")),
                Some(tag) if tag.parent.is_some() => {
                    problems.push(format!("root tag {id} has a parent"))
                }
                _ => {}
            }
        }
        for tag in self.tags.values() {
            for child in &tag.child_order {
                if !tags_seen.insert(child.clone()) {
                    problems.push(format!("tag {child} appears twice"));
                }
                match self.tags.get(child) {
                    None => problems.push(format!("missing tag {child}")),
                    Some(child_tag) if child_tag.parent.as_ref() != Some(&tag.id) => {
                        problems.push(format!("tag {child} parent mismatch"))
                    }
                    _ => {}
                }
            }
        }
        for id in self.tags.keys() {
            if !tags_seen.contains(id) {
                problems.push(format!("tag {id} is orphaned"));
            }
        }

        let task_ids: Vec<TaskId> = self.tasks.keys().cloned().collect();
        for conflict in self.date_conflicts(&task_ids) {
            let mut parts = Vec::new();
            if let Some((from, to)) = conflict.due {
                parts.push(format!(
                    "is due {}, which is later than its project or parent’s due date of {}. A task cannot be due after its container",
                    from.local_date().format("%a %b %-d"),
                    to.local_date().format("%a %b %-d")
                ));
            }
            if let Some((from, to)) = conflict.defer {
                parts.push(format!(
                    "defers on {}, which is earlier than its project or parent’s defer date of {}. A task cannot defer before its container",
                    from.local_date().format("%a %b %-d"),
                    to.local_date().format("%a %b %-d")
                ));
            }
            problems.push(format!("Task “{}” {}", conflict.title, parts.join("; ")));
        }
        for project in self.projects.values() {
            if let (Some(due), Some(defer)) = (project.due, project.defer) {
                if due.local_date() < defer.local_date() {
                    problems.push(format!(
                        "Project “{}” is due {}, before its defer date of {}. A project cannot be due before it is deferred",
                        project.name,
                        due.local_date().format("%a %b %-d"),
                        defer.local_date().format("%a %b %-d")
                    ));
                }
            }
        }

        if problems.is_empty() {
            Ok(())
        } else {
            Err(Error::invalid(problems.join("; ")))
        }
    }

    /// Remove dangling references and re-index ordering arrays. Returns a
    /// human-readable list of repairs. Used by `flowlist doctor --fix`.
    pub fn repair(&mut self) -> Vec<String> {
        let mut repaired = Vec::new();

        // Break parent cycles before the order lists are rebuilt. Every task
        // whose chain revisits a node is detached and moved to the Inbox, so
        // the repaired library can validate and open.
        let mut cyclic: HashSet<TaskId> = HashSet::new();
        for id in self.tasks.keys() {
            let mut seen: HashSet<TaskId> = HashSet::new();
            let mut current = Some(id.clone());
            while let Some(cursor) = current {
                if !seen.insert(cursor.clone()) {
                    cyclic.insert(id.clone());
                    break;
                }
                current = self
                    .tasks
                    .get(&cursor)
                    .and_then(|task| task.parent.clone());
            }
        }
        if !cyclic.is_empty() {
            for task in self.tasks.values_mut() {
                task.child_order.retain(|child| !cyclic.contains(child));
                if cyclic.contains(&task.id) {
                    task.parent = None;
                    task.project = None;
                }
            }
            for id in &cyclic {
                if !self.inbox_order.contains(id) {
                    self.inbox_order.push(id.clone());
                }
                repaired.push(format!("detached task {id} from a parent cycle"));
            }
        }

        let mut cyclic_folders: HashSet<FolderId> = HashSet::new();
        for id in self.folders.keys() {
            let mut seen: HashSet<FolderId> = HashSet::new();
            let mut current = Some(id.clone());
            while let Some(cursor) = current {
                if !seen.insert(cursor.clone()) {
                    cyclic_folders.insert(id.clone());
                    break;
                }
                current = self
                    .folders
                    .get(&cursor)
                    .and_then(|folder| folder.parent.clone());
            }
        }
        if !cyclic_folders.is_empty() {
            for folder in self.folders.values_mut() {
                folder.child_order.retain(|child| match child {
                    ContainerId::Folder(id) => !cyclic_folders.contains(id),
                    _ => true,
                });
                if cyclic_folders.contains(&folder.id) {
                    folder.parent = None;
                }
            }
            for id in &cyclic_folders {
                let container = ContainerId::Folder(id.clone());
                if !self.root.contains(&container) {
                    self.root.push(container);
                }
                repaired.push(format!("detached folder {id} from a parent cycle"));
            }
        }

        let mut cyclic_tags: HashSet<TagId> = HashSet::new();
        for id in self.tags.keys() {
            let mut seen: HashSet<TagId> = HashSet::new();
            let mut current = Some(id.clone());
            while let Some(cursor) = current {
                if !seen.insert(cursor.clone()) {
                    cyclic_tags.insert(id.clone());
                    break;
                }
                current = self.tags.get(&cursor).and_then(|tag| tag.parent.clone());
            }
        }
        if !cyclic_tags.is_empty() {
            for tag in self.tags.values_mut() {
                tag.child_order.retain(|child| !cyclic_tags.contains(child));
                if cyclic_tags.contains(&tag.id) {
                    tag.parent = None;
                }
            }
            for id in &cyclic_tags {
                if !self.tag_roots.contains(id) {
                    self.tag_roots.push(id.clone());
                }
                repaired.push(format!("detached tag {id} from a parent cycle"));
            }
        }

        let known_tasks: HashSet<TaskId> = self.tasks.keys().cloned().collect();
        let known_projects: HashSet<ProjectId> = self.projects.keys().cloned().collect();
        let known_folders: HashSet<FolderId> = self.folders.keys().cloned().collect();
        let known_tags: HashSet<TagId> = self.tags.keys().cloned().collect();

        let mut detached_parent_tasks: Vec<TaskId> = Vec::new();
        for task in self.tasks.values_mut() {
            let before = task.child_order.len();
            task.child_order
                .retain(|id| known_tasks.contains(id) && id != &task.id);
            if task.child_order.len() != before {
                repaired.push(format!("removed dangling children from task {}", task.id));
            }
            if let Some(project) = &task.project {
                if !known_projects.contains(project) {
                    task.project = None;
                    repaired.push(format!("cleared missing project on task {}", task.id));
                }
            }
            if let Some(parent) = &task.parent {
                if !known_tasks.contains(parent) {
                    task.parent = None;
                    detached_parent_tasks.push(task.id.clone());
                    repaired.push(format!("cleared missing parent on task {}", task.id));
                }
            }
            if task.completed && task.completed_at.is_none() {
                task.completed_at = Some(task.modified_at);
                repaired.push(format!("restored completion date on task {}", task.id));
            }
            if task.fullscreen_notifications.is_empty() && task.fullscreen_reminder {
                let stamp = if task.reminder_match_due {
                    task.due
                } else {
                    task.reminder_at
                };
                if let Some(stamp) = stamp {
                    task.fullscreen_notifications.insert(stamp.at.timestamp());
                    repaired.push(format!(
                        "migrated the full-screen reminder on task {}",
                        task.id
                    ));
                }
            }
            if !task.fullscreen_notifications.is_empty() && !task.fullscreen_reminder {
                task.fullscreen_reminder = true;
                repaired.push(format!(
                    "restored the full-screen mark on task {}",
                    task.id
                ));
            }
            let mut checklist_ids: HashSet<ChecklistId> = HashSet::new();
            let before_checklist = task.checklist.len();
            task.checklist.retain(|item| {
                if item.title.trim().is_empty() || !checklist_ids.insert(item.id.clone()) {
                    false
                } else {
                    true
                }
            });
            if task.checklist.len() != before_checklist {
                repaired.push(format!("removed invalid checklist items from task {}", task.id));
            }
            if let Some(rule) = &mut task.repeat {
                let before = (rule.every, rule.end);
                rule.every = rule.every.clamp(1, 999);
                if let RepeatEnd::AfterCount(count) = &mut rule.end {
                    *count = (*count).clamp(1, 999);
                }
                if (rule.every, rule.end) != before {
                    repaired.push(format!("clamped repeat rule on task {}", task.id));
                }
            }
        }
        for id in detached_parent_tasks {
            for task in self.tasks.values_mut() {
                task.child_order.retain(|child| child != &id);
            }
        }

        let mut seen: HashSet<TaskId> = HashSet::new();
        let mut dedupe = |list: &mut Vec<TaskId>, seen: &mut HashSet<TaskId>, label: &str| {
            let before = list.len();
            list.retain(|id| known_tasks.contains(id) && seen.insert(id.clone()));
            if list.len() != before {
                repaired.push(format!("repaired order list {label}"));
            }
        };
        let mut inbox = std::mem::take(&mut self.inbox_order);
        dedupe(&mut inbox, &mut seen, "inbox");
        self.inbox_order = inbox;
        let project_ids: Vec<ProjectId> = self.projects.keys().cloned().collect();
        for project_id in project_ids {
            let mut list = self
                .projects
                .get(&project_id)
                .map(|project| project.task_order.clone())
                .unwrap_or_default();
            dedupe(&mut list, &mut seen, &project_id.to_string());
            if let Some(project) = self.projects.get_mut(&project_id) {
                project.task_order = list;
            }
        }
        let task_ids: Vec<TaskId> = self.tasks.keys().cloned().collect();
        for task_id in task_ids {
            let mut list = self
                .tasks
                .get(&task_id)
                .map(|task| task.child_order.clone())
                .unwrap_or_default();
            dedupe(&mut list, &mut seen, &task_id.to_string());
            if let Some(task) = self.tasks.get_mut(&task_id) {
                task.child_order = list;
            }
        }
        let mut reattach: Vec<(TaskId, Option<TaskId>, Option<ProjectId>)> = Vec::new();
        for task_id in &known_tasks {
            if seen.contains(task_id) {
                continue;
            }
            if let Some(task) = self.tasks.get(task_id) {
                let parent = task
                    .parent
                    .clone()
                    .filter(|parent| known_tasks.contains(parent));
                let project = task
                    .project
                    .clone()
                    .filter(|project| known_projects.contains(project));
                reattach.push((task_id.clone(), parent, project));
            }
        }
        for (task_id, parent, project) in reattach {
            if let Some(parent) = parent {
                if let Some(parent_task) = self.tasks.get_mut(&parent) {
                    if !parent_task.child_order.contains(&task_id) {
                        parent_task.child_order.push(task_id.clone());
                    }
                }
                repaired.push(format!("re-attached task {task_id} under its parent"));
            } else if let Some(project) = project {
                if let Some(project) = self.projects.get_mut(&project) {
                    if !project.task_order.contains(&task_id) {
                        project.task_order.push(task_id.clone());
                    }
                }
                repaired.push(format!("re-added task {task_id} to its project"));
            } else {
                self.inbox_order.push(task_id.clone());
                repaired.push(format!("re-added orphaned inbox task {task_id}"));
            }
        }

        for container_list_owner in ["root"] {
            let _ = container_list_owner;
        }
        let mut seen_containers: HashSet<ContainerId> = HashSet::new();
        let mut root = std::mem::take(&mut self.root);
        root.retain(|container| {
            let known = match container {
                ContainerId::Folder(id) => known_folders.contains(id),
                ContainerId::Project(id) => known_projects.contains(id),
            };
            known && seen_containers.insert(container.clone())
        });
        self.root = root;

        for project in self.projects.values_mut() {
            if !(1..=365).contains(&project.review_interval_days) {
                project.review_interval_days = project.review_interval_days.clamp(1, 365);
                repaired.push(format!(
                    "clamped review interval on project {}",
                    project.id
                ));
            }
        }
        if !(1..=365).contains(&self.settings.default_review_days) {
            self.settings.default_review_days = self.settings.default_review_days.clamp(1, 365);
            repaired.push("clamped default review days".to_string());
        }
        for (label, value) in [
            ("show completed days", &mut self.settings.show_completed_days),
            ("changed days", &mut self.settings.changed_days),
            ("due soon days", &mut self.settings.due_soon_days),
            ("trash retention days", &mut self.settings.trash_retention_days),
        ] {
            if *value > 3650 {
                *value = 3650;
                repaired.push(format!("clamped settings {label}"));
            }
        }
        let mut root_folders: Vec<FolderId> = Vec::new();
        for folder in self.folders.values_mut() {
            let folder_id = folder.id.clone();
            let before = folder.child_order.len();
            folder.child_order.retain(|container| {
                let known = match container {
                    ContainerId::Folder(id) => {
                        known_folders.contains(id)
                            && id != &folder_id
                            && seen_containers.insert(container.clone())
                    }
                    ContainerId::Project(id) => {
                        known_projects.contains(id) && seen_containers.insert(container.clone())
                    }
                };
                known
            });
            if folder.child_order.len() != before {
                repaired.push(format!("deduplicated child order on folder {}", folder.id));
            }
            if let Some(parent) = &folder.parent {
                if !known_folders.contains(parent) {
                    folder.parent = None;
                    root_folders.push(folder.id.clone());
                    repaired.push(format!("moved folder {} to root", folder.id));
                }
            }
        }
        for id in root_folders {
            let container = ContainerId::Folder(id.clone());
            for folder in self.folders.values_mut() {
                folder.child_order.retain(|child| child != &container);
            }
            if !self.root.contains(&container) {
                self.root.push(container);
            }
        }
        for perspective in self.perspectives.values_mut() {
            if perspective.filter.depth() > 64 {
                perspective.filter = crate::model::FilterNode::All(Vec::new());
                repaired.push(format!("reset over-deep filter on perspective {}", perspective.id));
            }
        }
        for project in self.projects.values_mut() {
            if let Some(folder) = &project.folder {
                if !known_folders.contains(folder) {
                    project.folder = None;
                    repaired.push(format!("moved project {} to root", project.id));
                }
            }
        }

        // Re-index the container tree from the declared parent/folder links.
        // This removes duplicates and puts every project/folder in exactly
        // one correct order list.
        let folder_parents: BTreeMap<FolderId, Option<FolderId>> = self
            .folders
            .iter()
            .map(|(id, folder)| (id.clone(), folder.parent.clone()))
            .collect();
        let project_folders: BTreeMap<ProjectId, Option<FolderId>> = self
            .projects
            .iter()
            .map(|(id, project)| (id.clone(), project.folder.clone()))
            .collect();
        let mut ordered_containers: HashSet<ContainerId> = HashSet::new();
        let mut root = std::mem::take(&mut self.root);
        root.retain(|container| {
            let correct = match container {
                ContainerId::Folder(id) => self
                    .folders
                    .get(id)
                    .is_some_and(|folder| folder.parent.is_none()),
                ContainerId::Project(id) => self
                    .projects
                    .get(id)
                    .is_some_and(|project| project.folder.is_none()),
            };
            correct && ordered_containers.insert(container.clone())
        });
        self.root = root;
        for folder in self.folders.values_mut() {
            let folder_id = folder.id.clone();
            folder.child_order.retain(|container| {
                let correct = match container {
                    ContainerId::Folder(id) => {
                        folder_parents.get(id).and_then(|parent| parent.as_ref())
                            == Some(&folder_id)
                    }
                    ContainerId::Project(id) => {
                        project_folders.get(id).and_then(|folder| folder.as_ref())
                            == Some(&folder_id)
                    }
                };
                correct && ordered_containers.insert(container.clone())
            });
        }
        let project_ids: Vec<ProjectId> = self.projects.keys().cloned().collect();
        for id in project_ids {
            let container = ContainerId::Project(id.clone());
            if ordered_containers.contains(&container) {
                continue;
            }
            if let Some(folder_id) = project_folders.get(&id).cloned().flatten()
                && let Some(folder) = self.folders.get_mut(&folder_id)
            {
                folder.child_order.push(container.clone());
                ordered_containers.insert(container);
                repaired.push(format!("re-added project {id} to its folder"));
                continue;
            }
            if let Some(project) = self.projects.get_mut(&id) {
                project.folder = None;
            }
            self.root.push(container.clone());
            ordered_containers.insert(container);
            repaired.push(format!("re-added project {id} to root"));
        }
        let folder_ids: Vec<FolderId> = self.folders.keys().cloned().collect();
        for id in folder_ids {
            let container = ContainerId::Folder(id.clone());
            if ordered_containers.contains(&container) {
                continue;
            }
            if let Some(parent_id) = folder_parents.get(&id).cloned().flatten()
                && let Some(parent) = self.folders.get_mut(&parent_id)
            {
                parent.child_order.push(container.clone());
                ordered_containers.insert(container);
                repaired.push(format!("re-added folder {id} under its parent"));
                continue;
            }
            if let Some(folder) = self.folders.get_mut(&id) {
                folder.parent = None;
            }
            self.root.push(container.clone());
            ordered_containers.insert(container);
            repaired.push(format!("re-added folder {id} to root"));
        }

        let mut root_tags: Vec<TagId> = Vec::new();
        for tag in self.tags.values_mut() {
            if let Some(parent) = &tag.parent {
                if !known_tags.contains(parent) {
                    tag.parent = None;
                    root_tags.push(tag.id.clone());
                    repaired.push(format!("moved tag {} to root", tag.id));
                }
            }
        }
        for id in root_tags {
            for tag in self.tags.values_mut() {
                tag.child_order.retain(|child| child != &id);
            }
            if !self.tag_roots.contains(&id) {
                self.tag_roots.push(id);
            }
        }
        let tag_parents: BTreeMap<TagId, Option<TagId>> = self
            .tags
            .iter()
            .map(|(id, tag)| (id.clone(), tag.parent.clone()))
            .collect();
        let mut ordered_tags: HashSet<TagId> = HashSet::new();
        let mut roots = std::mem::take(&mut self.tag_roots);
        roots.retain(|id| {
            self.tags
                .get(id)
                .is_some_and(|tag| tag.parent.is_none())
                && ordered_tags.insert(id.clone())
        });
        self.tag_roots = roots;
        for tag in self.tags.values_mut() {
            let tag_id = tag.id.clone();
            tag.child_order.retain(|child| {
                tag_parents.get(child).and_then(|tag| tag.as_ref()) == Some(&tag_id)
                    && ordered_tags.insert(child.clone())
            });
        }
        let tag_ids: Vec<TagId> = self.tags.keys().cloned().collect();
        for id in tag_ids {
            if ordered_tags.contains(&id) {
                continue;
            }
            if let Some(parent_id) = tag_parents.get(&id).cloned().flatten()
                && let Some(parent) = self.tags.get_mut(&parent_id)
            {
                parent.child_order.push(id.clone());
                ordered_tags.insert(id.clone());
                repaired.push(format!("re-added tag {id} under its parent"));
                continue;
            }
            if let Some(tag) = self.tags.get_mut(&id) {
                tag.parent = None;
            }
            self.tag_roots.push(id.clone());
            ordered_tags.insert(id.clone());
            repaired.push(format!("re-added tag {id} to root"));
        }

        // Routines carry invariants validate() enforces (checks range,
        // weekday mask, sane check buckets, ordered bounds). Clamp them
        // back into range here so a damaged routine repairs instead of
        // failing the library open.
        for routine in self.routines.values_mut() {
            if routine.title.trim().is_empty() {
                routine.title = "Untitled routine".to_string();
                repaired.push(format!("named an untitled routine {}", routine.id));
            }
            if !(1..=MAX_CHECKS_PER_DAY).contains(&routine.checks_per_day) {
                routine.checks_per_day = routine.checks_per_day.clamp(1, MAX_CHECKS_PER_DAY);
                repaired.push(format!(
                    "clamped checks per day on routine {}",
                    routine.id
                ));
            }
            if routine.weekdays & EVERY_DAY == 0 {
                routine.weekdays = EVERY_DAY;
                repaired.push(format!("restored weekdays on routine {}", routine.id));
            }
            if let (Some(start), Some(end)) = (routine.start_date, routine.end_date)
                && end < start
            {
                routine.end_date = None;
                repaired.push(format!("cleared inverted end date on routine {}", routine.id));
            }
            let mut dropped_buckets: Vec<String> = Vec::new();
            routine.checks.retain(|day, stamps| {
                if parse_date_key(day).is_none() {
                    dropped_buckets.push(day.clone());
                    return false;
                }
                if stamps.len() > MAX_CHECKS_PER_DAY as usize {
                    stamps.truncate(MAX_CHECKS_PER_DAY as usize);
                    repaired.push(format!(
                        "trimmed excess checks on routine {} for {day}",
                        routine.id
                    ));
                }
                true
            });
            for day in dropped_buckets {
                repaired.push(format!(
                    "dropped checks on invalid date {day} for routine {}",
                    routine.id
                ));
            }
        }

        // Same for the pomodoro: clamp its config back to defaults and make
        // the state self-consistent, so validate() passes after a repair.
        {
            let config = &mut self.settings.pomodoro;
            for (label, value, fallback) in [
                ("focus", &mut config.focus_min, 25),
                ("short break", &mut config.short_break_min, 5),
                ("long break", &mut config.long_break_min, 15),
            ] {
                if !(1..=crate::model::pomodoro::MAX_PHASE_MINUTES).contains(value) {
                    *value = fallback;
                    repaired.push(format!("reset pomodoro {label} minutes to {fallback}"));
                }
            }
            if !(1..=crate::model::pomodoro::MAX_CYCLES_BEFORE_LONG_BREAK)
                .contains(&config.cycles_before_long_break)
            {
                config.cycles_before_long_break = 4;
                repaired.push("reset pomodoro cycles before long break to 4".to_string());
            }
        }
        if self.pomodoro.cycle == 0 {
            self.pomodoro.cycle = 1;
            repaired.push("reset pomodoro cycle to 1".to_string());
        }
        match self.pomodoro.status {
            PomodoroStatus::Running if self.pomodoro.ends_at.is_none() => {
                self.pomodoro.status = PomodoroStatus::Idle;
                self.pomodoro.remaining_secs =
                    self.settings.pomodoro.duration_secs(self.pomodoro.phase);
                repaired.push("stopped a running pomodoro with no end time".to_string());
            }
            status if status != PomodoroStatus::Running && self.pomodoro.ends_at.is_some() => {
                self.pomodoro.ends_at = None;
                repaired.push("cleared a stale pomodoro end time".to_string());
            }
            _ => {}
        }

        // The pomodoro link must not dangle into a repair (or a validate
        // right after one) when its task is gone.
        if let Some(task_id) = &self.pomodoro.task_id
            && !self.tasks.contains_key(task_id)
        {
            self.pomodoro.task_id = None;
            repaired.push("unlinked pomodoro from its missing task".to_string());
        }

        self.touch();
        repaired
    }

    /// Convenience for tests and sample data.
    pub fn add_task_to_inbox(&mut self, mut task: Task) -> TaskId {
        let id = task.id.clone();
        task.project = None;
        task.parent = None;
        self.inbox_order.push(id.clone());
        self.tasks.insert(id.clone(), task);
        self.touch();
        id
    }

    pub fn add_project(&mut self, mut project: Project) -> ProjectId {
        let id = project.id.clone();
        project.folder = None;
        self.projects.insert(id.clone(), project);
        self.root.push(ContainerId::Project(id.clone()));
        self.touch();
        id
    }

    pub fn add_folder(&mut self, mut folder: Folder) -> FolderId {
        let id = folder.id.clone();
        folder.parent = None;
        self.folders.insert(id.clone(), folder);
        self.root.push(ContainerId::Folder(id.clone()));
        self.touch();
        id
    }

    pub fn set_task_due(&mut self, id: &TaskId, due: Option<Stamp>) -> Result<()> {
        self.task_mut(id)?.due = due;
        self.touch();
        Ok(())
    }

    pub fn project_status(&self, id: &ProjectId) -> Option<ProjectStatus> {
        self.projects.get(id).map(|project| project.status)
    }

    pub fn tag_status(&self, id: &TagId) -> Option<TagStatus> {
        self.tags.get(id).map(|tag| tag.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_db_is_valid() {
        Db::new().validate().unwrap();
    }

    #[test]
    fn project_counts_match_outline_semantics() {
        let mut db = Db::new();
        let project = db.ensure_project_path("Work").unwrap();
        // root (completed) -> child (open, pruned from the open count)
        // root2 (open) -> child2 (completed)
        let root = db.add_task_to_inbox(Task::new("root"));
        let child = db.add_task_to_inbox(Task::new("child"));
        let root2 = db.add_task_to_inbox(Task::new("root2"));
        let child2 = db.add_task_to_inbox(Task::new("child2"));
        {
            let task = db.tasks.get_mut(&root).unwrap();
            task.project = Some(project.clone());
            task.completed = true;
            task.completed_at = Some(now());
            task.child_order.push(child.clone());
        }
        {
            let task = db.tasks.get_mut(&child).unwrap();
            task.project = Some(project.clone());
            task.parent = Some(root.clone());
        }
        {
            let task = db.tasks.get_mut(&root2).unwrap();
            task.project = Some(project.clone());
            task.child_order.push(child2.clone());
        }
        {
            let task = db.tasks.get_mut(&child2).unwrap();
            task.project = Some(project.clone());
            task.parent = Some(root2.clone());
            task.completed = true;
            task.completed_at = Some(now());
        }
        db.projects
            .get_mut(&project)
            .unwrap()
            .task_order
            .extend([root, root2]);
        // add_task_to_inbox filed them in the inbox too; project tasks live
        // in exactly one order list.
        db.inbox_order.clear();

        let counts = db.project_task_counts()[&project];
        assert_eq!(counts.total, 4);
        assert_eq!(counts.done, 2);
        assert_eq!(counts.open, 1, "only root2 is open and reachable");
        assert_eq!(db.project_progress(&project), (counts.done, counts.total));
        assert_eq!(db.project_open_count(&project), counts.open);
        db.validate().unwrap();
    }

    #[test]
    fn tag_usage_counts_match_per_tag_counts() {
        let mut db = Db::new();
        let sub = db.ensure_tag_path("area/sub", true).unwrap();
        let parent = db.find_tag_path("area").unwrap();
        let t1 = db.add_task_to_inbox(Task::new("one"));
        let t2 = db.add_task_to_inbox(Task::new("two"));
        let t3 = db.add_task_to_inbox(Task::new("three done"));
        db.tasks.get_mut(&t1).unwrap().tags.insert(sub.clone());
        {
            let tags = &mut db.tasks.get_mut(&t2).unwrap().tags;
            tags.insert(parent.clone());
            tags.insert(sub.clone());
        }
        {
            let task = db.tasks.get_mut(&t3).unwrap();
            task.tags.insert(parent.clone());
            task.completed = true;
            task.completed_at = Some(now());
        }

        let counts = db.tag_usage_counts();
        for tag in [&parent, &sub] {
            assert_eq!(
                counts.get(tag).copied().unwrap_or(0),
                db.tag_usage_count(tag, true),
                "tag {tag}"
            );
        }
        // t1 counts toward the parent via its descendant tag; t2 counts
        // once there despite carrying both tags; t3 is completed.
        assert_eq!(counts[&parent], 2);
        assert_eq!(counts[&sub], 2);
        db.validate().unwrap();
    }

    #[test]
    fn adding_tasks_keeps_invariants() {
        let mut db = Db::new();
        let a = db.add_task_to_inbox(Task::new("one"));
        let b = db.add_task_to_inbox(Task::new("two"));
        db.validate().unwrap();
        assert_eq!(db.inbox_order, vec![a, b]);
    }

    #[test]
    fn project_paths_are_created() {
        let mut db = Db::new();
        let project = db.ensure_project_path("Work/Website").unwrap();
        assert_eq!(db.project_path(&project), "Work / Website");
        assert_eq!(
            db.find_project_by_path("Work/Website"),
            Some(project.clone())
        );
        db.validate().unwrap();
    }

    #[test]
    fn project_outline_can_keep_completed_subtasks_only() {
        let mut db = Db::new();
        let project = db.ensure_project_path("Work").unwrap();
        let root = db.add_task_to_inbox(Task::new("root"));
        let child = db.add_task_to_inbox(Task::new("child"));
        {
            let task = db.tasks.get_mut(&root).unwrap();
            task.project = Some(project.clone());
            task.child_order.push(child.clone());
        }
        db.projects
            .get_mut(&project)
            .unwrap()
            .task_order
            .push(root.clone());
        {
            let task = db.tasks.get_mut(&child).unwrap();
            task.parent = Some(root.clone());
            task.project = Some(project.clone());
            task.completed = true;
        }

        // The default outline hides the finished subtask.
        assert_eq!(db.project_outline(&project, false).len(), 1);

        // Keeping completed subtasks shows it, under its root.
        let rows = db.project_outline_with(&project, false, true);
        assert_eq!(
            rows.iter()
                .map(|row| (row.task.clone(), row.depth))
                .collect::<Vec<_>>(),
            vec![(root.clone(), 0), (child, 1)]
        );

        // A finished root task still follows the view filter.
        db.tasks.get_mut(&root).unwrap().completed = true;
        assert!(db.project_outline_with(&project, false, true).is_empty());
    }

    #[test]
    fn tag_paths_are_hierarchical() {
        let mut db = Db::new();
        let child = db.ensure_tag_path("Errands/Phone", true).unwrap();
        assert_eq!(db.tag_path(&child), "Errands / Phone");
        assert_eq!(db.ensure_tag_path("errands/phone", false).unwrap(), child);
        db.validate().unwrap();
    }
}
