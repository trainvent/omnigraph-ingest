//! Only server-owned, verified extractions can replace an uploaded original.
use super::{Record, Result, digest, read_json, verify, write_bytes};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Index {
    files: Vec<Record>,
    extractions: BTreeMap<String, String>,
}

pub struct Delivery {
    root: PathBuf,
    index: Index,
    originals: BTreeMap<(String, String), String>,
    entries: BTreeMap<String, Vec<usize>>,
}

fn logical_name(record: &Record) -> String {
    record
        .origin
        .clone()
        .unwrap_or_else(|| record.file.path.to_string_lossy().into())
}

impl Delivery {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let index: Index = read_json(&root.join("previous/index.json"))?;
        let mut originals = BTreeMap::new();
        let mut entries = BTreeMap::<String, Vec<usize>>::new();
        for (i, r) in index.files.iter().enumerate() {
            let hash = r
                .file
                .content_hash
                .as_ref()
                .ok_or("missing previous hash")?;
            if !index.extractions.contains_key(hash) {
                return Err("incomplete extraction index".into());
            }
            if let Some(parent) = &r.container {
                entries.entry(parent.clone()).or_default().push(i);
            }
            originals
                .entry((hash.clone(), r.file.extension.clone()))
                .or_insert_with(|| logical_name(r));
        }
        Ok(Self {
            root,
            index,
            originals,
            entries,
        })
    }

    fn cached(&self, record: &Record) -> Option<&String> {
        self.originals
            .get(&(record.hash().to_owned(), record.file.extension.clone()))
    }

    pub fn children(&self, record: &Record) -> Result<Vec<(String, &Record)>> {
        let origin = self.cached(record).ok_or("unknown archive")?;
        let prefix = format!("{origin}!/");
        let mut children = vec![];
        for i in self.entries.get(origin).into_iter().flatten() {
            let child = &self.index.files[*i];
            let name = child
                .origin
                .as_deref()
                .and_then(|path| path.strip_prefix(&prefix))
                .ok_or("invalid archive member")?;
            if !crate::config::policy().archive_member_allowed(name) {
                return Err("archive policy changed, request a fresh upload".into());
            }
            children.push((name.to_owned(), child));
        }
        Ok(children)
    }

    pub fn copy_extraction(&self, r: &Record, destination: &Path) -> Result<()> {
        self.index
            .copy_extraction(&self.root.join("previous"), r.hash(), destination)
    }
}

impl Index {
    fn copy_extraction(&self, dir: &Path, hash: &str, destination: &Path) -> Result<()> {
        let bytes = fs::read(dir.join("extracted").join(format!("{hash}.json")))?;
        if self.extractions.get(hash) != Some(&digest(&bytes)) {
            return Err("stored extraction digest mismatch".into());
        }
        write_bytes(destination, &bytes)
    }
}

pub fn verified_path(record: &Record, delivery: Option<&Delivery>) -> Result<Option<PathBuf>> {
    let Some(delivery) = delivery else {
        verify(record)?;
        return Ok(Some(record.file.path.clone()));
    };
    let hash = record.hash();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid content address".into());
    }
    if delivery.cached(record).is_some() {
        return Ok(None);
    }
    let mut local = record.clone();
    if record.origin.is_none() {
        let name = record
            .file
            .path
            .file_name()
            .ok_or("missing original filename")?;
        local.file.path = delivery.root.join("files").join(hash).join(name);
    } else if !local.file.path.starts_with(&delivery.root) {
        return Err("archive outside delivery".into());
    }
    verify(&local)?;
    Ok(Some(local.file.path))
}

/// Reconstruct comparison rows exclusively from a pinned, completed run.
/// No live file reads, scan timestamp changes or import manifest are allowed.
pub(super) fn verify_history(history: &Path, expected_digest: &str, output: &Path) -> Result<()> {
    if output.exists() {
        return Err("verify-history requires a new output directory".into());
    }
    let bytes = fs::read(history.join("index.json"))?;
    if digest(&bytes) != expected_digest {
        return Err("stored index digest mismatch".into());
    }
    let index: Index = serde_json::from_slice(&bytes)?;
    let scan: super::Manifest = read_json(&history.join("scan.json"))?;
    scan.validate_inventory(crate::config::policy(), super::now_ms())?;
    super::validate_observations(&scan)?;
    let mut physical: BTreeMap<_, _> = scan.files.iter().map(|f| (&f.path, f)).collect();
    let mut sources = BTreeMap::new();
    for record in &index.files {
        let hash = record
            .file
            .content_hash
            .as_deref()
            .ok_or("missing stored hash")?;
        let key = record
            .file
            .slug
            .as_deref()
            .ok_or("missing stored identity")?;
        if hash.len() != 64
            || !hash.bytes().all(|c| c.is_ascii_hexdigit())
            || key != format!("file:{}:{hash}", digest(logical_name(record).as_bytes()))
            || sources.insert(key, hash).is_some()
        {
            return Err("invalid or duplicate stored source".into());
        }
        if record.origin.is_none() {
            let original = physical
                .remove(&record.file.path)
                .ok_or("unexpected stored source")?;
            if serde_json::to_value(original)? != serde_json::to_value(&record.file)? {
                return Err("stored scan differs from verified index".into());
            }
        }
    }
    if !physical.is_empty() || sources.is_empty() {
        return Err("incomplete stored inventory".into());
    }
    let mut copied = std::collections::BTreeSet::new();
    for record in &index.files {
        let canonical = record
            .canonical_slug
            .as_deref()
            .ok_or("missing canonical source")?;
        if sources.get(canonical) != Some(&record.hash()) {
            return Err("invalid stored canonical source".into());
        }
        if copied.insert(record.hash()) {
            index.copy_extraction(
                history,
                record.hash(),
                &output
                    .join("extracted")
                    .join(format!("{}.json", record.hash())),
            )?;
        }
    }
    if copied.len() != index.extractions.len() {
        return Err("unexpected stored extractions".into());
    }
    super::batch::write_comparison(
        output,
        &index.files,
        &super::timestamp(scan.scan_finished_at_unix_ms)?,
        true,
    )
}
