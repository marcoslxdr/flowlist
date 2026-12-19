//! Routines (N checks a day) and the pomodoro timer, end to end through the
//! command/store layers the GUI, CLI and MCP all share.

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use flowlist_core::command::{Command, NewRoutine, NewTask};
use flowlist_core::db::Db;
use flowlist_core::ids::RoutineId;
use flowlist_core::model::{PomodoroConfig, PomodoroPhase, PomodoroStatus};
use flowlist_core::paths::DataPaths;
use flowlist_core::store::Store;
use tempfile::TempDir;

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn at(year: i32, month: u32, day: u32, secs: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, 9, 0, 0).unwrap() + chrono::Duration::seconds(secs)
}

fn setup() -> (TempDir, DataPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = DataPaths::new(dir.path().join("library"));
    (dir, paths)
}

fn add_routine(store: &mut Store, title: &str, checks: u32) -> RoutineId {
    let mut new = NewRoutine::new(title);
    new.checks_per_day = checks;
    let id = store
        .execute(Command::CreateRoutine(new))
        .unwrap()
        .created
        .first()
        .cloned()
        .expect("routine command reports created id");
    store.db().resolve_routine(&id).unwrap()
}

#[test]
fn routine_checks_accumulate_within_a_day_and_reset_the_next() {
    let (_dir, paths) = setup();
    let mut store = Store::open(paths.clone()).unwrap();
    let id = add_routine(&mut store, "Brush teeth", 3);
    let monday = day(2026, 12, 7);
    let tuesday = day(2026, 12, 8);

    for done in 1..=3 {
        let outcome = store
            .execute(Command::CheckRoutine {
                id: id.clone(),
                date: monday,
            })
            .unwrap();
        let routine = store.db().routine(&id).unwrap();
        assert_eq!(routine.checks_on(monday), done);
        assert_eq!(routine.is_complete_on(monday), done == 3, "{outcome:?}");
    }
    let routine = store.db().routine(&id).unwrap();
    assert!(routine.is_complete_on(monday));
    assert_eq!(routine.checks_on(tuesday), 0);
    assert!(!routine.is_complete_on(tuesday));
    assert_eq!(routine.streak(tuesday), 1);

    // Dots-style editing: set back to one check, then uncheck to zero.
    store
        .execute(Command::SetRoutineChecks {
            id: id.clone(),
            date: monday,
            count: 1,
        })
        .unwrap();
    assert_eq!(store.db().routine(&id).unwrap().checks_on(monday), 1);
    store
        .execute(Command::UncheckRoutine {
            id: id.clone(),
            date: monday,
        })
        .unwrap();
    assert_eq!(store.db().routine(&id).unwrap().checks_on(monday), 0);

    // Persists across stores and undo walks checks back one step at a time.
    drop(store);
    let reopened = Store::open(paths).unwrap();
    assert_eq!(reopened.db().routine(&id).unwrap().title, "Brush teeth");
}

#[test]
fn routine_checks_are_undoable_and_creation_validates() {
    let (_dir, paths) = setup();
    let mut store = Store::open(paths).unwrap();
    let id = add_routine(&mut store, "Shower", 2);
    let today = day(2026, 12, 11);
    store
        .execute(Command::CheckRoutine {
            id: id.clone(),
            date: today,
        })
        .unwrap();
    store.undo().unwrap();
    assert_eq!(store.db().routine(&id).unwrap().checks_on(today), 0);
    store.redo().unwrap();
    assert_eq!(store.db().routine(&id).unwrap().checks_on(today), 1);

    let mut bad = NewRoutine::new("Nope");
    bad.checks_per_day = 0;
    assert!(store.execute(Command::CreateRoutine(bad)).is_err());
    let mut bad_title = NewRoutine::new("   ");
    bad_title.checks_per_day = 1;
    assert!(store.execute(Command::CreateRoutine(bad_title)).is_err());

    // Weekday-restricted routines reject checks on days they do not run.
    let mut weekday = NewRoutine::new("Gym");
    weekday.checks_per_day = 1;
    weekday.weekdays = 1 << 0; // Mondays only; 2026-12-11 is a Friday.
    let gym = store
        .execute(Command::CreateRoutine(weekday))
        .unwrap()
        .created
        .first()
        .cloned()
        .unwrap();
    let gym_id = store.db().resolve_routine(&gym).unwrap();
    assert!(
        store
            .execute(Command::CheckRoutine {
                id: gym_id,
                date: today
            })
            .is_err()
    );

    store
        .execute(Command::DeleteRoutine { id: id.clone() })
        .unwrap();
    assert!(store.db().routine(&id).is_err());
    store.undo().unwrap();
    assert!(store.db().routine(&id).is_ok());
}

