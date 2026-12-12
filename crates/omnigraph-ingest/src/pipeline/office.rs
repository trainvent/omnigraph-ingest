use super::{MAX_MEMBER_BYTES, MAX_XML_NODES, Result};
use roxmltree::{Document, Node, ParsingOptions};
use std::{fs::File, io::Read, path::Path};

const WORD_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const SHEET_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const TEXT_NS: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";
const TABLE_NS: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
const OFFICE_NS: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";
// A workbook can list one worksheet many times, and its cells can repeat one shared
// string, so a small file can expand far past its members. Bound both.
const MAX_WORKBOOK_READ_BYTES: u64 = 4 * MAX_MEMBER_BYTES;
const WORKBOOK_TEXT_BOUND: &str = "workbook text exceeds extraction bound";

/// Add `bytes` of workbook output to `written`, refusing once the text would pass the
/// bound `document` applies, so it is never built past it.
fn account_text(written: &mut u64, bytes: usize) -> Result<()> {
    *written += bytes as u64;
    if *written > MAX_MEMBER_BYTES {
        return Err(WORKBOOK_TEXT_BOUND.into());
    }
    Ok(())
}

pub fn xml(text: &str) -> Result<Document<'_>> {
    Ok(Document::parse_with_options(
        text,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_XML_NODES,
            ..ParsingOptions::default()
        },
    )?)
}
pub fn text(node: Node<'_, '_>) -> String {
    node.descendants()
        .filter(|node| node.is_text())
        .filter_map(|node| node.text())
        .collect()
}
pub fn member(archive: &mut zip::ZipArchive<File>, name: &str) -> Result<Vec<u8>> {
    let mut entry = archive.by_name(name)?;
    if entry.size() > MAX_MEMBER_BYTES {
        return Err("Office member exceeds extraction bound".into());
    }
    let mut bytes = Vec::new();
    (&mut entry)
        .take(MAX_MEMBER_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MEMBER_BYTES {
        return Err("Office member exceeds extraction bound".into());
    }
    Ok(bytes)
}
pub fn member_text(archive: &mut zip::ZipArchive<File>, name: &str) -> Result<String> {
    let bytes = member(archive, name)?;
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(&bytes) {
        return Ok(encoding.decode(&bytes[bom..]).0.into_owned());
    }
    Ok(String::from_utf8(bytes)?)
}
fn relationship_target(target: &str) -> Result<String> {
    let mut parts = if target.starts_with('/') {
        vec![]
    } else {
        vec!["xl"]
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err("workbook relationship escapes archive".into());
                }
            }
            other => parts.push(other),
        }
    }
    Ok(parts.join("/"))
}

