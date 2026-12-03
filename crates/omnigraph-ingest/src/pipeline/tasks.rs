//! A reported-task batch always writes `status: unverified`, and a merge load
//! writes every property a row supplies, so loading it as built would reset a
//! task someone has since checked. `tasks` rewrites the batch so that a task
//! already on the branch keeps its current status; what the document reports
//! (`reportedStatus`, `reportedOn`, `details`) still updates.

use super::{Result, prune, write_bytes};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

const BATCH: &str = "batches/999-reported-tasks.jsonl";
const LOOKUP: usize = 200;
const STATUSES: &str = "query task_statuses($slugs: [String]) { match { $t: Task $t.slug in $slugs } return { $t.slug, $t.status } }";

/// Gives each `Task` row in `rows` the status `current` holds for its key and
/// returns how many rows changed. New tasks and edges pass through unchanged.
pub fn keep_statuses(rows: &mut [Value], current: &BTreeMap<String, String>) -> usize {
    let mut kept = 0;
    for row in rows.iter_mut().filter(|row| row["type"] == "Task") {
        let Some(status) = row["data"]["slug"]
            .as_str()
            .and_then(|slug| current.get(slug))
        else {
            continue;
        };
        if row["data"]["status"] != status.as_str() {
            row["data"]["status"] = json!(status);
            kept += 1;
        }
    }
    kept
}

pub fn run(manifest: &Path, branch: &str, target: &str, output: &Path) -> Result<()> {
    if output.exists() {
        return Err("tasks needs a new output file".into());
    }
    let input = manifest
        .parent()
        .ok_or("manifest has no import directory")?
        .join(BATCH);
    let mut rows = fs::read_to_string(&input)
        .map_err(|error| format!("cannot read {}: {error}", input.display()))?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<std::result::Result<Vec<Value>, _>>()?;
    let slugs: Vec<String> = rows
        .iter()
        .filter(|row| row["type"] == "Task")
        .map(|row| {
            row["data"]["slug"]
                .as_str()
                .map(str::to_owned)
                .ok_or("task row lacks a slug")
        })
        .collect::<std::result::Result<_, _>>()?;
    let mut current = BTreeMap::new();
    let mut snapshot: Option<String> = None;
    for chunk in slugs.chunks(LOOKUP) {
        let data = prune::query(
            target,
            branch,
            snapshot.as_deref(),
            STATUSES,
            &json!({ "slugs": chunk }),
        )?;
        if snapshot.is_none() {
            snapshot = Some(prune::string(&data, "graph_commit_id")?.to_owned());
        }
        for row in prune::rows(&data)? {
            current.insert(
                prune::string(row, "t.slug")?.to_owned(),
                prune::string(row, "t.status")?.to_owned(),
            );
        }
    }
    let kept = keep_statuses(&mut rows, &current);
    let mut bytes = Vec::new();
    for row in &rows {
        serde_json::to_writer(&mut bytes, row)?;
        bytes.push(b'\n');
    }
    write_bytes(output, &bytes)?;
    println!(
        "{}",
        json!({"output":output,"tasks":slugs.len(),"existing":current.len(),"status_kept":kept,"graph_commit_id":snapshot})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_tasks_keep_their_status_and_new_tasks_stay_unverified() {
        let mut rows = vec![
            json!({"type":"Task","data":{"slug":"p:reported-task:ship","status":"unverified","reportedStatus":"todo"}}),
            json!({"type":"Task","data":{"slug":"p:reported-task:new","status":"unverified"}}),
            json!({"edge":"RequestedIn","from":"p:reported-task:ship","to":"file:a:1","data":{}}),
        ];
        let before_edge = rows[2].clone();
        let current = BTreeMap::from([
            ("p:reported-task:ship".to_owned(), "done".to_owned()),
            ("p:reported-task:other".to_owned(), "todo".to_owned()),
        ]);
        assert_eq!(keep_statuses(&mut rows, &current), 1);
        assert_eq!(rows[0]["data"]["status"], "done");
        assert_eq!(rows[0]["data"]["reportedStatus"], "todo");
        assert_eq!(rows[1]["data"]["status"], "unverified");
        assert_eq!(rows[2], before_edge);
        assert_eq!(keep_statuses(&mut rows, &current), 0);
    }
}
