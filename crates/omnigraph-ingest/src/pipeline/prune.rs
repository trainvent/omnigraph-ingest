use super::{
    ImportManifest, Result, now_string, private_dir, process, read_json, validate_import,
    write_json,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Command,
};

const WRITE_BATCH: usize = 200;
const EDGE_BATCH: usize = 100;
const FILE_SOURCES: &str = r#"query file_sources($prefix: String) { match { $s: Source $s.slug starts_with $prefix } return { $s.slug, $s.uri, $s.goneSince } }"#;
const DECISIONS: &str = "query decision_links() { match { $d: Decision $s: Source $d documentedIn $s } return { $d.slug as owner, $s.slug as source } }";
const TASKS: &str = "query task_links() { match { $t: Task $s: Source $t requestedIn $s } return { $t.slug as owner, $t.status as status, $s.slug as source } }";
const COPIES: &str = "query source_copies() { match { $copy: Source $canonical: Source $copy sourceCopyOf $canonical } return { $copy.slug as copy, $canonical.slug as canonical } }";
const PASSAGES: &str = "query source_passages($sources: [String]) { match { $s: Source $c: Passage $c passageFrom $s $s.slug in $sources } return { $c.slug } }";
const MARK_GONE: &str = "query mark_gone($sources: [String], $at: DateTime) { update Source set { goneSince: $at } where slug in $sources }";
const DELETE: &str = "query prune_sources($passages: [String], $tasks: [String], $sources: [String]) { delete Passage where slug in $passages delete Task where slug in $tasks delete Source where slug in $sources }";

pub(super) fn string<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key]
        .as_str()
        .ok_or_else(|| format!("graph row lacks {key}").into())
}
pub(super) fn rows(value: &Value) -> Result<&Vec<Value>> {
    value["rows"]
        .as_array()
        .ok_or_else(|| "graph query did not return rows".into())
}
pub(super) fn query(
    target: &str,
    branch: &str,
    snapshot: Option<&str>,
    source: &str,
    params: &Value,
) -> Result<Value> {
    let mut command = Command::new("omnigraph");
    command.args([
        "query",
        "--target",
        target,
        "--graph",
        &crate::config::get().graph,
        "-e",
        source,
        "--params",
        &params.to_string(),
        "--format",
        "json",
    ]);
    if let Some(snapshot) = snapshot {
        command.args(["--snapshot", snapshot]);
    } else {
        command.args(["--branch", branch]);
    }
    Ok(serde_json::from_slice(&process::run(&mut command)?)?)
}
fn fingerprints(slug: &str) -> Result<(&str, &str)> {
    let parts: Vec<_> = slug.split(':').collect();
    if parts.len() != 3 || parts[0] != "file" {
        return Err("invalid imported source key".into());
    }
    Ok((parts[1], parts[2]))
}