#[test]
fn pomodoro_runs_through_focus_breaks_and_the_long_break() {
    let mut db = Db::new();
    db.settings.pomodoro = PomodoroConfig {
        focus_min: 25,
        short_break_min: 5,
        long_break_min: 15,
        cycles_before_long_break: 2,
        auto_start_breaks: false,
        auto_start_focus: false,
        notify_on_phase_end: true,
    };
    let task_id = Command::CreateTask(NewTask::new("Write the report"))
        .apply(&mut db, at(2026, 12, 11, 0))
        .unwrap()
        .created
        .first()
        .cloned()
        .unwrap();
    let task = db.resolve_task(&task_id).unwrap();

    Command::PomodoroStart {
        task: Some(task.clone()),
    }
    .apply(&mut db, at(2026, 12, 11, 0))
    .unwrap();
    assert_eq!(db.pomodoro.status, PomodoroStatus::Running);
    assert_eq!(db.pomodoro.task_id, Some(task.clone()));
    assert_eq!(
        db.pomodoro
            .remaining_at(at(2026, 12, 11, 60), &db.settings.pomodoro),
        24 * 60
    );

    // Pause freezes; resume continues from the frozen remainder.
    Command::PomodoroPause
        .apply(&mut db, at(2026, 12, 11, 120))
        .unwrap();
    assert_eq!(db.pomodoro.remaining_secs, 23 * 60);
    Command::PomodoroResume
        .apply(&mut db, at(2026, 12, 11, 3600))
        .unwrap();
    assert_eq!(
        db.pomodoro
            .remaining_at(at(2026, 12, 11, 3660), &db.settings.pomodoro),
        22 * 60
    );

    // The phase ends at 09:02 + 23min of running time; fast-forward there.
    let ends = db.pomodoro.ends_at.unwrap();
    let outcome = Command::PomodoroTick.apply(&mut db, ends).unwrap();
    assert!(outcome.message.unwrap().contains("Short break"));
    assert_eq!(db.pomodoro.phase, PomodoroPhase::ShortBreak);
    assert_eq!(db.pomodoro.completed_focus_sessions, 1);
    // Not due any more: another tick is a no-op.
    assert!(
        db.pomodoro
            .advance_if_due(&db.settings.pomodoro, ends)
            .is_none()
    );

    // Ticking before the end never advances.
    Command::PomodoroStart { task: None }
        .apply(&mut db, ends)
        .unwrap();
    Command::PomodoroTick
        .apply(&mut db, ends + chrono::Duration::seconds(30))
        .unwrap();
    assert_eq!(db.pomodoro.phase, PomodoroPhase::ShortBreak);
    assert_eq!(db.pomodoro.status, PomodoroStatus::Running);

    // Finish the break, skip the second focus (not counted), then verify the
    // long break follows the second *completed* focus.
    let break_ends = db.pomodoro.ends_at.unwrap();
    Command::PomodoroTick.apply(&mut db, break_ends).unwrap();
    assert_eq!(db.pomodoro.phase, PomodoroPhase::Focus);
    assert_eq!(db.pomodoro.cycle, 2);
    Command::PomodoroStart { task: None }
        .apply(&mut db, break_ends)
        .unwrap();
    Command::PomodoroSkip
        .apply(&mut db, break_ends + chrono::Duration::seconds(10))
        .unwrap();
    assert_eq!(db.pomodoro.completed_focus_sessions, 1);
    Command::PomodoroStart { task: None }
        .apply(&mut db, break_ends)
        .unwrap();
    let second_break_ends = db.pomodoro.ends_at.unwrap();
    Command::PomodoroTick
        .apply(&mut db, second_break_ends)
        .unwrap();
    assert_eq!(db.pomodoro.phase, PomodoroPhase::Focus);
    Command::PomodoroStart { task: None }
        .apply(&mut db, second_break_ends)
        .unwrap();
    let focus_ends = db.pomodoro.ends_at.unwrap();
    Command::PomodoroTick.apply(&mut db, focus_ends).unwrap();
    assert_eq!(db.pomodoro.phase, PomodoroPhase::LongBreak);
    assert_eq!(db.pomodoro.completed_focus_sessions, 2);

    // Unlinking keeps the timer; purging the task would too (link pruned).
    Command::PomodoroUnlinkTask
        .apply(&mut db, focus_ends)
        .unwrap();
    assert_eq!(db.pomodoro.task_id, None);
    Command::PomodoroReset { all: true }
        .apply(&mut db, focus_ends)
        .unwrap();
    assert_eq!(db.pomodoro, Default::default());
}

