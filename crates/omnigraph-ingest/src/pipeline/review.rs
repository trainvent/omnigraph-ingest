//! Compare private import artifacts with pinned Omnigraph exports. No graph access.
use super::{Result, UNCHECKED_TASKS, read_json, tasks};
use chrono::NaiveDateTime;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    sync::LazyLock,
};

static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)-----BEGIN (?:RSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY-----|\b(?:ghp_|github_pat_|sk_live_)[a-zA-Z0-9_]{20,}"
).expect("credential guard")
});

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone)]
enum Key {
    Node(String, String),
    Edge(String, String, String),
}
type Index = BTreeMap<Key, Value>;

fn text(v: &Value) -> Result<&str> {
    Ok(v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or("missing record identifier")?)
}
fn key(row: &Value) -> Result<Key> {
    if row.get("edge").is_some() == row.get("type").is_some() {
        return Err("expected exactly one row kind".into());
    }
    if row.get("edge").is_some() {
        Ok(Key::Edge(
            text(&row["edge"])?.into(),
            text(&row["from"])?.into(),
            text(&row["to"])?.into(),
        ))
    } else {
        let slug = row["data"].get("slug").unwrap_or(&row["id"]);
        Ok(Key::Node(text(&row["type"])?.into(), text(slug)?.into()))
    }
}

fn rows(path: &Path) -> Result<Vec<Value>> {
    let mut result = vec![];
    for line in BufReader::new(fs::File::open(path)?).lines() {
        let line = line?;
        if !line.trim().is_empty() {
            let row: Value = serde_json::from_str(&line)?;
            if !row["data"].is_object() {
                return Err("missing row properties".into());
            }
            result.push(row);
        }
    }
    Ok(result)
}

fn index(path: &Path) -> Result<Index> {
    let mut result = Index::new();
    for mut row in rows(path)? {
        let id = key(&row)?;
        if result.insert(id, row["data"].take()).is_some() {
            return Err("duplicate row identity".into());
        }
    }
    Ok(result)
}

#[derive(Deserialize)]
struct Expected {
    sources: usize,
    passages: usize,
    reported_tasks: usize,
    expected_passages: BTreeMap<String, usize>,
}

