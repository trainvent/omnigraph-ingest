use super::*;
use omnigraph_ingest_core::policy::{ProjectMap, ProjectRule};
use std::{
    io::{Read, Write},
    process::Command,
    time::{Duration, Instant},
};

fn zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for (name, bytes) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}
fn extracted(extension: &str, content: &[u8]) -> Extraction {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(format!("document{extension}"));
    fs::write(&file, content).unwrap();
    extract::document(&file, extension, None).unwrap()
}
fn text(data: Extraction) -> String {
    data.units
        .iter()
        .map(|unit| unit.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for root in &crate::config::policy().folders {
        fs::create_dir_all(dir.path().join(root)).unwrap();
    }
    dir
}
fn scan(home: &Path) -> PathBuf {
    let policy = crate::config::policy();
    let projects = ProjectMap {
        rules: policy
            .folders
            .iter()
            .map(|root| ProjectRule {
                prefix: home.join(root),
                slug: "example".into(),
                name: "Example".into(),
            })
            .collect(),
    };
    let manifest = Manifest::capture(home, projects, policy);
    let path = home.join("scan.json");
    write_json(&path, &manifest).unwrap();
    path
}
fn prepare(home: &Path) -> ImportManifest {
    let scan = scan(home);
    let output = home.join("output");
    archive::expand(&scan, &output, None).unwrap();
    extract::all(
        &output.join("expanded-inventory.json"),
        &output,
        None,
        false,
        false,
        None,
    )
    .unwrap();
    batch::build(&output, None).unwrap();
    read_json(&output.join("manifest.json")).unwrap()
}

#[test]
fn text_html_email_svg_dxf_and_unknown_formats() {
    assert_eq!(text(extracted(".txt", b"caf\xe9")), "café");
    assert_eq!(
        text(extracted(".md", "\u{feff}Grüße\0".as_bytes())),
        "Grüße"
    );
    for extension in [".csv", ".py", ".json"] {
        assert_eq!(text(extracted(extension, b"sample")), "sample");
    }
    let html = text(extracted(
        ".html",
        b"<html><script>secret</script><style>hidden</style><p>A &amp; B</p><p>C</p></html>",
    ));
    assert!(
        html.contains("A & B")
            && html.contains('C')
            && !html.contains("secret")
            && !html.contains("hidden")
    );
    assert_eq!(
        text(extracted(
            ".svg",
            b"<svg xmlns='http://www.w3.org/2000/svg'><title>Map</title><text>Label</text></svg>"
        )),
        "Map\nLabel"
    );
    assert_eq!(
        text(extracted(
            ".dxf",
            b"0\nTEXT\n1\nLabel\n3\nContinued\n0\nEND\n"
        )),
        "Label\nContinued"
    );
    let mail = text(extracted(".eml", b"Subject: =?utf-8?Q?Gr=C3=BC=C3=9Fe?=\r\nFrom: a@example.com\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello"));
    assert!(
        mail.contains("Subject: Grüße") && mail.contains("Hello") && mail.contains("a@example.com")
    );
    let secret = extracted(".eml", b"Subject: Your verification code\r\n\r\n123456");
    assert_eq!(secret.method, "metadata_only");
    assert!(secret.units.is_empty());
    assert_eq!(extracted(".bin", b"binary").method, "metadata_only");
    assert_eq!(extracted(".txt", b" \n").method, "empty");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("README");
    fs::write(&file, "Notes").unwrap();
    assert_eq!(
        text(extract::document(&file, "(none)", None).unwrap()),
        "Notes"
    );
}

#[test]
fn office_formats_preserve_paragraphs_values_formulas_and_sheet_relationships() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file.docx");
    zip(&file, &[("word/document.xml", b"<w:document xmlns:w='http://schemas.openxmlformats.org/wordprocessingml/2006/main'><w:p><w:r><w:t>First</w:t></w:r></w:p><w:p><w:r><w:t>Second</w:t></w:r></w:p></w:document>")]);
    assert_eq!(
        text(extract::document(&file, ".docx", None).unwrap()),
        "First\nSecond"
    );
    let file = dir.path().join("file.xlsx");
    zip(&file, &[
        ("xl/workbook.xml", b"<workbook xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main' xmlns:r='http://schemas.openxmlformats.org/officeDocument/2006/relationships'><sheets><sheet name='Budget' r:id='r42'/></sheets></workbook>"),
        ("xl/_rels/workbook.xml.rels", b"<Relationships><Relationship Id='r42' Target='worksheets/not-sheet1.xml'/></Relationships>"),
        ("xl/sharedStrings.xml", b"<sst xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><si><t>Revenue</t></si></sst>"),
        ("xl/worksheets/not-sheet1.xml", b"<worksheet xmlns='http://schemas.openxmlformats.org/spreadsheetml/2006/main'><sheetData><row><c r='A1' t='s'><v>0</v></c><c r='B1'><f>2+3</f><v>5</v></c><c r='C1' t='inlineStr'><is><t>Inline</t></is></c></row></sheetData></worksheet>")
    ]);
    let value = text(extract::document(&file, ".xlsx", None).unwrap());
    for expected in [
        "Sheet: Budget",
        "A1: Revenue",
        "B1: 5 [formula: 2+3]",
        "C1: Inline",
    ] {
        assert!(value.contains(expected), "{value}");
    }
    let content = br#"<office:document-content xmlns:office='urn:oasis:names:tc:opendocument:xmlns:office:1.0' xmlns:text='urn:oasis:names:tc:opendocument:xmlns:text:1.0' xmlns:table='urn:oasis:names:tc:opendocument:xmlns:table:1.0'><table:table table:name='Costs'><table:table-row><table:table-cell office:value='5' table:formula='of:=2+3'/><table:table-cell table:number-columns-repeated='3'><text:p>Text</text:p></table:table-cell></table:table-row></table:table></office:document-content>"#;
    for extension in [".ods", ".odt", ".odg"] {
        let file = dir.path().join(format!("file{extension}"));
        zip(&file, &[("content.xml", content)]);
        let value = text(extract::document(&file, extension, None).unwrap());
        assert!(value.contains("Text"));
        if extension == ".ods" {
            assert!(
                value.contains("Sheet: Costs")
                    && value.contains("5 [formula: of:=2+3]")
                    && value.contains("repeated 3 columns")
            );
        }
    }
    assert!(office::xml("<!DOCTYPE x [<!ENTITY a 'test'>]><x>&a;</x>").is_err());
}

