use super::{
    Extraction, ImportManifest, PASSAGE_CHARS, Result, UNCHECKED_TASKS, delivery, digest,
    private_dir, read_json, redact, timestamp, validate_import, write_bytes, write_json,
};
use chrono::NaiveDate;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::Path,
    sync::LazyLock,
};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

const PASSAGE_BATCH_ROWS: usize = 400;
static CHECKBOX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:>\s*)?[-*]\s+\[([ xX])\]\s+(.+?)\s*$").expect("valid checkbox pattern")
});
static NUMBERED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+\.\s+(.+)").expect("valid numbered pattern"));
static UPDATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"Last updated:\s*(\d{1,2} \w+ \d{4})").expect("valid source-date pattern")
});
static WHITESPACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("valid whitespace pattern"));

pub fn passages(mut text: &str) -> Vec<String> {
    let mut parts = vec![];
    while !text.is_empty() {
        let mut end = text
            .char_indices()
            .nth(PASSAGE_CHARS)
            .map(|(index, _)| index)
            .unwrap_or(text.len());
        if end < text.len() {
            let half = text
                .char_indices()
                .nth(PASSAGE_CHARS / 2)
                .map(|(index, _)| index)
                .unwrap_or(0);
            if let Some(boundary) = text[half..end].rfind('\n') {
                end = half + boundary + 1;
            }
        }
        parts.push(text[..end].to_owned());
        text = &text[end..];
    }
    parts
}
fn edge(kind: &str, from: &str, to: &str) -> Value {
    json!({"edge":kind,"from":from,"to":to,"data":{}})
}
fn lines(path: &Path, rows: &[Value]) -> Result<()> {
    let mut output = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut output, row)?;
        output.push(b'\n');
    }
    write_bytes(path, &output)
}
pub fn task_identity(title: &str) -> String {
    let normalized: String = WHITESPACE.replace_all(title, " ").nfkc().collect();
    digest(
        normalized
            .as_str()
            .case_fold()
            .collect::<String>()
            .as_bytes(),
    )
}

#[derive(Default)]
struct Tasks {
    rows: BTreeMap<String, Value>,
    links: BTreeSet<(String, String, String)>,
    conflicts: HashSet<String>,
}
impl Tasks {
    fn add(&mut self, project: &str, source: &str, text: &str) {
        let date = UPDATED
            .captures(text)
            .and_then(|capture| NaiveDate::parse_from_str(&capture[1], "%d %B %Y").ok())
            .map(|date| date.to_string());
        let mut fence: Option<(char, usize)> = None;
        let mut numbered = false;
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if let Some(first) = trimmed
                .chars()
                .next()
                .filter(|first| *first == '`' || *first == '~')
            {
                let size = trimmed.chars().take_while(|c| *c == first).count();
                if size >= 3 {
                    match fence {
                        None => fence = Some((first, size)),
                        Some((kind, length)) if first == kind && size >= length => fence = None,
                        _ => {}
                    }
                    continue;
                }
            }
            if fence.is_some() {
                continue;
            }
            if line.starts_with('#') {
                let section = line.trim_start_matches('#').trim().to_lowercase();
                numbered = ["remaining shipping work", "next actions"].contains(&section.as_str());
            }
            if line.trim() == "Likely remaining review checklist:" {
                numbered = true;
            }
            let capture = CHECKBOX.captures(line);
            let candidate = if let Some(capture) = capture {
                Some((
                    capture[1].eq_ignore_ascii_case("x"),
                    capture[2].trim().to_owned(),
                ))
            } else if numbered {
                NUMBERED
                    .captures(line)
                    .map(|capture| (false, capture[1].trim().to_owned()))
            } else {
                None
            };
            let Some((completed, title)) = candidate else {
                continue;
            };
            if title.chars().count() <= 2 {
                continue;
            }
            let (title, _) = redact::text(&title);
            let key = format!("{project}:reported-task:{}", task_identity(&title));
            let status = if completed { "done" } else { "todo" };
            if self
                .rows
                .get(&key)
                .is_some_and(|prior| prior["reportedStatus"].as_str() != Some(status))
            {
                self.conflicts.insert(key.clone());
            }
            let mut row = json!({"slug":key,"title":title,"status":"unverified","reportedStatus":status,"details":format!("Reported in source line {}; current state has not been verified.",index+1)});
            if let Some(date) = &date {
                row["reportedOn"] = json!(date);
            }
            if self.conflicts.contains(&key) {
                row.as_object_mut()
                    .expect("task object")
                    .remove("reportedStatus");
                row["details"] = json!(
                    "Conflicting source statuses; current state has not been verified. Read all linked sources."
                );
            }
            self.rows.insert(key.clone(), row);
            self.links
                .insert(("TaskFor".into(), key.clone(), project.into()));
            self.links
                .insert(("RequestedIn".into(), key, source.into()));
        }
    }
}

