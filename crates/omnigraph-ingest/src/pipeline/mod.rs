mod archive;
mod batch;
mod delivery;
mod extract;
mod office;
mod process;
mod prune;
mod redact;
mod review;
mod tasks;
#[cfg(test)]
mod tests;

use chrono::{DateTime, SecondsFormat, Utc};
use omnigraph_ingest_core::{
    check::hash_file,
    hex,
    manifest::{DEFAULT_MAX_AGE_HOURS, FileObservation, Manifest, now_ms},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAX_MEMBER_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_EXPANDED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_DEPTH: usize = 4;
pub const MAX_ARCHIVE_MEMBERS: usize = 10_000;
pub const MAX_XML_NODES: u32 = 1_000_000;
pub const PASSAGE_CHARS: usize = 7000;
/// Kept outside `batches/`: loading it directly would reset checked tasks.
pub const UNCHECKED_TASKS: &str = "reported-tasks-unchecked.jsonl";
const PIPELINE_HELP: &str = "Source pipeline:\n  expand --manifest SOURCE.json --output DIR\n  extract --manifest EXPANDED.json --output DIR [--ocr-root DIR] [--retry-empty] [--retry-metadata]\n  build --output DIR\n  prepare --manifest SOURCE.json --output DIR [--ocr-root DIR] [--delivery DIR]\n  verify-history --history DIR --index-sha256 HASH --output DIR\n  delta --prepared DIR --before EXPORT.jsonl --output NEW.jsonl\n  verify-review --prepared DIR --after EXPORT.jsonl [--before PREVIOUS.jsonl]\n  verify-review --delta DELTA.jsonl --plan PLAN.json --diff DIFF.json --base ID --head ID\n  prune --manifest IMPORT.json --branch review/NAME --report PLAN.json [--target TARGET] [--apply] [--delivery DIR]\n  tasks --manifest IMPORT.json --branch BRANCH --output TASKS.jsonl [--target TARGET]\nAll outputs are private. Prepare does not write to the graph; tasks only reads it, so a reported task keeps the status it has there. Prune applies only on review branches, with conditional writes and receipts.";

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    #[serde(flatten)]
    pub file: FileObservation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extraction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extracted_chars: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_redactions: Option<usize>,
}
impl Record {
    fn from_file(file: FileObservation) -> Self {
        Self {
            file,
            origin: None,
            uri: None,
            container: None,
            canonical_slug: None,
            extraction: None,
            extracted_chars: None,
            credential_redactions: None,
        }
    }
    pub fn slug(&self) -> &str {
        self.file.slug.as_deref().expect("validated source key")
    }
    pub fn hash(&self) -> &str {
        self.file.content_hash.as_deref().expect("validated hash")
    }
    pub fn source_uri(&self) -> Result<String> {
        Ok(self.uri.clone().unwrap_or(
            url::Url::from_file_path(&self.file.path)
                .map_err(|_| "invalid source path")?
                .to_string(),
        ))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Expanded {
    pub source: Manifest,
    pub cache_root: PathBuf,
    pub files: Vec<Record>,
    pub archive_exclusions: Vec<Value>,
    pub expanded_bytes: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct ImportManifest {
    pub captured_at: String,
    pub expanded: Expanded,
    pub files: Vec<Record>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Unit {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Extraction {
    pub units: Vec<Unit>,
    pub method: String,
    pub credential_redactions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}
pub fn timestamp(ms: u64) -> Result<String> {
    Ok(DateTime::<Utc>::from_timestamp_millis(ms.try_into()?)
        .ok_or("timestamp out of range")?
        .to_rfc3339_opts(SecondsFormat::Millis, true))
}
pub fn now_string() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub fn private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    Ok(())
}
pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        private_dir(parent)?;
    }
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(bytes)?;
    temp.flush()?;
    temp.persist(path)?;
    Ok(())
}
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    write_bytes(path, &serde_json::to_vec_pretty(value)?)
}
pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
pub fn verify(record: &Record) -> Result<()> {
    if fs::symlink_metadata(&record.file.path)?
        .file_type()
        .is_symlink()
        || record.file.path.canonicalize()? != record.file.path
    {
        return Err("source path contains a symlink".into());
    }
    if hash_file(&record.file.path)? != record.hash() {
        return Err(format!(
            "Source changed after scanning: {}",
            record.file.path.display()
        )
        .into());
    }
    Ok(())
}
pub fn validate_source(source: &Manifest) -> Result<()> {
    source.validate(crate::config::policy(), now_ms(), DEFAULT_MAX_AGE_HOURS)?;
    validate_observations(source)
}

fn validate_observations(source: &Manifest) -> Result<()> {
    if !source.inventory.errors.is_empty() {
        return Err("source scan is incomplete".into());
    }
    let policy = crate::config::policy();
    let roots: Vec<_> = policy
        .folders
        .iter()
        .map(|root| source.home.join(root))
        .collect();
    if source.roots != roots {
        return Err("source roots differ from approved scope".into());
    }
    for file in &source.files {
        let identity = file.path.to_string_lossy();
        let expected = format!(
            "file:{}:{}",
            digest(identity.as_bytes()),
            file.content_hash.as_deref().unwrap_or("")
        );
        if file.slug.as_deref() != Some(&expected) {
            return Err("invalid physical source identity".into());
        }
        if file.error.is_some()
            || file.slug.is_none()
            || file.content_hash.is_none()
            || file.modified_ns.is_none()
            || file.project_slug.is_none()
            || file.project_name.is_none()
        {
            return Err(format!(
                "incomplete metadata/project assignment: {}",
                file.path.display()
            )
            .into());
        }
    }
    Ok(())
}
pub fn validate_expanded(expanded: &Expanded) -> Result<()> {
    validate_source(&expanded.source)?;
    let policy = crate::config::policy();
    let roots: Vec<_> = policy
        .folders
        .iter()
        .map(|root| expanded.source.home.join(root))
        .collect();
    if expanded.source.roots != roots {
        return Err("source roots differ from approved scope".into());
    }
    let mut keys = BTreeSet::new();
    let mut physical = BTreeSet::new();
    for record in &expanded.files {
        let file = &record.file;
        let hash = file.content_hash.as_deref().ok_or("missing source hash")?;
        if hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || file.bytes.is_none()
            || file.modified_ns.is_none()
            || file.project_slug.is_none()
            || file.project_name.is_none()
            || file.error.is_some()
        {
            return Err("incomplete expanded source metadata".into());
        }
        let identity = record
            .origin
            .clone()
            .unwrap_or_else(|| file.path.to_string_lossy().into());
        let key = format!("file:{}:{hash}", digest(identity.as_bytes()));
        if file.slug.as_deref() != Some(&key) || !keys.insert(key) {
            return Err("invalid or duplicate source identity".into());
        }
        if record.origin.is_some() {
            if file.path.parent() != Some(expanded.cache_root.as_path()) {
                return Err("archive snapshot is outside its cache".into());
            }
            policy.local_path(&record.source_uri()?, &expanded.source.home)?;
        } else {
            let original = expanded
                .source
                .files
                .iter()
                .find(|original| original.path == file.path)
                .ok_or("physical source missing from manifest")?;
            if serde_json::to_value(original)? != serde_json::to_value(file)? {
                return Err("physical source differs from its manifest".into());
            }
            physical.insert(&file.path);
        }
    }
    if physical
        != expanded
            .source
            .files
            .iter()
            .map(|file| &file.path)
            .collect()
    {
        return Err("expanded inventory omits physical sources".into());
    }
    Ok(())
}

pub fn validate_import(
    manifest: &ImportManifest,
    delivery: Option<&delivery::Delivery>,
) -> Result<()> {
    validate_expanded(&manifest.expanded)?;
    let expected: BTreeMap<_, _> = manifest
        .expanded
        .files
        .iter()
        .map(|record| (record.slug(), record))
        .collect();
    if manifest
        .files
        .iter()
        .any(|record| record.file.slug.is_none() || record.file.content_hash.is_none())
    {
        return Err("extracted source lacks an identity".into());
    }
    let actual: BTreeMap<_, _> = manifest
        .files
        .iter()
        .map(|record| (record.slug(), record))
        .collect();
    if actual.len() != manifest.files.len() || expected.keys().ne(actual.keys()) {
        return Err("import requires complete extraction coverage".into());
    }
    for (key, record) in &actual {
        let original = expected[key];
        if serde_json::to_value(&original.file)? != serde_json::to_value(&record.file)?
            || record.origin != original.origin
            || record.uri != original.uri
            || record.container != original.container
        {
            return Err("extracted source differs from expanded inventory".into());
        }
        if record.extraction.is_none() || record.extraction.as_deref() == Some("failed") {
            return Err("import requires successful extraction".into());
        }
        let canonical = record
            .canonical_slug
            .as_deref()
            .and_then(|key| actual.get(key))
            .ok_or("missing canonical source")?;
        if canonical.hash() != record.hash() {
            return Err("canonical source content differs".into());
        }
        delivery::verified_path(record, delivery)?;
    }
    Ok(())
}

pub fn dispatch(args: &[String]) -> Option<Result<u8>> {
    let operation = args.first()?;
    if ![
        "expand",
        "extract",
        "build",
        "prepare",
        "verify-history",
        "delta",
        "verify-review",
        "prune",
        "tasks",
    ]
    .contains(&operation.as_str())
    {
        return None;
    }
    Some(run(operation, &args[1..]))
}
fn run(operation: &str, args: &[String]) -> Result<u8> {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{PIPELINE_HELP}");
        return Ok(0);
    }
    let mut values = BTreeMap::new();
    let mut flags = Vec::new();
    let mut args = args.iter();
    while let Some(key) = args.next() {
        if ["--apply", "--retry-empty", "--retry-metadata"].contains(&key.as_str()) {
            flags.push(key.as_str());
        } else if [
            "--manifest",
            "--output",
            "--ocr-root",
            "--prepared",
            "--before",
            "--after",
            "--delta",
            "--diff",
            "--plan",
            "--base",
            "--head",
            "--history",
            "--index-sha256",
            "--branch",
            "--delivery",
            "--report",
            "--target",
        ]
        .contains(&key.as_str())
        {
            if values
                .insert(
                    key.as_str(),
                    args.next().ok_or("missing option value")?.as_str(),
                )
                .is_some()
            {
                return Err("duplicate option".into());
            }
        } else {
            return Err(format!("unknown option: {key}").into());
        }
    }
    let allowed: &[&str] = match operation {
        "expand" => &["--manifest", "--output"],
        "extract" => &[
            "--manifest",
            "--output",
            "--ocr-root",
            "--retry-empty",
            "--retry-metadata",
        ],
        "build" => &["--output"],
        "delta" => &["--prepared", "--before", "--output"],
        "verify-review" if values.contains_key("--prepared") => {
            &["--prepared", "--after", "--before"]
        }
        "verify-review" => &["--delta", "--plan", "--diff", "--base", "--head"],
        "verify-history" => &["--history", "--index-sha256", "--output"],
        "prepare" => &["--delivery", "--manifest", "--output", "--ocr-root"],
        "prune" => &[
            "--delivery",
            "--manifest",
            "--branch",
            "--target",
            "--report",
            "--apply",
        ],
        "tasks" => &["--manifest", "--branch", "--target", "--output"],
        _ => unreachable!(),
    };
    if let Some(key) = values
        .keys()
        .copied()
        .chain(flags.iter().copied())
        .find(|key| !allowed.contains(key))
    {
        return Err(format!("{key} is not valid for {operation}").into());
    }
    let required = |key| -> Result<PathBuf> {
        Ok(PathBuf::from(*values.get(key).ok_or_else(|| {
            format!("missing {key}\n{PIPELINE_HELP}")
        })?))
    };
    let delivery = values
        .get("--delivery")
        .map(|dir| delivery::Delivery::open(Path::new(dir)))
        .transpose()?;
    let delivery = delivery.as_ref();
    let ocr = values.get("--ocr-root").map(PathBuf::from);
    match operation {
        "expand" => {
            let expanded = archive::expand(&required("--manifest")?, &required("--output")?, None)?;
            println!(
                "{}",
                json!({"sources":expanded.files.len(),"expanded_bytes":expanded.expanded_bytes,"excluded":expanded.archive_exclusions.len()})
            );
        }
        "extract" => {
            extract::all(
                &required("--manifest")?,
                &required("--output")?,
                ocr.as_deref(),
                flags.contains(&"--retry-empty"),
                flags.contains(&"--retry-metadata"),
                None,
            )?;
        }
        "build" => batch::build(&required("--output")?, None)?,
        "delta" => review::delta(
            &required("--prepared")?,
            &required("--before")?,
            &required("--output")?,
        )?,
        "verify-review" if values.contains_key("--prepared") => review::verify_export(
            &required("--prepared")?,
            &required("--after")?,
            values.get("--before").map(Path::new),
        )?,
        "verify-review" => review::verify_diff(
            &required("--delta")?,
            &required("--plan")?,
            &required("--diff")?,
            values.get("--base").ok_or("missing --base")?,
            values.get("--head").ok_or("missing --head")?,
        )?,
        "verify-history" => delivery::verify_history(
            &required("--history")?,
            values
                .get("--index-sha256")
                .ok_or("missing --index-sha256")?,
            &required("--output")?,
        )?,
        "prepare" => {
            let output = required("--output")?;
            if output.exists() {
                return Err("prepare needs a new output directory".into());
            }
            archive::expand(&required("--manifest")?, &output, delivery)?;
            extract::all(
                &output.join("expanded-inventory.json"),
                &output,
                ocr.as_deref(),
                false,
                false,
                delivery,
            )?;
            batch::build(&output, delivery)?;
        }
        "prune" => {
            prune::run(
                &required("--manifest")?,
                values.get("--branch").ok_or("missing --branch")?,
                values
                    .get("--target")
                    .copied()
                    .unwrap_or(&crate::config::get().target),
                &required("--report")?,
                flags.contains(&"--apply"),
                delivery,
            )?;
        }
        "tasks" => {
            tasks::run(
                &required("--manifest")?,
                values.get("--branch").ok_or("missing --branch")?,
                values
                    .get("--target")
                    .copied()
                    .unwrap_or(&crate::config::get().target),
                &required("--output")?,
            )?;
        }
        _ => unreachable!(),
    }
    Ok(0)
}