#[test]
fn authentication_email_with_generic_subject_omits_body() {
    let message = b"Subject: Confirm Your Signup\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nYour one-time password is:\r\n\r\n12345678\r\n\r\nEnter this code to finish signing up.";
    let data = extracted(".eml", message);
    assert_eq!(data.method, "metadata_only");
    assert!(data.units.is_empty());
}

#[test]
fn authentication_body_html_links_and_ordinary_mail() {
    for (content_type, body) in [
        ("text/plain", "Your security code is: 123456"),
        ("text/html", "<p>Your security code is:</p><p>123456</p>"),
        (
            "text/html",
            "<p>Your security</p><p>code is:</p><p>123456</p>",
        ),
    ] {
        let message = format!(
            "Subject: Welcome\r\nContent-Type: {content_type}; charset=utf-8\r\n\r\n{body}"
        );
        assert!(extracted(".eml", message.as_bytes()).units.is_empty());
    }
    let ordinary =
        b"Subject: Invoice\r\n\r\nInvoice code 123456; we discussed one-time password support.";
    assert!(text(extracted(".eml", ordinary)).contains("Invoice code 123456"));
    for parameter in [
        "code=1234",
        "newuseremail=synthetic-token",
        "reset_token=synthetic-token",
    ] {
        let (safe, count) = redact::text(&format!("https://example.test/confirm?{parameter}"));
        assert_eq!(count, 1);
        assert!(!safe.contains(parameter));
    }
}

