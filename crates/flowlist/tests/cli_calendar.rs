//! The terminal calendar: markers on the right days, width, weeks and JSON.

use std::path::Path;
use std::process::{Command, Output};

use chrono::{Datelike, Duration, Local, NaiveDate};
use flowlist_core::paths::DataPaths;
use tempfile::TempDir;

fn library() -> (TempDir, DataPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = DataPaths::new(dir.path().join("library"));
    std::fs::create_dir_all(&paths.root).unwrap();
    (dir, paths)
}

fn run(root: &Path, args: &[&str]) -> Output {
    run_columns(root, args, 100)
}

fn run_columns(root: &Path, args: &[&str], columns: usize) -> Output {
    Command::new(env!("CARGO_BIN_EXE_flowlist"))
        .arg("--data-dir")
        .arg(root)
        .env("COLUMNS", columns.to_string())
        .args(args)
        .output()
        .expect("run the flowlist binary")
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn add(root: &Path, title: &str, flags: &[&str]) {
    let mut args = vec!["add", title, "-q"];
    args.extend_from_slice(flags);
    let output = run(root, &args);
    assert!(output.status.success(), "{title}: {output:?}");
}

fn month(date: NaiveDate) -> String {
    format!("{:04}-{:02}", date.year(), date.month())
}

fn cell(date: NaiveDate, glyph: char) -> String {
    format!("{:>2}{}", date.day(), glyph)
}

struct Dates {
    today: NaiveDate,
    past: NaiveDate,
    soon: NaiveDate,
    far: NaiveDate,
    planned: NaiveDate,
}

fn dates() -> Dates {
    let today = Local::now().date_naive();
    // The last day of the previous month: always overdue, and never in the
    // current month (today-10d lands in the current month on days 11-31,
    // which broke the legend assertion below).
    let past = today.with_day(1).unwrap_or(today) - Duration::days(1);
    let soon = today + Duration::days(2);
    let far = today + Duration::days(60);
    let first = far.with_day(1).unwrap();
    let planned = first + Duration::days(4);
    let planned = if planned == far {
        first + Duration::days(5)
    } else {
        planned
    };
    Dates {
        today,
        past,
        soon,
        far,
        planned,
    }
}

fn seed(root: &Path) -> Dates {
    let dates = dates();
    add(root, "Past due", &["--due", &dates.past.to_string()]);
    add(root, "Soon due", &["--due", &dates.soon.to_string()]);
    add(root, "Far due", &["--due", &dates.far.to_string()]);
    add(
        root,
        "Planned far",
        &["--planned", &dates.planned.to_string()],
    );
    dates
}

#[test]
fn markers_land_on_their_dates() {
    let (_dir, paths) = library();
    let dates = seed(&paths.root);

    let past = stdout(&run(
        &paths.root,
        &["calendar", &month(dates.past), "--months", "1", "--color", "never"],
    ));
    assert!(past.contains(&cell(dates.past, '!')), "{past}");
    assert!(past.contains("! overdue"), "legend: {past}");
    assert!(!past.contains("@ today"), "{past}");

    let far = stdout(&run(
        &paths.root,
        &["calendar", &month(dates.far), "--months", "1", "--color", "never"],
    ));
    assert!(far.contains(&cell(dates.far, '*')), "{far}");
    assert!(far.contains(&cell(dates.planned, '.')), "{far}");
    assert!(far.contains("* due") && far.contains(". planned"), "{far}");
    assert!(!far.contains("! overdue"), "{far}");
    assert!(!far.contains("~ due soon"), "{far}");
    assert!(!far.contains("@ today"), "{far}");

    let now = stdout(&run(
        &paths.root,
        &["calendar", "--months", "2", "--color", "never"],
    ));
    assert!(now.contains(&cell(dates.today, '@')), "{now}");
    assert!(now.contains(&cell(dates.soon, '~')), "{now}");
    assert!(now.contains("@ today") && now.contains("~ due soon"), "{now}");
}

#[test]
fn plain_output_is_colourless_and_fits() {
    let (_dir, paths) = library();
    let dates = seed(&paths.root);
    let text = stdout(&run(
        &paths.root,
        &["calendar", &month(dates.far), "--months", "1", "--weeks", "--color", "never"],
    ));
    assert!(!text.contains('\u{1b}'), "{text}");
    for line in text.lines() {
        assert!(line.chars().count() <= 100, "line too wide: {line:?}");
    }
    assert!(text.contains("Mo  Tu  We  Th  Fr  Sa  Su"), "{text}");

    let first = dates.far.with_day(1).unwrap();
    let offset = first.weekday().num_days_from_monday() as i64;
    let row = first - Duration::days(offset);
    let week = row.iso_week().week();
    assert!(
        text.lines().any(|line| line.starts_with(&format!("{week:>2} "))),
        "week {week} in: {text}"
    );
}

#[test]
fn the_week_start_setting_rotates_the_header() {
    let (_dir, paths) = library();
    let dates = dates();
    let month = month(dates.far);
    let monday = stdout(&run(
        &paths.root,
        &["calendar", &month, "--months", "1", "--color", "never"],
    ));
    assert!(monday.contains("Mo  Tu"), "{monday}");

    assert!(run(&paths.root, &["settings", "set", "week_starts_on=6"])
        .status
        .success());
    let sunday = stdout(&run(
        &paths.root,
        &["calendar", &month, "--months", "1", "--color", "never"],
    ));
    assert!(sunday.contains("Su  Mo"), "{sunday}");
}

#[test]
fn months_wrap_instead_of_overflowing() {
    let (_dir, paths) = library();
    let dates = dates();
    let text = stdout(&run_columns(
        &paths.root,
        &["calendar", &month(dates.far), "--months", "4", "--color", "never"],
        60,
    ));
    let start = dates.far.with_day(1).unwrap();
    for index in 0..4 {
        let date = start + chrono::Months::new(index);
        let title = format!("{} {}", date.format("%B"), date.year());
        assert!(text.contains(&title), "{title} missing from:\n{text}");
    }
    for line in text.lines() {
        assert!(line.chars().count() <= 60, "line too wide: {line:?}");
    }
}

#[test]
fn json_carries_the_counts_and_markers() {
    let (_dir, paths) = library();
    let dates = seed(&paths.root);
    let value: serde_json::Value = serde_json::from_slice(
        &run(
            &paths.root,
            &["calendar", &month(dates.far), "--months", "1", "--json"],
        )
        .stdout,
    )
    .expect("calendar json");

    let day = |date: NaiveDate| {
        value["days"]
            .as_array()
            .unwrap()
            .iter()
            .find(|day| day["date"] == date.to_string())
            .unwrap_or_else(|| panic!("{date} missing"))
            .clone()
    };
    let due = day(dates.far);
    assert_eq!(due["due"], 1);
    assert_eq!(due["marker"], "due");
    assert_eq!(due["today"], false);
    let planned = day(dates.planned);
    assert_eq!(planned["planned"], 1);
    assert_eq!(planned["marker"], "planned");

    let now: serde_json::Value = serde_json::from_slice(
        &run(&paths.root, &["calendar", "--months", "1", "--json"]).stdout,
    )
    .unwrap();
    let today = now["days"]
        .as_array()
        .unwrap()
        .iter()
        .find(|day| day["date"] == dates.today.to_string())
        .unwrap();
    assert_eq!(today["today"], true);
    assert_eq!(today["marker"], "today");
}

#[test]
fn the_project_flag_narrows_the_calendar() {
    let (_dir, paths) = library();
    let dates = dates();
    let start = dates.far.with_day(1).unwrap();
    let alpha = start + Duration::days(9);
    let beta = start + Duration::days(10);
    for project in ["Alpha", "Beta"] {
        assert!(run(&paths.root, &["project", "add", project]).status.success());
    }
    add(&paths.root, "Alpha due", &["--project", "Alpha", "--due", &alpha.to_string()]);
    add(&paths.root, "Beta due", &["--project", "Beta", "--due", &beta.to_string()]);

    let value: serde_json::Value = serde_json::from_slice(
        &run(
            &paths.root,
            &["calendar", &month(dates.far), "--months", "1", "--project", "Alpha", "--json"],
        )
        .stdout,
    )
    .unwrap();
    let days = value["days"].as_array().unwrap();
    let find = |date: NaiveDate| {
        days.iter()
            .find(|day| day["date"] == date.to_string())
            .unwrap()
            .clone()
    };
    assert_eq!(find(alpha)["due"], 1);
    assert_eq!(find(beta)["due"], 0);

    let text = stdout(&run(
        &paths.root,
        &["calendar", &month(dates.far), "--months", "1", "--project", "Alpha", "--color", "never"],
    ));
    assert!(text.contains(&cell(alpha, '*')), "{text}");
    assert!(!text.contains(&cell(beta, '*')), "{text}");
}

#[test]
fn bad_months_are_refused() {
    let (_dir, paths) = library();
    for args in [
        &["calendar", "2027-13"][..],
        &["calendar", "--months", "0"][..],
        &["calendar", "--months", "25"][..],
    ] {
        let output = run(&paths.root, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
    }
}

#[test]
fn the_calendar_is_set_off_from_the_command_and_its_title() {
    let (_dir, paths) = library();
    let dates = dates();
    let text = stdout(&run(
        &paths.root,
        &["calendar", &month(dates.far), "--months", "1", "--color", "never"],
    ));
    assert!(
        text.starts_with('\n'),
        "a blank line separates the command from the first month: {text:?}"
    );
    let lines: Vec<&str> = text.lines().collect();
    let title = lines
        .iter()
        .position(|line| line.contains(&format!("{} {}", dates.far.format("%B"), dates.far.year())))
        .expect("the month title");
    assert_eq!(lines[title + 1], "", "air under the month name: {text:?}");
    assert!(lines[title + 2].contains("Mo"), "{text:?}");
}

#[test]
fn neighbouring_month_days_are_blank() {
    let (_dir, paths) = library();
    let dates = dates();
    let start = dates.far.with_day(1).unwrap();
    let days = (start + chrono::Months::new(1) - Duration::days(1)).day();
    let text = stdout(&run(
        &paths.root,
        &["calendar", &month(dates.far), "--months", "1", "--color", "never"],
    ));
    let lines: Vec<&str> = text.lines().collect();
    let header = lines
        .iter()
        .position(|line| line.contains("Mo  Tu"))
        .expect("the weekday header");
    let mut shown = Vec::new();
    for line in &lines[header + 1..] {
        if line.trim().is_empty() {
            break;
        }
        for token in line.split_whitespace() {
            let digits: String = token.chars().filter(|ch| ch.is_ascii_digit()).collect();
            if let Ok(day) = digits.parse::<u32>() {
                shown.push(day);
            }
        }
    }
    shown.sort_unstable();
    assert_eq!(
        shown,
        (1..=days).collect::<Vec<_>>(),
        "only this month's days:\n{text}"
    );
}
