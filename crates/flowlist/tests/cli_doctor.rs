//! `doctor` against a library damaged in the routine/pomodoro invariants:
//! opening the library auto-repairs what `Db::repair` knows how to fix
//! (including the routine and pomodoro fields validate() enforces), and
//! the doctor report always describes the state it actually found.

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

#[test]
fn doctor_and_open_repair_routine_and_pomodoro_corruption() {
    let (_dir, paths) = library();
    let created = run_json(
        &paths.root,
        &["routine", "add", "Brush teeth", "--times", "3", "--json"],
    );
    let routine_id = created["id"].as_str().unwrap().to_string();

    // Damage the library on disk in ways validate() rejects: an impossible
    // checks-per-day and an impossible pomodoro focus length.
    let data_path = paths.data();
    let mut data: Value =
        serde_json::from_slice(&std::fs::read(&data_path).unwrap()).unwrap();
    data["db"]["routines"][&routine_id]["checks_per_day"] = Value::from(0);
    data["db"]["settings"]["pomodoro"]["focus_min"] = Value::from(0);
    std::fs::write(&data_path, serde_json::to_string_pretty(&data).unwrap()).unwrap();

    // Opening the library auto-repairs what Db::repair knows, so the doctor
    // reports a valid post-repair state rather than stale pre-repair data.
    let report = run_json(&paths.root, &["doctor", "--json"]);
    assert!(
        report["validation"].is_null(),
        "auto-repaired library must validate in the report: {report}"
    );

    // The repairs landed in the data the next commands read back.
    let listed = run_json(&paths.root, &["routine", "list", "--json"]);
    assert_eq!(
        listed["routines"][0]["checks_per_day"], 1,
        "checks-per-day clamped back into range"
    );
    let pomodoro = run_json(&paths.root, &["pomodoro", "status", "--json"]);
    assert_eq!(pomodoro["config"]["focus_min"], 25, "focus reset to default");

    // With nothing left to fix, doctor --fix is a no-op that still reports
    // the healthy state (and leaves history intact for undo).
    let fixed = run_json(&paths.root, &["doctor", "--fix", "--json"]);
    assert_eq!(fixed["fixes"].as_array().unwrap().len(), 0);
    assert!(fixed["validation"].is_null());
    assert!(fixed["history_entries"].as_u64().unwrap() >= 1);
}
