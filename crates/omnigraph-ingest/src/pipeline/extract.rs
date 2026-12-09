use super::{
    Expanded, Extraction, ImportManifest, MAX_MEMBER_BYTES, Result, Unit, office, private_dir,
    process, read_json, redact, validate_expanded, verify, write_json,
};
use mail_parser::{HeaderForm, MessageParser};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::Path,
    process::Command,
};

const MIN_PDF_TEXT_CHARS: usize = 30;
const MIN_OCR_CONFIDENCE: f64 = 75.0;
// One document runs at most this many OCR passes (scanned PDF pages plus
// embedded office images). Each pass renders and runs tesseract under the
// process timeout, so without a cap a file of many near-empty pages or
// embedded images keeps the machine busy for an unbounded time.
pub(super) const MAX_OCR_PAGES: usize = 2000;
const IMAGE_FORMATS: &[&str] = &[".png", ".jpg", ".jpeg", ".webp", ".jpg777"];
const TEXT_FORMATS: &[&str] = &[".md", ".txt", ".csv", ".py", ".json"];
const OFFICE_FORMATS: &[&str] = &[".odt", ".ods", ".odg", ".docx", ".xlsx"];

pub fn credential_message(message: &mail_parser::Message<'_>) -> bool {
    let subject = message.subject().unwrap_or("");
    redact::credential_email(subject, &message.body_text(0).unwrap_or_default())
        || redact::credential_email(subject, &html(&message.body_html(0).unwrap_or_default()))
}

pub fn sanitize(data: &mut Extraction, extension: &str) {
    if extension == ".eml"
        && data
            .units
            .iter()
            .any(|unit| redact::cached_credential_email(&unit.text))
    {
        data.units.clear();
        data.method = "metadata_only".into();
        data.credential_redactions += 1;
    }
    for unit in &mut data.units {
        let (text, count) = redact::text(&unit.text);
        unit.text = text;
        data.credential_redactions += count;
    }
    data.units.retain(|unit| !unit.text.is_empty());
}

pub fn all(
    input: &Path,
    output: &Path,
    ocr_root: Option<&Path>,
    retry_empty: bool,
    retry_metadata: bool,
) -> Result<()> {
    let expanded: Expanded = read_json(input)?;
    validate_expanded(&expanded)?;
    private_dir(output)?;
    let cache = output.join("extracted");
    private_dir(&cache)?;
    let mut files = expanded.files.clone();
    let mut canonical = BTreeMap::new();
    let mut results = BTreeMap::new();
    for record in &files {
        verify(record)?;
        canonical
            .entry(record.hash().to_owned())
            .or_insert_with(|| record.slug().to_owned());
        if results.contains_key(record.hash()) {
            continue;
        }
        let destination = cache.join(format!("{}.json", record.hash()));
        let prior = if destination.exists() {
            Some(read_json::<Extraction>(&destination)?)
        } else {
            None
        };
        let redo = prior.as_ref().is_none_or(|old| {
            old.method == "failed"
                || retry_empty && old.method == "empty"
                || retry_metadata && old.method == "metadata_only"
        });
        let mut data = if redo {
            match document(&record.file.path, &record.file.extension, ocr_root) {
                Ok(data) => data,
                Err(error) => Extraction {
                    units: vec![],
                    method: "failed".into(),
                    credential_redactions: 0,
                    error: Some(error.to_string()),
                },
            }
        } else {
            prior.expect("cache exists")
        };
        sanitize(&mut data, &record.file.extension);
        write_json(&destination, &data)?;
        results.insert(record.hash().to_owned(), data);
        verify(record)?;
    }
    let mut methods = BTreeMap::<String, usize>::new();
    for record in &mut files {
        let data = &results[record.hash()];
        record.canonical_slug = Some(canonical[record.hash()].clone());
        record.extraction = Some(data.method.clone());
        record.extracted_chars = Some(
            data.units
                .iter()
                .map(|unit| unit.text.chars().count())
                .sum(),
        );
        record.credential_redactions = Some(data.credential_redactions);
        *methods.entry(data.method.clone()).or_default() += 1;
    }
    let destination = output.join("manifest.json");
    let captured_at = if destination.exists() {
        read_json::<ImportManifest>(&destination)?.captured_at
    } else {
        super::now_string()
    };
    let manifest = ImportManifest {
        captured_at,
        expanded,
        files,
    };
    write_json(&destination, &manifest)?;
    println!(
        "{}",
        json!({"files":manifest.files.len(),"unique_contents":results.len(),"extraction":methods})
    );
    if results.values().any(|data| data.method == "failed") {
        return Err(
            "some sources failed extraction; inspect the private cache before building batches"
                .into(),
        );
    }
    Ok(())
}

