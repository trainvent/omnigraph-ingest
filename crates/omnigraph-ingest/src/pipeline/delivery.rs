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
        let path = self
            .root
            .join("previous/extracted")
            .join(format!("{}.json", r.hash()));
        let bytes = fs::read(path)?;
        if self.index.extractions.get(r.hash()) != Some(&digest(&bytes)) {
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