pub fn extract(path: &Path, extension: &str) -> Result<String> {
    let mut archive = zip::ZipArchive::new(File::open(path)?)?;
    if extension == ".docx" {
        let source = member_text(&mut archive, "word/document.xml")?;
        let document = xml(&source)?;
        return Ok(document
            .descendants()
            .filter(|node| node.has_tag_name((WORD_NS, "p")))
            .map(text)
            .collect::<Vec<_>>()
            .join("\n"));
    }
    if extension == ".xlsx" {
        let mut strings = vec![];
        if archive
            .file_names()
            .collect::<std::result::Result<Vec<_>, _>>()?
            .iter()
            .any(|name| name == "xl/sharedStrings.xml")
        {
            let source = member_text(&mut archive, "xl/sharedStrings.xml")?;
            strings = xml(&source)?
                .descendants()
                .filter(|node| node.has_tag_name((SHEET_NS, "si")))
                .map(text)
                .collect();
        }
        let workbook = member_text(&mut archive, "xl/workbook.xml")?;
        let rels = member_text(&mut archive, "xl/_rels/workbook.xml.rels")?;
        let document = xml(&workbook)?;
        let relationships = xml(&rels)?;
        let mut output = vec![];
        let (mut read, mut written) = (0u64, 0u64);
        for sheet in document
            .descendants()
            .filter(|node| node.has_tag_name((SHEET_NS, "sheet")))
        {
            let id = sheet
                .attribute((REL_NS, "id"))
                .ok_or("sheet has no relationship")?;
            let relation = relationships
                .descendants()
                .find(|node| {
                    node.is_element()
                        && node.tag_name().name() == "Relationship"
                        && node.attribute("Id") == Some(id)
                })
                .ok_or("sheet relationship not found")?;
            if relation.attribute("TargetMode") == Some("External") {
                return Err("external workbook sheet refused".into());
            }
            let target =
                relationship_target(relation.attribute("Target").ok_or("sheet has no target")?)?;
            let source = member_text(&mut archive, &target)?;
            read += source.len() as u64;
            if read > MAX_WORKBOOK_READ_BYTES {
                return Err("workbook sheets exceed extraction read bound".into());
            }
            let sheet_doc = xml(&source)?;
            let header = format!("Sheet: {}", sheet.attribute("name").unwrap_or(&target));
            account_text(&mut written, usize::from(!output.is_empty()) + header.len())?;
            output.push(header);
            for row in sheet_doc
                .descendants()
                .filter(|node| node.has_tag_name((SHEET_NS, "row")))
            {
                let mut cells = vec![];
                for cell in row
                    .children()
                    .filter(|node| node.has_tag_name((SHEET_NS, "c")))
                {
                    let mut value = cell
                        .children()
                        .find(|node| node.has_tag_name((SHEET_NS, "v")))
                        .map(text)
                        .unwrap_or_default();
                    if cell.attribute("t") == Some("s") && !value.is_empty() {
                        value = strings
                            .get(value.parse::<usize>()?)
                            .ok_or("shared string index out of bounds")?
                            .clone();
                    } else if cell.attribute("t") == Some("inlineStr") {
                        value = cell
                            .children()
                            .find(|node| node.has_tag_name((SHEET_NS, "is")))
                            .map(text)
                            .unwrap_or_default();
                    }
                    let formula = cell
                        .children()
                        .find(|node| node.has_tag_name((SHEET_NS, "f")))
                        .map(text)
                        .unwrap_or_default();
                    if !value.is_empty() || !formula.is_empty() {
                        let reference = cell.attribute("r").unwrap_or("");
                        // Count the whole cell as it will appear: its reference, value,
                        // formula and the separator before it (the row's newline for
                        // the first cell, " | " after that), before building it.
                        let formula_len = if formula.is_empty() {
                            0
                        } else {
                            " [formula: ]".len() + formula.len()
                        };
                        let separator = if cells.is_empty() { 1 } else { 3 };
                        account_text(
                            &mut written,
                            separator + reference.len() + ": ".len() + value.len() + formula_len,
                        )?;
                        cells.push(format!(
                            "{}: {}{}",
                            reference,
                            value,
                            if formula.is_empty() {
                                String::new()
                            } else {
                                format!(" [formula: {formula}]")
                            }
                        ));
                    }
                }
                if !cells.is_empty() {
                    output.push(cells.join(" | "));
                }
            }
        }
        let output = output.join("\n");
        debug_assert_eq!(written, output.len() as u64, "workbook text accounting");
        return Ok(output);
    }
    let source = member_text(&mut archive, "content.xml")?;
    let document = xml(&source)?;
    if extension == ".ods" {
        let mut output = vec![];
        for sheet in document
            .descendants()
            .filter(|node| node.has_tag_name((TABLE_NS, "table")))
        {
            output.push(format!(
                "Sheet: {}",
                sheet.attribute((TABLE_NS, "name")).unwrap_or("")
            ));
            for row in sheet
                .children()
                .filter(|node| node.has_tag_name((TABLE_NS, "table-row")))
            {
                let mut cells = vec![];
                let mut populated = false;
                for cell in row.children().filter(Node::is_element) {
                    let display = cell
                        .descendants()
                        .filter(|node| node.has_tag_name((TEXT_NS, "p")))
                        .map(text)
                        .collect::<Vec<_>>()
                        .join(" ");
                    let value = if display.is_empty() {
                        cell.attribute((OFFICE_NS, "value"))
                            .unwrap_or("")
                            .to_owned()
                    } else {
                        display
                    };
                    let formula = cell.attribute((TABLE_NS, "formula")).unwrap_or("");
                    let repeats = cell
                        .attribute((TABLE_NS, "number-columns-repeated"))
                        .unwrap_or("1")
                        .parse::<u64>()?;
                    if !value.is_empty() || !formula.is_empty() {
                        populated = true;
                        cells.push(format!(
                            "{value}{}{}",
                            if formula.is_empty() {
                                String::new()
                            } else {
                                format!(" [formula: {formula}]")
                            },
                            if repeats > 1 {
                                format!(" [repeated {repeats} columns]")
                            } else {
                                String::new()
                            }
                        ));
                    } else {
                        cells.push(format!(
                            "[empty]{}",
                            if repeats > 1 {
                                format!(" x{repeats}")
                            } else {
                                String::new()
                            }
                        ));
                    }
                }
                if populated {
                    output.push(cells.join(" | "));
                }
            }
        }
        Ok(output.join("\n"))
    } else {
        Ok(document
            .descendants()
            .filter(|node| node.has_tag_name((TEXT_NS, "p")) || node.has_tag_name((TEXT_NS, "h")))
            .map(text)
            .collect::<Vec<_>>()
            .join("\n"))
    }
}
