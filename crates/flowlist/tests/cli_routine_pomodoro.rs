//! The `routine` and `pomodoro` commands end to end through the binary:
//! creation, checks per day, config, the timer lifecycle and undo.

use std::path::Path;
use std::process::{Command, Output};

use flowlist_core::paths::DataPaths;
use serde_json::Value;
use tempfile::TempDir;

fn library() -> (TempDir, DataPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = DataPaths::new(dir.path().join("library"));
    std::fs::create_dir_all(&paths.root).unwrap();
    (dir, paths)
}

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_flowlist"))
        .arg("--data-dir")
        .arg(root)
        .args(args)
        .output()
        .expect("run the flowlist binary")
}

fn run_json(root: &Path, args: &[&str]) -> Value {
    let output = run(root, args);
    assert!(
        output.status.success(),
        "args {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "args {args:?} did not print JSON: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn add_task(root: &Path, title: &str) -> String {
    run(root, &["add", title]);
    let list = run_json(root, &["list", "--json"]);
    list["groups"][0]["tasks"][0]["short_id"]
        .as_str()
        .expect("seeded task short id")
        .to_string()
}

#[test]
fn routine_checks_accumulate_to_completion_and_undo() {
    let (_dir, paths) = library();
    let created = run_json(
        &paths.root,
        &["routine", "add", "Brush teeth", "--times", "3", "--json"],
    );
    assert_eq!(created["title"], "Brush teeth");
    assert_eq!(created["checks_per_day"], 3);
    assert_eq!(created["done_today"], 0);
    let id = created["short_id"].as_str().unwrap().to_string();

    for done in 1..=3 {
        let after = run_json(&paths.root, &["routine", "check", &id, "--json"]);
        assert_eq!(after["done_today"], done);
        assert_eq!(after["complete_today"], done == 3);
    }
    // One more check on a completed day changes nothing.
    let after = run_json(&paths.root, &["routine", "check", &id, "--json"]);
    assert_eq!(after["done_today"], 3);

    let listed = run_json(&paths.root, &["routine", "list", "--today", "--json"]);
    let routines = listed["routines"].as_array().unwrap();
    assert_eq!(routines.len(), 1);
    assert_eq!(routines[0]["remaining_today"], 0);
    assert_eq!(routines[0]["streak"], 1);

    // Uncheck and direct set reach the dots the GUI paints.
    let after = run_json(&paths.root, &["routine", "uncheck", &id, "--json"]);
    assert_eq!(after["done_today"], 2);
    let after = run_json(&paths.root, &["routine", "set", &id, "1", "--json"]);
    assert_eq!(after["done_today"], 1);
    assert_eq!(after["remaining_today"], 2);

    // Every check is one undoable command in the shared history.
    run(&paths.root, &["undo"]);
    let listed = run_json(&paths.root, &["routine", "list", "--json"]);
    assert_eq!(listed["routines"][0]["done_today"], 2);
}

#[test]
fn routine_validation_rejects_bad_counts_and_days() {
    let (_dir, paths) = library();
    let zero_times = run(&paths.root, &["routine", "add", "Nope", "--times", "0"]);
    assert!(!zero_times.status.success());

    let too_many = run(&paths.root, &["routine", "add", "Nope", "--times", "99"]);
    assert!(!too_many.status.success());

    let bad_day = run(
        &paths.root,
        &["routine", "add", "Nope", "--days", "funday"],
    );
    assert!(!bad_day.status.success());

    // Pause excludes the routine from today; resume brings it back.
    let created = run_json(&paths.root, &["routine", "add", "Shower", "--times", "2", "--json"]);
    let id = created["short_id"].as_str().unwrap().to_string();
    let paused = run_json(
        &paths.root,
        &["routine", "edit", &id, "--pause", "--json"],
    );
    assert_eq!(paused["active"], false);
    let today = run_json(&paths.root, &["routine", "list", "--today", "--json"]);
    assert_eq!(today["routines"].as_array().unwrap().len(), 0);
    let resumed = run_json(
        &paths.root,
        &["routine", "edit", &id, "--resume", "--json"],
    );
    assert_eq!(resumed["active"], true);

    let deleted = run_json(&paths.root, &["routine", "delete", &id, "--json"]);
    assert_eq!(deleted["short_id"], id.as_str());
    let listed = run_json(&paths.root, &["routine", "list", "--json"]);
    assert_eq!(listed["routines"].as_array().unwrap().len(), 0);
}

#[test]
fn pomodoro_lifecycle_links_a_task_and_resets_cleanly() {
    let (_dir, paths) = library();
    let task = add_task(&paths.root, "Deep work");

    let configured = run_json(
        &paths.root,
        &[
            "pomodoro", "config", "--focus", "25", "--short", "5", "--long", "15", "--cycles",
            "2", "--json",
        ],
    );
    assert_eq!(configured["config"]["focus_min"], 25);
    assert_eq!(configured["config"]["cycles_before_long_break"], 2);
    assert_eq!(configured["remaining"], "25:00");

    let started = run_json(&paths.root, &["pomodoro", "start", "--task", &task, "--json"]);
    assert_eq!(started["status"], "running");
    assert_eq!(started["phase"], "focus");
    assert_eq!(started["task_title"], "Deep work");
    let remaining: u64 = started["remaining_secs"].as_u64().unwrap();
    assert!((24 * 60..=25 * 60).contains(&remaining), "remaining {remaining}");

    let paused = run_json(&paths.root, &["pomodoro", "pause", "--json"]);
    assert_eq!(paused["status"], "paused");

    let resumed = run_json(&paths.root, &["pomodoro", "resume", "--json"]);
    assert_eq!(resumed["status"], "running");

    let skipped = run_json(&paths.root, &["pomodoro", "skip", "--json"]);
    assert_eq!(skipped["phase"], "short_break");
    assert_eq!(skipped["status"], "finished");
    assert_eq!(skipped["completed_focus_sessions"], 0);
    assert_eq!(skipped["remaining"], "05:00");

    // Unlinking keeps the timer and the armed break.
    let unlinked = run_json(&paths.root, &["pomodoro", "unlink", "--json"]);
    assert!(unlinked["task_id"].is_null());
    assert_eq!(unlinked["phase"], "short_break");

    let reset = run_json(&paths.root, &["pomodoro", "reset", "--all", "--json"]);
    assert_eq!(reset["phase"], "focus");
    assert_eq!(reset["status"], "idle");
    assert_eq!(reset["cycle"], 1);
    assert_eq!(reset["remaining"], "25:00");

    let bad = run(&paths.root, &["pomodoro", "config", "--focus", "0"]);
    assert!(!bad.status.success(), "a zero focus length must be refused");
}
