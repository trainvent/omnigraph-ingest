#![cfg(unix)]
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn run(dir: &Path, args: &[&str]) -> bool {
    let output = Command::new(env!("CARGO_BIN_EXE_omnigraph-ingest"))
        .env(
            "OMNIGRAPH_INGEST_CONFIG",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/config.json"),
        )
        .env("PATH", "")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        matches!(output.status.code(), Some(0 | 2)),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.status.success()
}

fn write(dir: &Path, name: &str, rows: &[Value]) {
    fs::write(
        dir.join(name),
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
}

const DELTA: &[&str] = &[
    "delta",
    "--prepared",
    ".",
    "--before",
    "before",
    "--output",
    "delta",
];
const VERIFY: &[&str] = &[
    "verify-review",
    "--prepared",
    ".",
    "--after",
    "after",
    "--before",
    "before",
];
const REVIEW: &[&str] = &[
    "verify-review",
    "--delta",
    "delta",
    "--plan",
    "plan",
    "--diff",
    "diff",
    "--base",
    "base",
    "--head",
    "head",
];

fn prepare(dir: &Path) -> Vec<Value> {
    fs::create_dir(dir.join("batches")).unwrap();
    let rows = vec![
        json!({"type":"Project","data":{"slug":"p","name":"Example"}}),
        json!({"type":"Source","data":{"slug":"file:new","capturedAt":"2026-01-01T10:00:00Z","extraction":"text"}}),
        json!({"edge":"SourceFor","from":"file:new","to":"p","data":{}}),
        json!({"type":"Passage","data":{"slug":"file:new:passage:0","text":"Example"}}),
        json!({"edge":"PassageFrom","from":"file:new:passage:0","to":"file:new","data":{}}),
        json!({"type":"Task","data":{"slug":"p:reported-task:t","status":"unverified","title":"Verify this"}}),
    ];
    write(
        dir,
        "expected.json",
        &[json!({"sources":1,"passages":1,"reported_tasks":1,"expected_passages":{"file:new":1}})],
    );
    write(dir, "batches/000.jsonl", &rows[..5]);
    write(dir, "reported-tasks-unchecked.jsonl", &rows[5..]);
    rows
}

#[test]
fn unchanged_rows_and_capture_time_are_ignored_and_checked_tasks_keep_status() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut before = prepare(dir);
    before[1]["data"]["capturedAt"] = json!("earlier");
    before[5]["data"]["status"] = json!("done");
    write(dir, "before", &before);
    assert!(run(dir, DELTA));
    let delta = dir.join("delta");
    assert_eq!(fs::metadata(&delta).unwrap().len(), 0);
    assert_eq!(
        fs::metadata(&delta).unwrap().permissions().mode() & 0o077,
        0
    );
    assert!(!run(dir, DELTA));
    before[5]["data"]["title"] = json!("Older title");
    write(dir, "before", &before);
    let mut args = DELTA.to_vec();
    *args.last_mut().unwrap() = "changed";
    assert!(run(dir, &args));
    let row: Value = serde_json::from_slice(&fs::read(dir.join("changed")).unwrap()).unwrap();
    assert_eq!(row["data"]["status"], "done");
    assert_eq!(row["data"]["title"], "Verify this");
}

#[test]
fn invalid_batches_or_sensitive_changes_leave_no_partial_delta() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut rows = prepare(dir);
    write(dir, "before", &rows[..1]);
    write(dir, "batches/000.jsonl", &rows[..3]);
    assert!(!run(dir, DELTA));
    rows[3]["data"]["text"] = json!("-----BEGIN PRIVATE KEY-----");
    write(dir, "batches/000.jsonl", &rows[..5]);
    assert!(!run(dir, DELTA));
    assert!(!dir.join("delta").exists());
}

#[test]
fn exported_snapshot_requires_exact_sources_passages_and_checked_status() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut rows = prepare(dir);
    rows[5]["data"]["status"] = json!("done");
    write(dir, "before", &rows);
    write(dir, "after", &rows);
    assert!(run(dir, VERIFY));
    for (i, key) in [(3, "text"), (5, "status")] {
        let mut bad = rows.clone();
        bad[i]["data"][key] = json!("changed");
        write(dir, "after", &bad);
        assert!(!run(dir, VERIFY));
    }
    rows.push(json!({"type":"Source","data":{"slug":"file:extra"}}));
    write(dir, "after", &rows);
    assert!(!run(dir, VERIFY));
    rows.last_mut().unwrap()["data"]["goneSince"] = json!("earlier");
    write(dir, "after", &rows);
    assert!(run(dir, VERIFY));
}

fn fixture(dir: &Path) -> (Value, Value) {
    let rows = prepare(dir);
    write(dir, "delta", &rows[1..2]);
    let plan = json!({"delete_sources":[{"slug":"file:old"}],"delete_tasks":[],"delete_passages":[],"relink":[],"mark_gone":[]});
    let diff = json!({"base_commit_id":"base","from_commit_id":"base","to_commit_id":"head","changes":[
        {"kind":"node","type":{"name":"Source"},"id":"file:new","op":"insert","after":{"properties":{"slug":"file:new","capturedAt":"2026-01-01T10:00:00.000","extraction":"text"}}},
        {"kind":"node","type":{"name":"Source"},"id":"file:old","op":"delete"},
        {"kind":"edge","type":{"name":"SourceFor"},"op":"delete","before":{"endpoints":{"from":"file:old","to":"p"}}}
    ]});
    write(dir, "plan", std::slice::from_ref(&plan));
    write(dir, "diff", std::slice::from_ref(&diff));
    (plan, diff)
}

#[test]
fn reject_partial_divergent_or_unplanned_diffs() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (_, diff) = fixture(dir);
    assert!(run(dir, REVIEW));
    for field in [
        "next_page_token",
        "from_commit_id",
        "base_commit_id",
        "to_commit_id",
    ] {
        let mut bad = diff.clone();
        bad[field] = json!("other");
        write(dir, "diff", &[bad]);
        assert!(!run(dir, REVIEW));
    }
    for field in [
        "/changes/0/after/properties/slug",
        "/changes/0/type/name",
        "/changes/1/id",
        "/changes/2/before/endpoints/from",
    ] {
        let mut bad = diff.clone();
        *bad.pointer_mut(field).unwrap() = json!("unplanned");
        write(dir, "diff", &[bad]);
        assert!(!run(dir, REVIEW));
    }
    for i in [0, 1] {
        let mut bad = diff.clone();
        bad["changes"].as_array_mut().unwrap().remove(i);
        write(dir, "diff", &[bad]);
        assert!(!run(dir, REVIEW));
    }
}

#[test]
fn retained_evidence_and_checked_task_deletions_require_manual_review() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (mut plan, mut diff) = fixture(dir);
    plan["mark_gone"] = json!([{"already_gone":false}]);
    write(dir, "plan", &[plan.clone()]);
    assert!(!run(dir, REVIEW));
    plan["mark_gone"] = json!([]);
    plan["delete_tasks"] = json!(["p:reported-task:t"]);
    write(dir, "plan", &[plan]);
    diff["changes"].as_array_mut().unwrap().push(json!({"kind":"node","type":{"name":"Task"},"op":"delete","id":"p:reported-task:t","before":{"properties":{"status":"done"}}}));
    write(dir, "diff", &[diff.clone()]);
    assert!(!run(dir, REVIEW));
    diff["changes"][3]["before"]["properties"]["status"] = json!("unverified");
    write(dir, "diff", &[diff]);
    assert!(run(dir, REVIEW));
}
