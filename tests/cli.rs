use std::process::Command;

fn assert_runtime_error(args: &[&str], expected: &str) {
    let result = Command::new(env!("CARGO_BIN_EXE_rcal"))
        .env_remove("RCAL_SELF_RESPONSIBLE")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    let error: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
    let message = error["error"].as_str().unwrap();
    assert!(message.contains(expected), "{message}");
}

#[test]
fn rejects_no_op_update_before_accessing_calendar() {
    assert_runtime_error(
        &["update", "unused-id", "--all-future"],
        "at least one change",
    );
}

#[test]
fn rejects_invalid_list_ranges_before_accessing_calendar() {
    assert_runtime_error(&["list", "--days", "0"], "must be positive");
    assert_runtime_error(&["list", "--days", "1461"], "1460 days");
}

#[test]
fn rejects_invalid_add_before_accessing_calendar() {
    assert_runtime_error(
        &["add", "unused", "-s", "2035-05-01", "-d", "99999999999d"],
        "out of range",
    );
    assert_runtime_error(
        &["add", "unused", "-s", "2035-05-01", "--all-day", "-d", "2h"],
        "all-day events take dates only",
    );
    assert_runtime_error(
        &[
            "add",
            "unused",
            "-s",
            "2035-05-01 09:00",
            "-e",
            "2035-05-02",
        ],
        "needs an end time",
    );
}

#[test]
fn rejects_invalid_reminders_before_accessing_them() {
    assert_runtime_error(&["reminders", "update", "unused-id"], "at least one change");
    assert_runtime_error(&["reminders", "add", "unused", "-A", "0"], "need --due");
    assert_runtime_error(&["reminders", "add", "unused", "-r", "daily"], "need --due");
}