#[test]
fn cached_authentication_mail_cannot_reenter_batches() {
    let home = workspace();
    let message = b"Subject: Confirm Your Signup\r\n\r\nYour one-time password is: 12345678";
    zip(
        &home.path().join("Company/mail.zip"),
        &[("signup.eml", message)],
    );
    let manifest = prepare(home.path());
    let record = manifest
        .files
        .iter()
        .find(|r| r.file.extension == ".eml")
        .unwrap();
    let output = home.path().join("output");
    let cache = output
        .join("extracted")
        .join(format!("{}.json", record.hash()));
    let unsafe_cache = Extraction {
        units: vec![Unit {
            text: String::from_utf8_lossy(message).into_owned(),
            page: None,
        }],
        method: "text".into(),
        credential_redactions: 0,
        error: None,
    };
    write_json(&cache, &unsafe_cache).unwrap();
    fs::remove_dir_all(output.join("batches")).unwrap();
    if output.join(UNCHECKED_TASKS).exists() {
        fs::remove_file(output.join(UNCHECKED_TASKS)).unwrap();
    }
    batch::build(&output, None).unwrap();
    for entry in fs::read_dir(output.join("batches")).unwrap() {
        assert!(
            !fs::read_to_string(entry.unwrap().path())
                .unwrap()
                .contains("12345678")
        );
    }
    extract::all(
        &output.join("expanded-inventory.json"),
        &output,
        None,
        false,
        false,
        None,
    )
    .unwrap();
    let sanitized: Extraction = read_json(&cache).unwrap();
    assert!(sanitized.units.is_empty());
    assert_eq!(sanitized.method, "metadata_only");
}

#[test]
fn cached_credential_attachments_require_fresh_expansion() {
    let home = workspace();
    let message = b"Subject: report\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nOrdinary report\r\n--x\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=report.txt\r\n\r\nOrdinary attachment\r\n--x--\r\n";
    fs::write(home.path().join("Company/report.eml"), message).unwrap();
    let manifest = prepare(home.path());
    let record = manifest
        .files
        .iter()
        .find(|r| r.file.extension == ".eml")
        .unwrap();
    let output = home.path().join("output");
    write_json(
        &output
            .join("extracted")
            .join(format!("{}.json", record.hash())),
        &Extraction {
            units: vec![Unit {
                text: "Subject: Confirm Your Signup\nYour one-time password is: 12345678".into(),
                page: None,
            }],
            method: "text".into(),
            credential_redactions: 0,
            error: None,
        },
    )
    .unwrap();
    fs::remove_dir_all(output.join("batches")).unwrap();
    assert!(
        batch::build(&output, None)
            .unwrap_err()
            .to_string()
            .contains("credential-email attachments")
    );
    assert!(!output.join("batches").exists());
}