pub fn build_plan(
    manifest: &ImportManifest,
    sources: &Value,
    decisions: &Value,
    tasks: &Value,
    copies: &Value,
) -> Result<Value> {
    let current: BTreeSet<_> = manifest.files.iter().map(|record| record.slug()).collect();
    let mut location = BTreeMap::new();
    let mut contents = BTreeMap::new();
    for record in &manifest.files {
        let (loc, content) = fingerprints(record.slug())?;
        location.entry(loc).or_insert(record.slug());
        contents.entry(content).or_insert(
            record
                .canonical_slug
                .as_deref()
                .ok_or("missing canonical source")?,
        );
    }
    let mut stale = BTreeMap::new();
    let policy = crate::config::policy();
    let loaded: BTreeSet<_> = rows(sources)?
        .iter()
        .map(|row| string(row, "s.slug"))
        .collect::<Result<_>>()?;
    if !current.is_subset(&loaded) {
        return Err("load the complete import onto the review branch before cleanup".into());
    }
    for row in rows(sources)? {
        let slug = string(row, "s.slug")?;
        let uri = string(row, "s.uri")?;
        if !current.contains(slug)
            && policy
                .local_path(uri, &manifest.expanded.source.home)
                .is_ok_and(|path| {
                    manifest
                        .expanded
                        .source
                        .roots
                        .iter()
                        .any(|root| path.starts_with(root))
                })
        {
            stale.insert(slug, row);
        }
    }
    let mut links = vec![];
    for row in rows(decisions)? {
        links.push(("decision", string(row, "owner")?, string(row, "source")?));
    }
    let mut task_sources = BTreeMap::<&str, (&str, BTreeSet<&str>)>::new();
    for row in rows(tasks)? {
        let task = string(row, "owner")?;
        let status = string(row, "status")?;
        let source = string(row, "source")?;
        task_sources
            .entry(task)
            .or_insert((status, BTreeSet::new()))
            .1
            .insert(source);
        if status != "unverified" {
            links.push(("task", task, source));
        }
    }
    let mut relink = vec![];
    let mut gone = BTreeMap::<&str, String>::new();
    for (kind, owner, source) in links {
        if !stale.contains_key(source) {
            continue;
        }
        let (loc, content) = fingerprints(source)?;
        if let Some(replacement) = location.get(loc).or_else(|| contents.get(content)) {
            relink.push(json!({"kind":kind,"owner":owner,"from":source,"to":replacement,"from_uri":stale[source]["s.uri"],"content_changed":content!=fingerprints(replacement)?.1}));
        } else {
            gone.insert(
                source,
                format!("still linked from a {kind}, no current version found"),
            );
        }
    }
    loop {
        let previous = gone.len();
        for row in rows(copies)? {
            let copy = string(row, "copy")?;
            let canonical = string(row, "canonical")?;
            if gone.contains_key(copy) && stale.contains_key(canonical) {
                gone.entry(canonical)
                    .or_insert_with(|| "holds the text of a source marked gone".into());
            }
        }
        if previous == gone.len() {
            break;
        }
    }
    let doomed: BTreeSet<_> = stale
        .keys()
        .copied()
        .filter(|slug| !gone.contains_key(slug))
        .collect();
    let doomed_tasks: Vec<_> = task_sources
        .iter()
        .filter(|(_, (status, linked))| {
            *status == "unverified" && !linked.is_empty() && linked.is_subset(&doomed)
        })
        .map(|(task, _)| *task)
        .collect();
    Ok(
        json!({"graph_commit_id":sources["graph_commit_id"],"relink":relink,
        "mark_gone":gone.iter().map(|(slug,reason)|json!({"slug":slug,"uri":stale[slug]["s.uri"],"reason":reason,"already_gone":!stale[slug]["s.goneSince"].is_null()})).collect::<Vec<_>>(),
        "delete_sources":doomed.iter().map(|slug|json!({"slug":slug,"uri":stale[slug]["s.uri"]})).collect::<Vec<_>>(),"delete_tasks":doomed_tasks,"delete_passages":[]}),
    )
}
fn passages(
    target: &str,
    branch: &str,
    snapshot: Option<&str>,
    sources: &[String],
) -> Result<Vec<String>> {
    let mut result = vec![];
    for chunk in sources.chunks(WRITE_BATCH) {
        let data = query(
            target,
            branch,
            snapshot,
            PASSAGES,
            &json!({"sources":chunk}),
        )?;
        for row in rows(&data)? {
            result.push(string(row, "c.slug")?.into());
        }
    }
    result.sort();
    Ok(result)
}
struct Writer<'a> {
    target: &'a str,
    branch: &'a str,
    receipts: &'a Path,
    commit: String,
    index: usize,
}
impl Writer<'_> {
    fn write(&mut self, name: &str, gq: &str, params: Value) -> Result<()> {
        let Self {
            target,
            branch,
            receipts,
            commit,
            index,
        } = self;
        let request = receipts.join(format!("{index:03}-request.json"));
        if request.exists() {
            return Err("write request already recorded; reconcile before another apply".into());
        }
        write_json(
            &request,
            &json!({"name":name,"query":gq,"params":params,"branch":branch,"expected_commit":commit}),
        )?;
        let mut command = Command::new("omnigraph");
        command.args([
            "mutate",
            name,
            "--target",
            *target,
            "--graph",
            &crate::config::get().graph,
            "-e",
            gq,
            "--params",
            &params.to_string(),
            "--branch",
            *branch,
            "--if-commit",
            commit.as_str(),
            "--json",
        ]);
        match process::run(&mut command) {
            Ok(output) => {
                let receipt: Value = match serde_json::from_slice(&output) {
                    Ok(receipt) => receipt,
                    Err(_) => {
                        write_json(
                            &receipts.join(format!("{index:03}-unknown.json")),
                            &json!({"error":"invalid receipt","action":"reconcile branch state and history before another apply"}),
                        )?;
                        return Err(
                            "write returned an invalid receipt; reconcile before another apply"
                                .into(),
                        );
                    }
                };
                write_json(&receipts.join(format!("{index:03}-receipt.json")), &receipt)?;
                *commit = receipt["commit"]["graph_commit_id"]
                    .as_str()
                    .ok_or("receipt lacks commit; reconcile branch state before another apply")?
                    .to_owned();
                *index += 1;
                Ok(())
            }
            Err(error) => {
                write_json(
                    &receipts.join(format!("{index:03}-unknown.json")),
                    &json!({"error":error.to_string(),"action":"reconcile branch state and history before another apply"}),
                )?;
                Err("write did not return a confirmed receipt; reconcile branch state before another apply".into())
            }
        }
    }
}

fn actions(target: &str, branch: &str, into: Option<&str>) -> Result<Vec<String>> {
    let mut command = Command::new("omnigraph");
    command.args([
        "access",
        "--target",
        target,
        "--graph",
        &crate::config::get().graph,
        "--branch",
        branch,
        "--json",
    ]);
    if let Some(into) = into {
        command.args(["--target-branch", into]);
    }
    let access: Value = serde_json::from_slice(&process::run(&mut command)?)?;
    Ok(access["actions"]
        .as_array()
        .ok_or("access check returned no actions")?
        .iter()
        .filter_map(|action| action.as_str().map(str::to_owned))
        .collect())
}