pub fn build(output: &Path, delivery: Option<&delivery::Delivery>) -> Result<()> {
    let manifest: ImportManifest = read_json(&output.join("manifest.json"))?;
    validate_import(&manifest, delivery)?;
    write_comparison(
        output,
        &manifest.files,
        &manifest.captured_at,
        delivery.is_some(),
    )
}

pub(super) fn write_comparison(
    output: &Path,
    files: &[super::Record],
    captured_at: &str,
    cached_text: bool,
) -> Result<()> {
    if files.iter().any(|record| {
        record.extraction.as_deref() == Some("failed")
            || record.extraction.is_none()
            || record.canonical_slug.is_none()
    }) {
        return Err("cannot build an incomplete extraction".into());
    }
    let destination = output.join("batches");
    let unchecked_tasks = output.join(UNCHECKED_TASKS);
    if destination.exists() || unchecked_tasks.exists() {
        return Err("batches already exist; use a fresh output directory".into());
    }
    private_dir(output)?;
    let temporary = tempfile::Builder::new()
        .prefix(".batches-")
        .tempdir_in(output)?;
    let mut projects = BTreeMap::new();
    let mut sources = vec![];
    let mut source_projects = BTreeSet::new();
    for record in files {
        projects.insert(
            record
                .file
                .project_slug
                .as_ref()
                .ok_or("source has no project")?,
            record
                .file
                .project_name
                .as_ref()
                .ok_or("project has no display name")?,
        );
    }
    for (slug, name) in &projects {
        sources.push(json!({"type":"Project","data":{"slug":slug,"name":name}}));
    }
    for record in files {
        let project = record
            .file
            .project_slug
            .as_ref()
            .ok_or("source has no project")?;
        let canonical = record
            .canonical_slug
            .as_deref()
            .ok_or("missing canonical source")?;
        let modified = record
            .file
            .modified_ns
            .ok_or("missing source modification time")?
            / 1_000_000;
        sources.push(json!({"type":"Source","data":{"slug":record.slug(),"title":format!("{} — {}",record.file.project_name.as_deref().unwrap_or(""),record.file.relative),"uri":record.source_uri()?,"contentHash":record.hash(),"format":record.file.extension,"bytes":record.file.bytes,"modifiedAt":timestamp(modified)?,"capturedAt":captured_at,"extraction":record.extraction}}));
        source_projects.insert((record.slug().to_owned(), project.clone()));
        source_projects.insert((canonical.to_owned(), project.clone()));
        if record.slug() != canonical {
            sources.push(edge("SourceCopyOf", record.slug(), canonical));
        }
    }
    for (source, project) in source_projects {
        sources.push(edge("SourceFor", &source, &project));
    }
    lines(&temporary.path().join("000-sources.jsonl"), &sources)?;
    let mut passage_rows = vec![];
    let mut seen = HashSet::new();
    let mut expected = BTreeMap::new();
    let mut tasks = Tasks::default();
    for record in files {
        if !seen.insert(record.hash()) {
            continue;
        }
        let canonical = record
            .canonical_slug
            .as_deref()
            .ok_or("missing canonical source")?;
        let mut data: Extraction = read_json(
            &output
                .join("extracted")
                .join(format!("{}.json", record.hash())),
        )?;
        if data.method == "failed" || data.error.is_some() {
            return Err("cannot build failed cached extraction".into());
        }
        super::extract::sanitize(&mut data, &record.file.extension);
        if record.file.extension == ".eml" && data.method == "metadata_only" {
            let prefix = format!("{}!/", record.file.relative);
            if files
                .iter()
                .any(|child| child.file.relative.starts_with(&prefix))
            {
                return Err("cached inventory includes credential-email attachments; prepare a fresh output directory".into());
            }
        }
        if record.file.extension == ".md" {
            let text = if cached_text {
                data.units
                    .iter()
                    .map(|u| u.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                super::verify(record)?;
                String::from_utf8_lossy(&fs::read(&record.file.path)?).into_owned()
            };
            tasks.add(
                record
                    .file
                    .project_slug
                    .as_deref()
                    .ok_or("missing project")?,
                canonical,
                text.trim_start_matches('\u{feff}'),
            );
        }

        let mut ordinal = 0u32;
        for unit in data.units {
            for content in passages(&unit.text) {
                let key = format!("{canonical}:passage:{ordinal}");
                let mut node = json!({"slug":key,"text":content,"ordinal":ordinal});
                if let Some(page) = unit.page {
                    node["page"] = json!(page);
                }
                passage_rows.push(json!({"type":"Passage","data":node}));
                passage_rows.push(edge("PassageFrom", &key, canonical));
                ordinal = ordinal.checked_add(1).ok_or("too many passages")?;
            }
        }
        expected.insert(canonical.to_owned(), ordinal);
    }
    for (index, chunk) in passage_rows.chunks(PASSAGE_BATCH_ROWS).enumerate() {
        lines(
            &temporary
                .path()
                .join(format!("{:03}-passages.jsonl", index + 1)),
            chunk,
        )?;
    }
    let mut task_rows: Vec<Value> = tasks
        .rows
        .values()
        .map(|data| json!({"type":"Task","data":data}))
        .collect();
    task_rows.extend(
        tasks
            .links
            .iter()
            .map(|(kind, from, to)| edge(kind, from, to)),
    );
    if !task_rows.is_empty() {
        lines(&temporary.path().join(UNCHECKED_TASKS), &task_rows)?;
    }
    let result = json!({"projects":projects.len(),"sources":files.len(),"unique_contents":seen.len(),"passages":passage_rows.len()/2,"reported_tasks":tasks.rows.len(),"expected_passages":expected,"source_rows":sources.len()});
    write_json(&output.join("expected.json"), &result)?;
    if !task_rows.is_empty() {
        fs::rename(temporary.path().join(UNCHECKED_TASKS), &unchecked_tasks)?;
    }
    fs::rename(temporary.path(), destination)?;
    println!("{result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_passages_and_task_identity_preserve_existing_keys() {
        let input = format!("{}\n{}", "ä🦀".repeat(2000), "後".repeat(8000));
        let chunks = passages(&input);
        assert_eq!(chunks.concat(), input);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.chars().count() <= PASSAGE_CHARS)
        );
        assert_eq!(task_identity("Straße\tＡ"), task_identity("STRASSE A"));
        assert_eq!(task_identity("Ship feature"), digest(b"ship feature"));
    }

    #[test]
    fn task_conflicts_remain_unverified_and_code_fences_are_ignored() {
        let mut tasks = Tasks::default();
        tasks.add("p", "s1", "Last updated: 1 December 2026\n- [ ] Ship feature\n````md\n```\n- [ ] Ignore fenced example\n````\n## Next actions\n1. Review release\n");
        tasks.add("p", "s2", "- [x] Ship feature");
        tasks.add("p", "s3", "- [ ] Ship feature");
        assert_eq!(tasks.rows.len(), 2);
        let ship = &tasks.rows[&format!("p:reported-task:{}", task_identity("Ship feature"))];
        assert_eq!(ship["status"], "unverified");
        assert!(ship.get("reportedStatus").is_none());
        assert!(ship["details"].as_str().unwrap().contains("Conflicting"));
        assert_eq!(
            tasks
                .links
                .iter()
                .filter(|(kind, _, _)| kind == "RequestedIn")
                .count(),
            4
        );
    }
}