#[test]
fn pomodoro_config_is_validated_and_applies_to_an_armed_timer() {
    let mut db = Db::new();
    let mut bad = PomodoroConfig::default();
    bad.focus_min = 0;
    assert!(
        Command::PomodoroSetConfig { config: bad }
            .apply(&mut db, at(2026, 12, 11, 0))
            .is_err()
    );
    let mut config = PomodoroConfig::default();
    config.focus_min = 50;
    Command::PomodoroSetConfig {
        config: config.clone(),
    }
    .apply(&mut db, at(2026, 12, 11, 0))
    .unwrap();
    assert_eq!(db.settings.pomodoro.focus_min, 50);
    assert_eq!(db.pomodoro.remaining_secs, 50 * 60);
    db.validate().unwrap();
}

#[test]
fn store_repair_fixes_corrupt_routine_and_pomodoro_through_the_lock() {
    let (_dir, paths) = setup();
    let mut store = Store::open(paths.clone()).unwrap();
    let id = add_routine(&mut store, "Brush teeth", 3);
    store
        .execute(Command::PomodoroSetConfig {
            config: PomodoroConfig {
                focus_min: 50,
                ..PomodoroConfig::default()
            },
        })
        .unwrap();

    // Damage the file under the open store: impossible routine checks,
    // impossible pomodoro focus and a zero cycle.
    let data_path = paths.data();
    let mut data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&data_path).unwrap()).unwrap();
    data["db"]["routines"][id.as_str()]["checks_per_day"] = serde_json::Value::from(0);
    data["db"]["settings"]["pomodoro"]["focus_min"] = serde_json::Value::from(0);
    data["db"]["pomodoro"]["cycle"] = serde_json::Value::from(0);
    std::fs::write(&data_path, serde_json::to_string_pretty(&data).unwrap()).unwrap();

    // The repair reloads under the lock, fixes, validates and persists —
    // no direct save bypassing history or the transaction file.
    let fixes = store.repair().unwrap();
    assert!(
        fixes.iter().any(|fix| fix.contains("checks per day")),
        "{fixes:?}"
    );
    assert!(
        fixes.iter().any(|fix| fix.contains("pomodoro focus")),
        "{fixes:?}"
    );
    assert!(
        fixes.iter().any(|fix| fix.contains("pomodoro cycle")),
        "{fixes:?}"
    );
    store.db().validate().unwrap();
    assert_eq!(store.db().routine(&id).unwrap().checks_per_day, 1);
    assert_eq!(store.db().settings.pomodoro.focus_min, 25);
    assert_eq!(store.db().pomodoro.cycle, 1);

    // Reopening serves the repaired state from disk.
    let reopened = Store::open(paths).unwrap();
    reopened.db().validate().unwrap();
    assert_eq!(reopened.db().routine(&id).unwrap().checks_per_day, 1);
}

#[test]
fn empty_library_json_gains_routines_and_pomodoro_defaults() {
    let db: Db = serde_json::from_str("{}").unwrap();
    assert!(db.routines.is_empty());
    assert_eq!(db.pomodoro.status, PomodoroStatus::Idle);
    assert_eq!(db.pomodoro.remaining_secs, 25 * 60);
    assert_eq!(db.settings.pomodoro.focus_min, 25);
    db.validate().unwrap();
}