/// Cleanup writes only with a credential that can change the review branch but
/// can neither change `main` nor merge into it, so a mistake stays reviewable.
fn require_review_only_credential(target: &str, branch: &str) -> Result<()> {
    let review = actions(target, branch, Some("main"))?;
    if !review.iter().any(|action| action == "change") {
        return Err(format!("cleanup apply needs a credential that can change {branch}").into());
    }
    let main = actions(target, "main", None)?;
    if review.iter().any(|action| action == "branch_merge")
        || main.iter().any(|action| action == "change")
    {
        return Err("cleanup apply refuses credentials that can change or merge into main; use a review-only credential".into());
    }
    Ok(())
}

pub fn run(
    input: &Path,
    branch: &str,
    target: &str,
    report: &Path,
    apply: bool,
    delivery: Option<&super::delivery::Delivery>,
) -> Result<()> {
    if !branch.starts_with("review/") || branch.len() == "review/".len() {
        return Err("cleanup requires a review/ branch; main is never accepted".into());
    }
    let manifest: ImportManifest = read_json(input)?;
    validate_import(&manifest, delivery)?;
    let receipts = report.with_extension("writes");
    if apply && receipts.exists() {
        return Err(
            "cleanup receipts already exist; reconcile previous state before applying again".into(),
        );
    }
    let sources = query(
        target,
        branch,
        None,
        FILE_SOURCES,
        &json!({"prefix":"file:"}),
    )?;
    let snapshot = string(&sources, "graph_commit_id")?;
    let decisions = query(target, branch, Some(snapshot), DECISIONS, &json!({}))?;
    let tasks = query(target, branch, Some(snapshot), TASKS, &json!({}))?;
    let copies = query(target, branch, Some(snapshot), COPIES, &json!({}))?;
    let mut plan = build_plan(&manifest, &sources, &decisions, &tasks, &copies)?;
    let doomed: Vec<String> = plan["delete_sources"]
        .as_array()
        .ok_or("invalid source plan")?
        .iter()
        .map(|row| string(row, "slug").map(str::to_owned))
        .collect::<Result<_>>()?;
    plan["delete_passages"] = json!(passages(target, branch, Some(snapshot), &doomed)?);
    write_json(report, &plan)?;
    println!(
        "{}",
        json!({"report":report,"relink":plan["relink"].as_array().map(Vec::len),"mark_gone":plan["mark_gone"].as_array().map(Vec::len),"delete_sources":doomed.len(),"apply":apply})
    );
    if !apply {
        return Ok(());
    }
    require_review_only_credential(target, branch)?;
    private_dir(&receipts)?;
    let mut writer = Writer {
        target,
        branch,
        receipts: &receipts,
        commit: snapshot.into(),
        index: 0,
    };
    for chunk in plan["relink"]
        .as_array()
        .ok_or("invalid relink plan")?
        .chunks(EDGE_BATCH)
    {
        let mut declarations = vec![];
        let mut statements = vec![];
        let mut params = json!({});
        for (i, link) in chunk.iter().enumerate() {
            let kind = match string(link, "kind")? {
                "decision" => "DocumentedIn",
                "task" => "RequestedIn",
                _ => return Err("invalid relink kind".into()),
            };
            declarations.push(format!("$o{i}: String, $t{i}: String"));
            params[format!("o{i}")] = link["owner"].clone();
            params[format!("t{i}")] = link["to"].clone();
            statements.push(format!("insert {kind} {{ from: $o{i}, to: $t{i} }}"));
        }
        let gq = format!(
            "query relink_sources({}) {{ {} }}",
            declarations.join(", "),
            statements.join(" ")
        );
        writer.write("relink_sources", &gq, params)?;
    }
    let newly_gone: Vec<_> = plan["mark_gone"]
        .as_array()
        .ok_or("invalid gone plan")?
        .iter()
        .filter(|row| row["already_gone"] == false)
        .map(|row| row["slug"].clone())
        .collect();
    let at = now_string();
    for chunk in newly_gone.chunks(WRITE_BATCH) {
        writer.write("mark_gone", MARK_GONE, json!({"sources":chunk,"at":at}))?;
    }
    for kind in ["passages", "tasks", "sources"] {
        let values = plan[format!("delete_{kind}")]
            .as_array()
            .ok_or("invalid deletion plan")?;
        let keys: Vec<_> = values
            .iter()
            .map(|value| {
                if kind == "sources" {
                    value["slug"].clone()
                } else {
                    value.clone()
                }
            })
            .collect();
        for chunk in keys.chunks(WRITE_BATCH) {
            let mut params = json!({"passages":[],"tasks":[],"sources":[]});
            params[kind] = json!(chunk);
            writer.write("prune_sources", DELETE, params)?;
        }
    }
    write_json(
        &receipts.join("complete.json"),
        &json!({"commit":writer.commit,"writes":writer.index}),
    )?;
    Ok(())
}
