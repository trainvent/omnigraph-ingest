use super::{
    Expanded, MAX_ARCHIVE_MEMBERS, MAX_DEPTH, MAX_EXPANDED_BYTES, MAX_MEMBER_BYTES, Manifest,
    Record, Result, delivery, digest, private_dir, read_json, validate_source, write_bytes,
    write_json,
};
use mail_parser::MessageParser;
use serde_json::json;
use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    io::Read,
    path::Path,
};

pub fn expand(
    input: &Path,
    output: &Path,
    delivery: Option<&delivery::Delivery>,
) -> Result<Expanded> {
    let source: Manifest = read_json(input)?;
    validate_source(&source)?;
    private_dir(output)?;
    let cache = output.join("expanded");
    private_dir(&cache)?;
    let cache = cache.canonicalize()?;
    let mut expanded = Expanded {
        files: source
            .files
            .iter()
            .cloned()
            .map(Record::from_file)
            .collect(),
        source,
        cache_root: cache,
        archive_exclusions: vec![],
        expanded_bytes: 0,
    };
    let mut queue: VecDeque<_> = expanded
        .files
        .iter()
        .cloned()
        .map(|record| (record, 0))
        .collect();
    let mut origins = HashSet::new();
    while let Some((parent, depth)) = queue.pop_front() {
        let container = [".zip", ".eml"].contains(&parent.file.extension.as_str());
        if container && depth >= MAX_DEPTH {
            return Err("nested archive depth bound exceeded".into());
        }
        let Some(path) = delivery::verified_path(&parent, delivery)? else {
            let previous = delivery.ok_or("missing previous import")?;
            for child in previous.children(&parent)? {
                let record = link(
                    &mut expanded,
                    &parent,
                    &child.0,
                    child.1.hash().to_owned(),
                    child.1.file.bytes.ok_or("missing archive size")?,
                    &mut origins,
                )?;
                queue.push_back((record, depth + 1));
            }
            continue;
        };
        if !container {
            continue;
        }
        if parent.file.extension == ".zip" {
            let mut archive = zip::ZipArchive::new(File::open(&path)?)?;
            for index in 0..archive.len() {
                let mut member = archive.by_index(index)?;
                if member.is_dir() {
                    continue;
                }
                let name = member.name()?.into_owned();
                if member.is_symlink() || !crate::config::policy().archive_member_allowed(&name) {
                    expanded.archive_exclusions.push(json!({"container":parent.file.path,"member":name,"reason":"excluded or unsafe archive member"}));
                    continue;
                }
                if member.size() > MAX_MEMBER_BYTES {
                    return Err("archive member exceeds extraction bound".into());
                }
                let mut bytes = Vec::new();
                (&mut member)
                    .take(MAX_MEMBER_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                let child = add(&mut expanded, &parent, &name, &bytes, &mut origins)?;
                queue.push_back((child, depth + 1));
            }
        } else {
            if std::fs::metadata(&path)?.len() > MAX_MEMBER_BYTES {
                return Err("email exceeds extraction read bound".into());
            }
            let bytes = std::fs::read(&path)?;
            let message = MessageParser::default()
                .max_parts(10_000)
                .max_depth(MAX_DEPTH + 1)
                .parse(&bytes)
                .ok_or("invalid email")?;
            if super::extract::credential_message(&message) {
                expanded.archive_exclusions.push(json!({"container":parent.file.path,"reason":"credential-message attachments omitted"}));
                continue;
            }
            for (index, part) in message.attachments().enumerate() {
                if part.decoded_len() > MAX_MEMBER_BYTES as usize {
                    return Err("email attachment exceeds extraction bound".into());
                }
                let mut name = part
                    .attachment_name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("attachment-{index}"));
                if part.is_message() && !name.ends_with(".eml") {
                    name.push_str(".eml");
                }
                if !crate::config::policy().archive_member_allowed(&name) {
                    expanded.archive_exclusions.push(json!({"container":parent.file.path,"member":name,"reason":"excluded email attachment"}));
                    continue;
                }
                let content = part.decoded();
                if !content.is_empty() {
                    let child = add(&mut expanded, &parent, &name, &content, &mut origins)?;
                    queue.push_back((child, depth + 1));
                }
            }
        }
        delivery::verified_path(&parent, delivery)?;
    }
    write_json(&output.join("expanded-inventory.json"), &expanded)?;
    Ok(expanded)
}

fn add(
    expanded: &mut Expanded,
    parent: &Record,
    name: &str,
    bytes: &[u8],
    origins: &mut HashSet<String>,
) -> Result<Record> {
    let record = link(
        expanded,
        parent,
        name,
        digest(bytes),
        bytes.len() as u64,
        origins,
    )?;
    let destination = &record.file.path;
    if destination.exists() {
        if digest(&std::fs::read(destination)?) != record.hash() {
            return Err("archive cache content mismatch".into());
        }
    } else {
        write_bytes(destination, bytes)?;
    }
    Ok(record)
}
fn link(
    expanded: &mut Expanded,
    parent: &Record,
    name: &str,
    hash: String,
    size: u64,
    origins: &mut HashSet<String>,
) -> Result<Record> {
    if expanded.files.len() - expanded.source.files.len() >= MAX_ARCHIVE_MEMBERS {
        return Err("archive member count bound exceeded".into());
    }
    let total = expanded
        .expanded_bytes
        .checked_add(size)
        .ok_or("archive size overflow")?;
    if size > MAX_MEMBER_BYTES || total > MAX_EXPANDED_BYTES {
        return Err("archive extraction bound exceeded".into());
    }
    let parent_origin = parent
        .origin
        .clone()
        .unwrap_or_else(|| parent.file.path.to_string_lossy().into());
    let origin = format!("{parent_origin}!/{name}");
    if !origins.insert(origin.clone()) {
        return Err("archive repeats a logical member path".into());
    }
    let extension = Path::new(name)
        .extension()
        .map(|value| format!(".{}", value.to_string_lossy().to_lowercase()))
        .unwrap_or_else(|| "(none)".into());
    let suffix = if extension.len() <= 16
        && extension
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.')
    {
        extension.as_str()
    } else {
        ".bin"
    };
    let destination = expanded.cache_root.join(format!("{hash}{suffix}"));
    let base = parent.source_uri()?;
    let encoded = url::form_urlencoded::byte_serialize(name.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
        .replace("%2F", "/")
        .replace("%7E", "~")
        .replace('*', "%2A");
    let uri = format!(
        "{base}{}member={encoded}",
        if base.contains('#') { "&" } else { "#" }
    );
    let mut record = parent.clone();
    record.file.path = destination;
    record.file.bytes = Some(size);
    record.file.extension = extension;
    record.file.relative = format!("{}!/{name}", parent.file.relative);
    record.file.content_hash = Some(hash.clone());
    record.file.slug = Some(format!("file:{}:{hash}", digest(origin.as_bytes())));
    record.origin = Some(origin);
    record.container = Some(parent_origin);
    record.uri = Some(uri);
    record.canonical_slug = None;
    record.extraction = None;
    record.extracted_chars = None;
    record.credential_redactions = None;
    expanded.files.push(record.clone());
    expanded.expanded_bytes = total;
    Ok(record)
}