fn prepared(dir: &Path) -> Result<(Expected, Vec<Value>)> {
    let expected: Expected = read_json(&dir.join("expected.json"))?;
    let mut files = fs::read_dir(dir.join("batches"))?
        .map(|e| e.map(|x| x.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    files.sort();
    let mut result = vec![];
    for path in files {
        if path.extension().is_some_and(|ext| ext == "jsonl") {
            result.extend(rows(&path)?);
        }
    }
    if expected.reported_tasks > 0 {
        result.extend(rows(&dir.join(UNCHECKED_TASKS))?);
    }
    let mut seen = BTreeSet::new();
    let mut counts = BTreeMap::new();
    let mut links = BTreeMap::new();
    for row in &result {
        let id = key(row)?;
        match &id {
            Key::Node(kind, slug) => {
                match kind.as_str() {
                    "Source"
                        if slug.starts_with("file:") && row["data"]["extraction"] != "failed" => {}
                    "Task"
                        if slug.contains(":reported-task:")
                            && row["data"]["status"] == "unverified" => {}
                    "Project" | "Passage" => {}
                    _ => return Err("unexpected or failed prepared record".into()),
                }
                *counts.entry(kind.clone()).or_insert(0usize) += 1;
            }
            Key::Edge(kind, _, to) if kind == "PassageFrom" => {
                *links.entry(to.clone()).or_insert(0usize) += 1
            }
            Key::Edge(kind, _, _) if allowed_edge(kind) => (),
            _ => return Err("unexpected prepared relationship".into()),
        }
        if !seen.insert(id) {
            return Err("duplicate prepared row".into());
        }
    }
    let count = |kind: &str| counts.get(kind).copied().unwrap_or_default();
    if expected.sources == 0
        || count("Source") != expected.sources
        || count("Task") != expected.reported_tasks
        || count("Passage") != expected.passages
        || links.values().sum::<usize>() != expected.passages
        || expected.expected_passages.values().sum::<usize>() != expected.passages
        || expected
            .expected_passages
            .iter()
            .any(|(slug, n)| links.get(slug).copied().unwrap_or_default() != *n)
    {
        return Err("incomplete extraction or passage coverage".into());
    }
    Ok((expected, result))
}

fn allowed_edge(kind: &str) -> bool {
    matches!(
        kind,
        "SourceFor" | "SourceCopyOf" | "PassageFrom" | "TaskFor" | "RequestedIn"
    )
}

fn statuses(graph: &Index) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for (id, data) in graph {
        if let Key::Node(kind, slug) = id
            && kind == "Task"
        {
            result.insert(slug.clone(), text(&data["status"])?.into());
        }
    }
    Ok(result)
}

fn changed(row: &mut Value, old: Option<&Value>) -> Result<bool> {
    let kind = row["type"].as_str().unwrap_or_default();
    let project = kind == "Project";
    let source = kind == "Source";
    let data = &mut row["data"];
    if project {
        if old.is_none_or(|v| v["name"] != data["name"]) || !data["name"].is_string() {
            return Err("unregistered or renamed project".into());
        }
        return Ok(false);
    }
    if let Some(old) = old {
        let props = data.as_object_mut().ok_or("invalid data")?;
        if source {
            if !old["goneSince"].is_null() {
                return Err("returned source requires review".into());
            }
            props.remove("capturedAt");
            props.remove("modifiedAt");
        }
        if props.iter().all(|(k, v)| old[k] == *v) {
            return Ok(false);
        }
    }
    if PRIVATE.is_match(&data.to_string()) {
        return Err("possible credential in proposed data".into());
    }
    Ok(true)
}

pub(super) fn delta(dir: &Path, before: &Path, output: &Path) -> Result<()> {
    let graph = index(before)?;
    let (_, mut batch) = prepared(dir)?;
    tasks::keep_statuses(&mut batch, &statuses(&graph)?);
    let mut file = tempfile::NamedTempFile::new_in(
        output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let mut count = 0;
    for mut row in batch {
        let id = key(&row)?;
        if changed(&mut row, graph.get(&id))? {
            serde_json::to_writer(&mut file, &row)?;
            file.write_all(b"\n")?;
            count += 1;
        }
    }
    file.flush()?;
    file.persist_noclobber(output)?;
    println!("{}", json!({"rows":count}));
    Ok(())
}

pub(super) fn verify_export(dir: &Path, after: &Path, before: Option<&Path>) -> Result<()> {
    let graph = index(after)?;
    let (expected, batch) = prepared(dir)?;
    let mut links = BTreeMap::new();
    let mut sources = BTreeSet::new();
    for (id, data) in &graph {
        match id {
            Key::Node(kind, slug)
                if kind == "Source" && slug.starts_with("file:") && data["goneSince"].is_null() =>
            {
                sources.insert(slug.clone());
            }
            Key::Edge(kind, _, to) if kind == "PassageFrom" => {
                *links.entry(to.clone()).or_insert(0usize) += 1
            }
            _ => (),
        }
    }
    for (slug, n) in expected.expected_passages {
        if links.get(&slug).copied().unwrap_or_default() != n {
            return Err("unexpected passage count".into());
        }
    }
    for mut row in batch {
        let id = key(&row)?;
        let current = graph
            .get(&id)
            .ok_or("missing imported record or relationship")?;
        if let Key::Node(kind, slug) = &id {
            if kind == "Source" && !sources.remove(slug) {
                return Err("missing active source".into());
            }
            if kind == "Task" {
                continue;
            }
        }
        if changed(&mut row, Some(current))? {
            return Err("imported data differs from prepared content".into());
        }
    }
    if !sources.is_empty() {
        return Err("unexpected active sources".into());
    }
    if let Some(before) = before {
        let current = statuses(&graph)?;
        for (slug, status) in statuses(&index(before)?)? {
            if status != "unverified" && current.get(&slug) != Some(&status) {
                return Err("lost checked task status".into());
            }
        }
    }
    println!(
        "{}",
        json!({"status":"verified","sources":expected.sources})
    );
    Ok(())
}

fn equal_property(name: &str, a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    if !matches!(name, "capturedAt" | "modifiedAt") {
        return false;
    }
    // The branch diff omits the UTC suffix written by the importer.
    let time = |v: &Value| {
        let stamp = v.as_str()?;
        stamp
            .strip_suffix('Z')
            .unwrap_or(stamp)
            .parse::<NaiveDateTime>()
            .ok()
    };
    time(a).is_some_and(|t| Some(t) == time(b))
}

#[derive(Deserialize)]
struct RemovedSource {
    slug: String,
}
#[derive(Deserialize)]
struct RetainedSource {
    already_gone: bool,
}
#[derive(Deserialize)]
struct Plan {
    delete_sources: Vec<RemovedSource>,
    delete_passages: Vec<String>,
    delete_tasks: Vec<String>,
    mark_gone: Vec<RetainedSource>,
    relink: Vec<Value>,
}

fn check_diff(mut proposed: Index, plan: Plan, diff: &Value, base: &str, head: &str) -> Result<()> {
    let changes = diff["changes"].as_array().ok_or("missing branch changes")?;
    if changes.is_empty()
        || base == head
        || base.is_empty()
        || head.is_empty()
        || diff["from_commit_id"] != base
        || diff["base_commit_id"] != base
        || diff["to_commit_id"] != head
        || (!diff["next_page_token"].is_null() && diff["next_page_token"] != "")
    {
        return Err("incomplete or divergent review".into());
    }
    if !plan.relink.is_empty() || plan.mark_gone.iter().any(|r| !r.already_gone) {
        return Err("retained evidence requires manual review".into());
    }
    let mut removed = BTreeSet::new();
    for (kind, slugs) in [
        (
            "Source",
            plan.delete_sources.into_iter().map(|s| s.slug).collect(),
        ),
        ("Passage", plan.delete_passages),
        ("Task", plan.delete_tasks),
    ] {
        for slug in slugs {
            removed.insert(Key::Node(kind.into(), slug));
        }
    }
    let deleted = removed.clone();
    for change in changes {
        let kind = text(&change["type"]["name"])?;
        let op = text(&change["op"])?;
        if !matches!(op, "insert" | "update" | "delete") {
            return Err("unknown change operation".into());
        }
        let delete = op == "delete";
        if change["kind"] == "edge" {
            if !allowed_edge(kind) || op == "update" {
                return Err("unexpected relationship change".into());
            }
            let ends = &change[if delete { "before" } else { "after" }]["endpoints"];
            let from = text(&ends["from"])?;
            let to = text(&ends["to"])?;
            if delete {
                let (src, dst) = match kind {
                    "PassageFrom" => ("Passage", "Source"),
                    "SourceCopyOf" => ("Source", "Source"),
                    "SourceFor" => ("Source", "Project"),
                    "TaskFor" => ("Task", "Project"),
                    "RequestedIn" => ("Task", "Source"),
                    _ => unreachable!(),
                };
                if !deleted.contains(&Key::Node(src.into(), from.into()))
                    && !deleted.contains(&Key::Node(dst.into(), to.into()))
                {
                    return Err("unplanned relationship deletion".into());
                }
            } else if proposed
                .remove(&Key::Edge(kind.into(), from.into(), to.into()))
                .is_none()
            {
                return Err("unplanned relationship".into());
            }
            continue;
        }
        if change["kind"] != "node" || !matches!(kind, "Source" | "Task" | "Passage") {
            return Err("unexpected record type".into());
        }
        let slug = text(&change["id"])?;
        let id = Key::Node(kind.into(), slug.into());
        let before = &change["before"]["properties"];
        let after = &change["after"]["properties"];
        if kind == "Task"
            && (!slug.contains(":reported-task:")
                || (op != "insert" && before["status"] != "unverified")
                || (!delete && after["status"] != "unverified"))
        {
            return Err("curated task changed".into());
        }
        if delete {
            if !removed.remove(&id) {
                return Err("unplanned deletion".into());
            }
        } else {
            let data = proposed.remove(&id).ok_or("unplanned record")?;
            let actual = after.as_object().ok_or("missing new properties")?;
            let mut expected = if op == "insert" {
                serde_json::Map::new()
            } else {
                before.as_object().ok_or("missing old properties")?.clone()
            };
            expected.extend(
                data.as_object()
                    .ok_or("missing proposed properties")?
                    .clone(),
            );
            if after["extraction"] == "failed"
                || actual
                    .keys()
                    .chain(expected.keys())
                    .any(|k| !equal_property(k, &after[k], expected.get(k).unwrap_or(&Value::Null)))
            {
                return Err("unexpected record content".into());
            }
        }
    }
    if !proposed.is_empty() || !removed.is_empty() {
        return Err("incomplete planned changes".into());
    }
    Ok(())
}

pub(super) fn verify_diff(
    delta: &Path,
    plan: &Path,
    diff: &Path,
    base: &str,
    head: &str,
) -> Result<()> {
    check_diff(
        index(delta)?,
        read_json(plan)?,
        &read_json(diff)?,
        base,
        head,
    )?;
    println!("{}", json!({"status":"verified","base":base,"head":head}));
    Ok(())
}