#[test]
fn private_artifacts_redaction_and_ocr_confidence() {
    let value =
        "sk_live_abcdefghijklmnopqrstuvwxyz AKIAABCDEFGHIJKLMNOP https://x/?token=abcdefghijk";
    let data = extracted(".txt", value.as_bytes());
    assert_eq!(data.credential_redactions, 3);
    assert!(!text(data).contains("abcdefghijk"));
    let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n5\t1\t1\t1\t2\t1\t0\t0\t0\t0\t95\tLater\n5\t1\t1\t1\t1\t1\t0\t0\t0\t0\t75\tFirst\n5\t1\t1\t1\t1\t2\t0\t0\t0\t0\t74\tDiscard\n";
    assert_eq!(extract::parse_ocr(tsv).unwrap(), "First\nLater");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("private/report.json");
    write_json(&file, &json!({"example":1})).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(file.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
}

#[test]
fn external_process_timeout_kills_descendants_and_output_is_bounded() {
    let start = Instant::now();
    let error = process::run_with_timeout(
        Command::new("sh").args(["-c", "sleep 30 & wait"]),
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(error.to_string().contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(3));
    let error =
        process::run(Command::new("sh").args(["-c", "head -c 1100000 /dev/zero >&2"])).unwrap_err();
    assert!(error.to_string().contains("bound"));
    assert!(process::run(Command::new("sh").args(["-c", "exit 7"])).is_err());
}

#[test]
fn nested_archives_and_mime_members_keep_stable_locators_and_exclusions() {
    let home = workspace();
    let root = home.path().join("Company");
    let inner = home.path().join("inner.zip");
    zip(&inner, &[("hello ~*.txt", b"nested")]);
    zip(
        &root.join("bundle.zip"),
        &[
            ("inner.zip", &fs::read(inner).unwrap()),
            ("../escape.txt", b"no"),
            ("folder/SANDbox/demo.txt", b"no"),
            (".hidden/file.txt", b"no"),
            ("private.pem", b"no"),
            ("run.exe", b"no"),
        ],
    );
    fs::write(root.join("mail.eml"), b"Subject: report\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nBody\r\n--x\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=note.txt\r\nContent-Transfer-Encoding: base64\r\n\r\nYXR0YWNoZWQ=\r\n--x--\r\n").unwrap();
    let expanded = archive::expand(&scan(home.path()), &home.path().join("output"), None).unwrap();
    assert_eq!(expanded.files.len(), 5);
    assert_eq!(expanded.archive_exclusions.len(), 5);
    let nested = expanded
        .files
        .iter()
        .find(|r| r.file.relative.ends_with("hello ~*.txt"))
        .unwrap();
    let origin = format!(
        "{}!/inner.zip!/hello ~*.txt",
        root.join("bundle.zip").display()
    );
    assert_eq!(
        nested.slug(),
        format!("file:{}:{}", digest(origin.as_bytes()), digest(b"nested"))
    );
    assert!(
        nested
            .source_uri()
            .unwrap()
            .ends_with("#member=inner.zip&member=hello%20~%2A.txt")
    );
    assert!(
        expanded
            .files
            .iter()
            .any(|r| r.hash() == digest(b"attached"))
    );
    validate_expanded(&expanded).unwrap();
    let mut incomplete = expanded.clone();
    incomplete.files.remove(0);
    assert!(validate_expanded(&incomplete).is_err());
}

#[test]
fn archive_depth_and_member_size_bounds_are_enforced() {
    let home = workspace();
    let file = home.path().join("Company/huge.zip");
    let mut archive = zip::ZipWriter::new(fs::File::create(&file).unwrap());
    archive
        .start_file(
            "huge.txt",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
    std::io::copy(
        &mut std::io::repeat(0).take(MAX_MEMBER_BYTES + 1),
        &mut archive,
    )
    .unwrap();
    archive.finish().unwrap();
    assert!(
        archive::expand(&scan(home.path()), &home.path().join("oversize"), None)
            .err()
            .unwrap()
            .to_string()
            .contains("bound")
    );
    fs::remove_file(file).unwrap();
    let inner = home.path().join("inner.zip");
    zip(&inner, &[("note.txt", b"deep")]);
    for _ in 0..MAX_DEPTH {
        let bytes = fs::read(&inner).unwrap();
        zip(&inner, &[("inner.zip", &bytes)]);
    }
    fs::copy(inner, home.path().join("Company/nested.zip")).unwrap();
    assert!(
        archive::expand(&scan(home.path()), &home.path().join("depth"), None)
            .err()
            .unwrap()
            .to_string()
            .contains("depth")
    );
}

#[test]
fn preparation_deduplicates_passages_and_refuses_incomplete_or_changed_inputs() {
    let home = workspace();
    let root = home.path().join("Company");
    let source = b"Last updated: 1 December 2026\n- [ ] Ship feature\n";
    fs::write(root.join("one.md"), source).unwrap();
    fs::write(root.join("two.md"), source).unwrap();
    let manifest = prepare(home.path());
    let expected: Value = read_json(&home.path().join("output/expected.json")).unwrap();
    assert_eq!(expected["sources"], 2);
    assert_eq!(expected["unique_contents"], 1);
    assert_eq!(expected["passages"], 1);
    assert_eq!(expected["reported_tasks"], 1);
    let rows = fs::read_to_string(home.path().join("output/batches/000-sources.jsonl")).unwrap();
    assert_eq!(
        rows.lines()
            .filter(|line| line.contains("SourceCopyOf"))
            .count(),
        1
    );
    let rows = fs::read_to_string(home.path().join("output").join(UNCHECKED_TASKS)).unwrap();
    assert!(rows.contains("unverified") && rows.contains("2026-12-01"));
    validate_import(&manifest, None).unwrap();
    let mut incomplete = manifest.clone();
    incomplete.files.pop();
    assert!(validate_import(&incomplete, None).is_err());
    fs::write(root.join("one.md"), b"changed").unwrap();
    assert!(validate_import(&manifest, None).is_err());
    assert!(batch::build(&home.path().join("output"), None).is_err());
}

#[test]
fn cleanup_relinks_current_versions_preserves_curated_gone_sources_and_deletes_only_orphans() {
    let home = workspace();
    fs::write(home.path().join("Company/current.md"), b"current").unwrap();
    let manifest = prepare(home.path());
    let current = &manifest.files[0];
    let location = current.slug().split(':').nth(1).unwrap();
    let old = format!("file:{location}:{}", digest(b"previous"));
    let moved = format!("file:{}:{}", digest(b"old-location"), current.hash());
    let gone = format!("file:{}:{}", digest(b"gone"), digest(b"gone"));
    let orphan = format!("file:{}:{}", digest(b"orphan"), digest(b"orphan"));
    let canonical = format!("file:{}:{}", digest(b"canonical"), digest(b"canonical"));
    let mut sources = vec![json!({"s.slug":current.slug(),"s.uri":current.source_uri().unwrap()})];
    sources.extend([&old,&moved,&gone,&orphan,&canonical].map(|key| json!({"s.slug":key,"s.uri":format!("file://{}/Company/{}.md",home.path().display(),digest(key.as_bytes()))})));
    let decisions = json!({"rows":[{"owner":"d1","source":old},{"owner":"d2","source":moved},{"owner":"d3","source":gone}]});
    let tasks = json!({"rows":[{"owner":"t1","status":"unverified","source":orphan},{"owner":"t2","status":"unverified","source":orphan},{"owner":"t2","status":"unverified","source":current.slug()},{"owner":"t3","status":"done","source":gone}]});
    let copies = json!({"rows":[{"copy":gone,"canonical":canonical}]});
    let source_rows = json!({"rows":sources,"graph_commit_id":"snapshot"});
    let plan = prune::build_plan(&manifest, &source_rows, &decisions, &tasks, &copies).unwrap();
    assert_eq!(plan["relink"].as_array().unwrap().len(), 2);
    assert_eq!(plan["mark_gone"].as_array().unwrap().len(), 2);
    assert_eq!(plan["delete_tasks"], json!(["t1"]));
    assert!(
        plan["delete_sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["slug"] == orphan)
    );
    assert!(
        prune::build_plan(&manifest, &json!({"rows":[]}), &decisions, &tasks, &copies).is_err()
    );
    assert!(
        prune::run(
            Path::new("absent"),
            "main",
            "agent",
            Path::new("unused"),
            true,
            None
        )
        .unwrap_err()
        .to_string()
        .contains("review/")
    );
}

#[test]
fn stored_deflate_bzip2_and_lzma_zip_members_are_readable() {
    for method in [
        zip::CompressionMethod::Stored,
        zip::CompressionMethod::Deflated,
        zip::CompressionMethod::Bzip2,
    ] {
        let home = workspace();
        let file = home.path().join("Company/compressed.zip");
        let mut writer = zip::ZipWriter::new(fs::File::create(file).unwrap());
        writer
            .start_file(
                "note.txt",
                zip::write::SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
        writer.write_all(b"compressed fixture").unwrap();
        writer.finish().unwrap();
        let expanded =
            archive::expand(&scan(home.path()), &home.path().join("output"), None).unwrap();
        assert_eq!(expanded.files.len(), 2);
        assert_eq!(
            fs::read(&expanded.files[1].file.path).unwrap(),
            b"compressed fixture"
        );
    }
    let home = workspace();
    fs::write(
        home.path().join("Company/lzma.zip"),
        include_bytes!("../../tests/fixtures/lzma.zip"),
    )
    .unwrap();
    let expanded = archive::expand(&scan(home.path()), &home.path().join("output"), None).unwrap();
    assert_eq!(
        fs::read(&expanded.files[1].file.path).unwrap(),
        b"LZMA archive fixture"
    );
}

#[test]
fn attached_messages_expand_but_credential_mail_attachments_do_not() {
    let home = workspace();
    let message = b"Subject: report\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nBody\r\n--x\r\nContent-Type: message/rfc822\r\nContent-Disposition: attachment; filename=forwarded\r\n\r\nSubject: Nested report\r\nContent-Type: text/plain\r\n\r\nNested body\r\n--x--\r\n";
    fs::write(home.path().join("Company/report.eml"), message).unwrap();
    fs::write(
        home.path().join("Company/code-mail.eml"),
        String::from_utf8_lossy(message)
            .replacen("Subject: report", "Subject: Welcome", 1)
            .replacen("\r\nBody\r\n", "\r\nYour security code is: 123456\r\n", 1),
    )
    .unwrap();
    let expanded = archive::expand(&scan(home.path()), &home.path().join("output"), None).unwrap();
    assert_eq!(expanded.files.len(), 3);
    let attached = expanded.files.iter().find(|r| r.origin.is_some()).unwrap();
    assert!(
        attached
            .file
            .relative
            .ends_with("report.eml!/forwarded.eml")
    );
    assert!(
        text(extract::document(&attached.file.path, ".eml", None).unwrap()).contains("Nested body")
    );
    assert_eq!(expanded.archive_exclusions.len(), 1);
}

#[test]
fn workflow_metadata_is_isolated_and_top_level_config_remains_strict() {
    let dir = workspace();
    let path = dir.path().join("config.json");
    let value = json!({"target":"local","graph":"knowledge","policy":crate::config::policy(),
        "workflow":{"target":"other","policy":"ignored"}});
    write_json(&path, &value).unwrap();
    let config: crate::config::Config = omnigraph_ingest_core::policy::read_config(&path).unwrap();
    assert_eq!(config.target, "local");
    assert_eq!(
        config.policy.fingerprint(),
        crate::config::policy().fingerprint()
    );
    for (field, invalid) in [("workflows", json!({})), ("workflow", json!("invalid"))] {
        let mut bad = value.clone();
        bad[field] = invalid;
        write_json(&path, &bad).unwrap();
        assert!(
            omnigraph_ingest_core::policy::read_config::<crate::config::Config>(&path).is_err()
        );
    }
}

#[test]
fn shared_policy_is_relative_to_config_and_cannot_override_inline_rules() {
    let dir = workspace();
    let policy = crate::config::policy();
    let path = dir.path().join("config.json");
    write_json(&dir.path().join("policy.json"), policy).unwrap();
    let mut value = json!({"target":"local","graph":"knowledge","policy_file":"policy.json"});
    write_json(&path, &value).unwrap();
    let config: crate::config::Config = omnigraph_ingest_core::policy::read_config(&path).unwrap();
    assert_eq!(config.policy.fingerprint(), policy.fingerprint());
    value["policy"] = serde_json::to_value(policy).unwrap();
    write_json(&path, &value).unwrap();
    assert!(omnigraph_ingest_core::policy::read_config::<crate::config::Config>(&path).is_err());
}

#[test]
fn delivery_preserves_cached_tasks_and_archive_members_without_originals() {
    let home = workspace();
    let root = home.path().join("Company");
    let archive = root.join("example.zip");
    zip(
        &archive,
        &[
            ("report.txt", b"fixture"),
            ("nested/secret.key", b"ignored"),
        ],
    );
    let note = root.join("tasks.md");
    fs::write(&note, "- [ ] Review fixture\n").unwrap();
    let original = prepare(home.path());
    let previous = home.path().join("output");
    let delivery = home.path().join("delivery");
    private_dir(&delivery).unwrap();
    fs::rename(&previous, delivery.join("previous")).unwrap();
    let previous = delivery.join("previous");
    let hashes: BTreeMap<_, _> = original
        .files
        .iter()
        .map(|r| {
            (
                r.hash(),
                digest(
                    &fs::read(
                        previous
                            .join("extracted")
                            .join(format!("{}.json", r.hash())),
                    )
                    .unwrap(),
                ),
            )
        })
        .collect();
    write_json(
        &previous.join("index.json"),
        &json!({"files":original.files,"extractions":hashes}),
    )
    .unwrap();
    let target = home.path().join("server");
    let scan = home.path().join("scan.json");
    fs::remove_dir_all(&root).unwrap();
    let d = delivery::Delivery::open(&delivery).unwrap();
    archive::expand(&scan, &target, Some(&d)).unwrap();
    let expanded = target.join("expanded-inventory.json");
    extract::all(&expanded, &target, None, false, false, Some(&d)).unwrap();
    batch::build(&target, Some(&d)).unwrap();
    for file in ["expected.json", UNCHECKED_TASKS] {
        assert_eq!(
            fs::read(previous.join(file)).unwrap(),
            fs::read(target.join(file)).unwrap()
        );
    }
    let h = original.files[0].hash();
    fs::write(previous.join("extracted").join(format!("{h}.json")), b"{}").unwrap();
    assert!(extract::all(&expanded, &target, None, false, false, Some(&d)).is_err());
}

#[test]
fn old_history_requires_verified_inputs_and_never_qualifies_as_a_live_scan() {
    let home = workspace();
    let note = home.path().join("Company/note.md");
    fs::write(&note, "- [ ] Check archived version").unwrap();
    let original = prepare(home.path());
    let history = home.path().join("output");
    let file = &original.files[0];
    let cached = history
        .join("extracted")
        .join(format!("{}.json", file.hash()));
    let index = history.join("index.json");
    write_json(
        &index,
        &json!({"files":original.files,
        "extractions":{(file.hash()):digest(&fs::read(&cached).unwrap())}}),
    )
    .unwrap();
    let pinned = digest(&fs::read(&index).unwrap());
    let mut scan = original.expanded.source.clone();
    let elapsed = 37 * 3_600_000;
    scan.scan_started_at_unix_ms -= elapsed;
    scan.scan_finished_at_unix_ms -= elapsed;
    let input = history.join("scan.json");
    write_json(&input, &scan).unwrap();
    let prior = fs::read(&input).unwrap();
    fs::write(&note, "next version").unwrap();
    let comparison = home.path().join("comparison");
    assert!(validate_source(&scan).is_err());
    assert!(delivery::verify_history(&history, "wrong", &comparison).is_err());
    delivery::verify_history(&history, &pinned, &comparison).unwrap();
    assert_eq!(prior, fs::read(&input).unwrap());
    assert!(!comparison.join("manifest.json").exists());
    for name in [
        "expected.json",
        UNCHECKED_TASKS,
        "batches/001-passages.jsonl",
    ] {
        assert_eq!(
            fs::read(history.join(name)).unwrap(),
            fs::read(comparison.join(name)).unwrap()
        );
    }
    let invalid = home.path().join("invalid");
    scan.files[0].bytes = Some(0);
    write_json(&input, &scan).unwrap();
    assert!(delivery::verify_history(&history, &pinned, &invalid).is_err());
    fs::write(&input, prior).unwrap();
    fs::write(cached, b"{}").unwrap();
    assert!(delivery::verify_history(&history, &pinned, &invalid).is_err());
    assert!(!invalid.join("batches").exists());
}