fn bounded_read(path: &Path) -> Result<Vec<u8>> {
    if fs::metadata(path)?.len() > MAX_MEMBER_BYTES {
        return Err("document exceeds extraction read bound".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_MEMBER_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MEMBER_BYTES {
        return Err("document exceeds extraction read bound".into());
    }
    Ok(bytes)
}
fn plain(bytes: &[u8]) -> Result<String> {
    match std::str::from_utf8(bytes) {
        Ok(value) => Ok(value.trim_start_matches('\u{feff}').to_owned()),
        Err(_) => {
            let (value, _, errors) = encoding_rs::WINDOWS_1252.decode(bytes);
            if errors {
                return Err("invalid text encoding".into());
            }
            Ok(value.into_owned())
        }
    }
}
pub fn html(input: &str) -> String {
    let document = scraper::Html::parse_document(input);
    let mut output = String::new();
    for node in document.tree.root().descendants() {
        if node.ancestors().any(|parent|matches!(parent.value(),scraper::node::Node::Element(element) if ["script","style"].contains(&element.name()))) {continue;}
        match node.value() {
            scraper::node::Node::Text(value) => output.push_str(value),
            scraper::node::Node::Element(element)
                if ["p", "br", "li", "tr", "h1", "h2", "h3"].contains(&element.name()) =>
            {
                output.push('\n')
            }
            _ => {}
        }
    }
    output
}
pub fn ocr(path: &Path, root: Option<&Path>) -> Result<String> {
    let mut command = Command::new(
        root.map(|root| root.join("usr/bin/tesseract"))
            .unwrap_or_else(|| "tesseract".into()),
    );
    if let Some(root) = root {
        command.env("LD_LIBRARY_PATH", root.join("usr/lib/x86_64-linux-gnu"));
        command.env(
            "TESSDATA_PREFIX",
            root.join("usr/share/tesseract-ocr/5/tessdata"),
        );
    }
    command.env("OMP_THREAD_LIMIT", "1").arg(path).args([
        "stdout",
        "-l",
        &crate::config::get().ocr_languages,
        "--psm",
        "11",
        "tsv",
    ]);
    let output = String::from_utf8(process::run(&mut command)?)?;
    parse_ocr(&output)
}
pub fn parse_ocr(output: &str) -> Result<String> {
    let mut lines = BTreeMap::<(u32, u32, u32, u32), Vec<String>>::new();
    for line in output.lines().skip(1) {
        let columns: Vec<_> = line.splitn(12, '\t').collect();
        if columns.len() != 12 {
            continue;
        }
        if columns[10].parse::<f64>().unwrap_or(-1.0) >= MIN_OCR_CONFIDENCE
            && !columns[11].trim().is_empty()
        {
            lines
                .entry((
                    columns[1].parse()?,
                    columns[2].parse()?,
                    columns[3].parse()?,
                    columns[4].parse()?,
                ))
                .or_default()
                .push(columns[11].trim().into());
        }
    }
    Ok(lines
        .values()
        .map(|words| words.join(" "))
        .collect::<Vec<_>>()
        .join("\n"))
}

pub fn document(path: &Path, declared: &str, ocr_root: Option<&Path>) -> Result<Extraction> {
    let mut header = vec![0; 512];
    let read = File::open(path)?.read(&mut header)?;
    header.truncate(read);
    let lower = String::from_utf8_lossy(&header).trim_start().to_lowercase();
    let extension = if lower.starts_with("%pdf-") {
        ".pdf"
    } else if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        ".html"
    } else if lower.contains("<svg ") || lower.contains("<svg>") {
        ".svg"
    } else if declared == "(none)"
        && path.file_name().is_some_and(|name| {
            ["links", "readme", "license", "licence", "notes"]
                .contains(&name.to_string_lossy().to_lowercase().as_str())
        })
    {
        ".txt"
    } else {
        declared
    };
    let mut units = vec![];
    let mut method = "text";
    if TEXT_FORMATS.contains(&extension) {
        units.push(Unit {
            text: plain(&bounded_read(path)?)?,
            page: None,
        });
    } else if OFFICE_FORMATS.contains(&extension) {
        let text = office::extract(path, extension)?;
        if text.trim().is_empty() && [".odt", ".odg", ".docx"].contains(&extension) {
            let mut archive = zip::ZipArchive::new(File::open(path)?)?;
            let names = archive
                .file_names()
                .collect::<std::result::Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|name| {
                    name.to_lowercase().starts_with("pictures/")
                        || name.to_lowercase().starts_with("word/media/")
                })
                .map(|name| name.into_owned())
                .collect::<Vec<_>>();
            let image_members = names
                .iter()
                .filter(|name| {
                    Path::new(name)
                        .extension()
                        .map(|value| format!(".{}", value.to_string_lossy().to_lowercase()))
                        .is_some_and(|suffix| IMAGE_FORMATS.contains(&suffix.as_str()))
                })
                .count();
            if image_members > MAX_OCR_PAGES {
                return Err("document requires OCR beyond the per-document page limit".into());
            }
            let temporary = tempfile::tempdir()?;
            for name in names {
                let suffix = Path::new(&name)
                    .extension()
                    .map(|value| format!(".{}", value.to_string_lossy().to_lowercase()))
                    .unwrap_or_default();
                if IMAGE_FORMATS.contains(&suffix.as_str()) {
                    let destination = temporary.path().join(format!("embedded{suffix}"));
                    super::write_bytes(&destination, &office::member(&mut archive, &name)?)?;
                    let text = ocr(&destination, ocr_root)?;
                    if !text.trim().is_empty() {
                        units.push(Unit { text, page: None });
                        method = "ocr";
                    }
                }
            }
        } else {
            units.push(Unit { text, page: None });
        }
    } else if extension == ".html" {
        units.push(Unit {
            text: html(&plain(&bounded_read(path)?)?),
            page: None,
        });
    } else if extension == ".eml" {
        let bytes = bounded_read(path)?;
        let mut parser = MessageParser::default();
        for header in ["Subject", "Date", "From", "To", "Cc", "Message-ID"] {
            parser = parser.header(header, HeaderForm::Text);
        }
        let message = parser.parse(&bytes).ok_or("invalid email")?;
        if credential_message(&message) {
            method = "metadata_only";
        } else {
            let mut parts = vec![];
            for header in ["Subject", "Date", "From", "To", "Cc", "Message-ID"] {
                if let Some(value) = message
                    .headers()
                    .value(header)
                    .and_then(|value| value.as_text())
                {
                    parts.push(format!("{header}: {value}"));
                }
            }
            if let Some(body) = message.body_text(0) {
                parts.push(body.into_owned());
            } else if let Some(body) = message.body_html(0) {
                parts.push(html(&body));
            }
            parts.extend(message.attachments().map(|part| {
                format!(
                    "Attachment: {}",
                    part.attachment_name().unwrap_or("unnamed attachment")
                )
            }));
            units.push(Unit {
                text: parts.join("\n"),
                page: None,
            });
        }
    } else if extension == ".svg" {
        let source = plain(&bounded_read(path)?)?;
        let document = office::xml(&source)?;
        units.push(Unit {
            text: document
                .descendants()
                .filter(|node| {
                    node.is_element() && ["text", "title", "desc"].contains(&node.tag_name().name())
                })
                .map(office::text)
                .collect::<Vec<_>>()
                .join("\n"),
            page: None,
        });
    } else if extension == ".dxf" {
        let text = plain(&bounded_read(path)?)?;
        let lines: Vec<_> = text.lines().collect();
        units.push(Unit {
            text: lines
                .as_chunks::<2>()
                .0
                .iter()
                .filter(|pair| ["1", "3"].contains(&pair[0].trim()))
                .map(|pair| pair[1])
                .collect::<Vec<_>>()
                .join("\n"),
            page: None,
        });
    } else if extension == ".pdf" {
        let output = String::from_utf8(process::run(
            Command::new("pdftotext")
                .args(["-layout", "-enc", "UTF-8"])
                .arg(path)
                .arg("-"),
        )?)?;
        let mut pages: Vec<_> = output.split('\u{000c}').collect();
        if pages.last().is_some_and(|text| text.trim().is_empty()) {
            pages.pop();
        }
        let pages_needing_ocr = pages
            .iter()
            .filter(|page| {
                page.chars()
                    .filter(|c| c.is_alphanumeric() || *c == '_')
                    .count()
                    < MIN_PDF_TEXT_CHARS
            })
            .count();
        if pages_needing_ocr > MAX_OCR_PAGES {
            return Err("document requires OCR beyond the per-document page limit".into());
        }
        let temporary = tempfile::tempdir()?;
        for (index, page) in pages.into_iter().enumerate() {
            let mut text = page.to_owned();
            if text
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_')
                .count()
                < MIN_PDF_TEXT_CHARS
            {
                let number = (index + 1).to_string();
                let image = temporary.path().join("page");
                process::run(
                    Command::new("pdftoppm")
                        .args([
                            "-f",
                            &number,
                            "-l",
                            &number,
                            "-r",
                            "150",
                            "-singlefile",
                            "-png",
                        ])
                        .arg(path)
                        .arg(&image),
                )?;
                let recognized = ocr(&image.with_extension("png"), ocr_root)?;
                if recognized.trim().len() > text.trim().len() {
                    text = recognized;
                    method = "ocr";
                }
            }
            units.push(Unit {
                text,
                page: Some((index + 1).try_into()?),
            });
        }
    } else if IMAGE_FORMATS.contains(&extension) {
        units.push(Unit {
            text: ocr(path, ocr_root)?,
            page: None,
        });
        method = "ocr";
    } else {
        method = "metadata_only";
    }
    let mut redactions = 0;
    for unit in &mut units {
        let (text, count) = redact::text(&unit.text);
        unit.text = text;
        redactions += count;
    }
    units.retain(|unit| !unit.text.is_empty());
    let output_bytes: usize = units.iter().map(|unit| unit.text.len()).sum();
    if output_bytes as u64 > MAX_MEMBER_BYTES {
        return Err("extracted text exceeds bound".into());
    }
    if units.is_empty() && method != "metadata_only" {
        method = "empty";
    }
    Ok(Extraction {
        units,
        method: method.into(),
        credential_redactions: redactions,
        error: None,
    })
}
