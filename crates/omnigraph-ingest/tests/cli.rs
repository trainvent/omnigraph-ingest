#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

fn ingest() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_omnigraph-ingest"));
    command.env(
        "OMNIGRAPH_INGEST_CONFIG",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/config.json"),
    );
    command
}

struct Workspace {
    directory: PathBuf,
}
impl Workspace {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!(
            "omnigraph-ingest-cli-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for path in ["Company", "Shared/Company", "Projects", "bin"] {
            fs::create_dir_all(directory.join(path)).unwrap();
        }
        fs::write(
            directory.join("bin/omnigraph"),
            "#!/bin/sh\ncat \"$HOME/snapshot.json\"\n",
        )
        .unwrap();
        fs::set_permissions(
            directory.join("bin/omnigraph"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::write(
            directory.join("snapshot.json"),
            json!({"rows":[],"graph_commit_id":"test-commit"}).to_string(),
        )
        .unwrap();
        fs::write(
            directory.join("projects.json"),
            json!({"rules":[{"prefix":directory.join("Company"),"slug":"example","name":"Example"}]}).to_string(),
        )
        .unwrap();
        Self { directory }
    }
    fn run(&self) -> Output {
        ingest()
            .args(["--all", "--projects"])
            .arg(self.directory.join("projects.json"))
            .arg("--output")
            .arg(self.directory.join("report.json"))
            .env("HOME", &self.directory)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.directory.join("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .output()
            .unwrap()
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.directory).unwrap();
    }
}

#[test]
fn new_file_is_reported_with_project_commit_and_private_permissions() {
    let workspace = Workspace::new();
    fs::write(workspace.directory.join("Company/new.md"), b"new").unwrap();
    let output = workspace.run();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        fs::read_to_string(workspace.directory.join("report.json")).unwrap_or_default()
    );
    let report: Value =
        serde_json::from_slice(&fs::read(workspace.directory.join("report.json")).unwrap())
            .unwrap();
    assert_eq!(report["graph_commit_id"], "test-commit");
    assert_eq!(report["unindexed_files"][0]["state"], "new");
    assert_eq!(report["projects"]["example"]["status"], "stale");
    assert_eq!(
        fs::metadata(workspace.directory.join("report.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn existing_report_is_never_overwritten() {
    let workspace = Workspace::new();
    let report = workspace.directory.join("report.json");
    fs::write(&report, b"keep me").unwrap();
    assert_eq!(workspace.run().status.code(), Some(2));
    assert_eq!(fs::read(report).unwrap(), b"keep me");
}

#[test]
fn unreadable_or_missing_project_map_fails_without_claiming_completeness() {
    let workspace = Workspace::new();
    fs::remove_file(workspace.directory.join("projects.json")).unwrap();
    assert_eq!(workspace.run().status.code(), Some(2));
    let report: Value =
        serde_json::from_slice(&fs::read(workspace.directory.join("report.json")).unwrap())
            .unwrap();
    assert_eq!(report["status"], "unverified");
}

fn scan(workspace: &Workspace) -> PathBuf {
    let destination = workspace.directory.join("source-manifest.json");
    let result = ingest()
        .arg("scan")
        .arg("--projects")
        .arg(workspace.directory.join("projects.json"))
        .arg("--output")
        .arg(&destination)
        .env("HOME", &workspace.directory)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    destination
}

#[test]
fn rust_manifest_supplies_the_import_metadata_and_project_assignment() {
    let workspace = Workspace::new();
    let root = workspace.directory.join("Company");
    fs::create_dir_all(root.join("product-SaNdBoX/nested")).unwrap();
    fs::write(root.join("product-SaNdBoX/nested/demo.md"), b"demo").unwrap();
    fs::write(root.join("sandbox.md"), b"documentation").unwrap();
    let inventory: Value = serde_json::from_slice(&fs::read(scan(&workspace)).unwrap()).unwrap();
    let files = inventory["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["root"], root.to_str().unwrap());
    assert_eq!(files[0]["relative"], "sandbox.md");
    assert_eq!(files[0]["extension"], ".md");
    assert_eq!(files[0]["project_slug"], "example");
    assert_eq!(files[0]["project_name"], "Example");
    assert!(files[0]["modified_ns"].as_u64().unwrap() > 0);
    assert!(
        files[0]["slug"]
            .as_str()
            .unwrap()
            .ends_with(files[0]["content_hash"].as_str().unwrap())
    );
}

#[test]
fn archive_import_filters_sandbox_directories_without_filtering_sandbox_filenames() {
    let workspace = Workspace::new();
    zip_fixture(
        &workspace.directory.join("Company/bundle.zip"),
        &[
            ("folder/TestSANDBOXdata/note.md", b"demo"),
            ("docs/keep.md", b"keep"),
            ("docs/sandbox.md", b"keep too"),
        ],
    );
    let source_manifest = scan(&workspace);
    let output = ingest()
        .arg("expand")
        .arg("--manifest")
        .arg(source_manifest)
        .arg("--output")
        .arg(&workspace.directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let inventory: Value = serde_json::from_slice(
        &fs::read(workspace.directory.join("expanded-inventory.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(inventory["files"].as_array().unwrap().len(), 3);
    assert_eq!(inventory["archive_exclusions"].as_array().unwrap().len(), 1);
    for file in inventory["files"].as_array().unwrap() {
        assert_eq!(file["project_slug"], "example");
        assert_eq!(file["project_name"], "Example");
        assert!(file["content_hash"].as_str().is_some());
        assert!(file["slug"].as_str().is_some());
    }
    let extract = ingest()
        .arg("extract")
        .arg("--manifest")
        .arg(workspace.directory.join("expanded-inventory.json"))
        .arg("--output")
        .arg(&workspace.directory)
        .arg("--ocr-root")
        .arg(workspace.directory.join("ocr"))
        .output()
        .unwrap();
    assert!(
        extract.status.success(),
        "{}",
        String::from_utf8_lossy(&extract.stderr)
    );
    let build = ingest()
        .arg("build")
        .arg("--output")
        .arg(&workspace.directory)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let expected: Value =
        serde_json::from_slice(&fs::read(workspace.directory.join("expected.json")).unwrap())
            .unwrap();
    assert_eq!(expected["sources"], 3);
    assert_eq!(expected["passages"], 2);
    let sources =
        fs::read_to_string(workspace.directory.join("batches/000-sources.jsonl")).unwrap();
    assert!(sources.contains("Example — bundle.zip!/docs/keep.md"));
}

#[test]
fn import_refuses_a_file_changed_after_the_rust_scan() {
    let workspace = Workspace::new();
    let source = workspace.directory.join("Company/note.md");
    fs::write(&source, b"original").unwrap();
    let manifest = scan(&workspace);
    fs::write(&source, b"changed").unwrap();
    let result = ingest()
        .arg("expand")
        .arg("--manifest")
        .arg(manifest)
        .arg("--output")
        .arg(&workspace.directory)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Source changed after scanning"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn zip_fixture(path: &std::path::Path, entries: &[(&str, &[u8])]) {
    use std::io::Write;
    let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for (name, bytes) in entries {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(bytes).unwrap();
    }
    archive.finish().unwrap();
}

impl Workspace {
    fn command(&self) -> Command {
        let mut command = ingest();
        command.env("HOME", &self.directory).env(
            "PATH",
            format!(
                "{}:{}",
                self.directory.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        );
        command
    }
    fn executable(&self, name: &str, body: &str) {
        let path = self.directory.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fn prepare(&self) -> PathBuf {
        let manifest = scan(self);
        let output = self.directory.join("prepared");
        let result = self
            .command()
            .arg("prepare")
            .arg("--manifest")
            .arg(manifest)
            .arg("--output")
            .arg(&output)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        output
    }
}

#[test]
fn pdf_page_fallback_and_image_ocr_run_through_the_rust_cli() {
    let workspace = Workspace::new();
    fs::write(
        workspace.directory.join("Company/report.pdf"),
        b"%PDF-1.4 fixture",
    )
    .unwrap();
    fs::write(
        workspace.directory.join("Company/scan.png"),
        b"image fixture",
    )
    .unwrap();
    workspace.executable(
        "pdftotext",
        "printf 'A sufficiently long first page with searchable original text.\\fshort\\f'",
    );
    workspace.executable(
        "pdftoppm",
        "for arg do last=$arg; done\nprintf image > \"$last.png\"",
    );
    workspace.executable("tesseract", "printf 'level\\tpage_num\\tblock_num\\tpar_num\\tline_num\\tword_num\\tleft\\ttop\\twidth\\theight\\tconf\\ttext\\n5\\t1\\t1\\t1\\t1\\t1\\t0\\t0\\t0\\t0\\t95\\tRecognized long second page\\n'");
    let output = workspace.prepare();
    let manifest: Value =
        serde_json::from_slice(&fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert!(
        manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file["extraction"] == "ocr")
    );
    let mut passages = Vec::new();
    for entry in fs::read_dir(output.join("batches")).unwrap() {
        let path = entry.unwrap().path();
        for line in fs::read_to_string(path).unwrap().lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            if row["type"] == "Passage" {
                passages.push(row["data"].clone());
            }
        }
    }
    assert_eq!(passages.len(), 3);
    assert!(
        passages
            .iter()
            .any(|row| row["page"] == 1 && row["text"].as_str().unwrap().contains("original"))
    );
    assert!(
        passages
            .iter()
            .any(|row| row["page"] == 2 && row["text"].as_str().unwrap().contains("Recognized"))
    );
}

fn cleanup_fixture(workspace: &Workspace) -> PathBuf {
    fs::write(
        workspace.directory.join("Company/current.md"),
        b"current text",
    )
    .unwrap();
    let output = workspace.prepare();
    let manifest: Value =
        serde_json::from_slice(&fs::read(output.join("manifest.json")).unwrap()).unwrap();
    fs::write(workspace.directory.join("sources.json"), json!({"graph_commit_id":"snapshot0","rows":[
        {"s.slug":manifest["files"][0]["slug"],"s.uri":format!("file://{}/Company/current.md",workspace.directory.display())},
        {"s.slug":format!("file:{}:{}","a".repeat(64),"b".repeat(64)),"s.uri":format!("file://{}/Company/removed.md",workspace.directory.display())}
    ]}).to_string()).unwrap();
    fs::write(workspace.directory.join("head"), "snapshot0").unwrap();
    workspace.executable("omnigraph", r#"
operation=$1
query=''
expected=''
snapshot=''
branch=''
while [ "$#" -gt 0 ]; do
 case "$1" in
  --branch) branch=$2; shift;;
  -e) query=$2; shift;;
  --if-commit) expected=$2; shift;;
  --snapshot) snapshot=$2; shift;;
 esac
 shift
done
case "$operation" in
 query)
  case "$query" in
   *'query file_sources'*) cat "$HOME/sources.json";;
   *'query source_passages'*) [ "$snapshot" = snapshot0 ]; printf '{"rows":[{"c.slug":"old-passage"}]}' ;;
   *) [ "$snapshot" = snapshot0 ]; printf '{"rows":[]}' ;;
  esac;;
 access)
  if [ "$branch" = main ]; then
   if [ -f "$HOME/wrong-role" ]; then printf '{"actions":["read","change"]}'; else printf '{"actions":["read"]}'; fi
  elif [ -f "$HOME/wrong-role" ]; then printf '{"actions":["read","change","branch_merge"]}'
  else printf '{"actions":["read","change","branch_delete"]}'; fi;;
 mutate)
  [ "$expected" = "$(cat "$HOME/head")" ]
  printf '%s\n' "$query" >> "$HOME/writes"
  if [ -f "$HOME/fail-write" ]; then exit 1; fi
  next="${expected}x"
  printf '%s' "$next" > "$HOME/head"
  printf '{"commit":{"graph_commit_id":"%s"}}' "$next";;
 *) exit 9;;
esac
"#);
    output
}

#[test]
fn cleanup_pins_reads_conditions_each_write_and_refuses_replay() {
    let workspace = Workspace::new();
    let output = cleanup_fixture(&workspace);
    let report = output.join("prune.json");
    let apply = || {
        workspace
            .command()
            .arg("prune")
            .arg("--manifest")
            .arg(output.join("manifest.json"))
            .args(["--branch", "review/test", "--report"])
            .arg(&report)
            .arg("--apply")
            .output()
            .unwrap()
    };
    let result = apply();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let completed: Value = serde_json::from_slice(
        &fs::read(report.with_extension("writes").join("complete.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(completed["writes"], 2);
    assert_eq!(completed["commit"], "snapshot0xx");
    assert!(!apply().status.success());
    assert_eq!(
        fs::read_to_string(workspace.directory.join("writes"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn cleanup_refuses_admin_credentials_and_preserves_uncertain_write_receipts() {
    let workspace = Workspace::new();
    let output = cleanup_fixture(&workspace);
    let report = output.join("prune.json");
    let apply = || {
        workspace
            .command()
            .arg("prune")
            .arg("--manifest")
            .arg(output.join("manifest.json"))
            .args(["--branch", "review/test", "--report"])
            .arg(&report)
            .arg("--apply")
            .output()
            .unwrap()
    };
    fs::write(workspace.directory.join("wrong-role"), "").unwrap();
    assert!(!apply().status.success());
    assert!(!workspace.directory.join("writes").exists());
    fs::remove_file(workspace.directory.join("wrong-role")).unwrap();
    fs::write(workspace.directory.join("fail-write"), "").unwrap();
    assert!(!apply().status.success());
    let receipts = report.with_extension("writes");
    assert!(receipts.join("000-request.json").exists());
    assert!(receipts.join("000-unknown.json").exists());
    assert!(!apply().status.success());
    assert_eq!(
        fs::read_to_string(workspace.directory.join("writes"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn without_a_project_map_top_level_folders_become_projects() {
    let workspace = Workspace::new();
    fs::create_dir(workspace.directory.join("Company/Website")).unwrap();
    fs::write(
        workspace.directory.join("Company/Website/index.md"),
        b"page",
    )
    .unwrap();
    fs::write(workspace.directory.join("Company/notes.md"), b"note").unwrap();
    let manifest = workspace.directory.join("derived-manifest.json");
    let scan = ingest()
        .args(["scan", "--output"])
        .arg(&manifest)
        .env("HOME", &workspace.directory)
        .output()
        .unwrap();
    assert!(
        scan.status.success(),
        "{}",
        String::from_utf8_lossy(&scan.stderr)
    );
    let payload: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let mut assigned: Vec<_> = payload["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["project_slug"].as_str().unwrap().to_owned())
        .collect();
    assigned.sort();
    assert_eq!(assigned, ["company", "website"]);

    let map = workspace.directory.join("project-map.json");
    let written = ingest()
        .args(["projects", "--output"])
        .arg(&map)
        .env("HOME", &workspace.directory)
        .output()
        .unwrap();
    assert!(written.status.success());
    let map: Value = serde_json::from_slice(&fs::read(&map).unwrap()).unwrap();
    assert_eq!(map["rules"][0]["slug"], "website");
    assert_eq!(map["rules"][0]["name"], "Website");
}

#[test]
fn init_writes_a_minimal_config_that_works_and_never_overwrites_it() {
    use std::io::Write;
    let workspace = Workspace::new();
    let config = workspace.directory.join("new-config.json");
    let init = |args: &[&str], answers: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_omnigraph-ingest"))
            .arg("init")
            .args(args)
            .env("HOME", &workspace.directory)
            .env("OMNIGRAPH_INGEST_CONFIG", &config)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(answers.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let answered = init(&["--target", "local"], "knowledge\n~/Company, Projects\n");
    assert!(
        answered.status.success(),
        "{}",
        String::from_utf8_lossy(&answered.stderr)
    );
    let written: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(
        written,
        json!({"target":"local","graph":"knowledge","policy":{"folders":["Company","Projects"]}})
    );
    let again = init(&["--target", "t", "--graph", "g", "--root", "Company"], "");
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already exists"));

    fs::write(workspace.directory.join("Company/note.md"), b"note").unwrap();
    let manifest = workspace.directory.join("init-manifest.json");
    let scan = Command::new(env!("CARGO_BIN_EXE_omnigraph-ingest"))
        .args(["scan", "--output"])
        .arg(&manifest)
        .env("HOME", &workspace.directory)
        .env("OMNIGRAPH_INGEST_CONFIG", &config)
        .output()
        .unwrap();
    assert!(
        scan.status.success(),
        "{}",
        String::from_utf8_lossy(&scan.stderr)
    );
}

#[test]
fn missing_config_points_to_init() {
    let workspace = Workspace::new();
    let output = Command::new(env!("CARGO_BIN_EXE_omnigraph-ingest"))
        .arg("--all")
        .env("HOME", &workspace.directory)
        .env(
            "OMNIGRAPH_INGEST_CONFIG",
            workspace.directory.join("absent.json"),
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("omnigraph-ingest init"));
}

#[test]
fn report_has_a_bound_private_manifest_and_validator_rechecks_selected_bytes() {
    let workspace = Workspace::new();
    let home = &workspace.directory;
    let source = home.join("Company/current.md");
    fs::write(&source, "current evidence").unwrap();
    let mut config: Value = serde_json::from_str(include_str!("fixtures/config.json")).unwrap();
    config["project_map"] = json!(home.join("projects.json"));
    let config_path = home.join("configured.json");
    fs::write(&config_path, config.to_string()).unwrap();
    let report_path = home.join("bound-report.json");
    let output = ingest()
        .args(["--config"])
        .arg(&config_path)
        .args(["--all", "--output"])
        .arg(&report_path)
        .env("HOME", home)
        .env(
            "PATH",
            format!(
                "{}:{}",
                home.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let manifest_path = report_path.with_extension("manifest.json");
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    assert_eq!(report["version"], 1);
    assert_eq!(
        report["binding"]["manifest_sha256"],
        omnigraph_ingest_core::report::canonical_fingerprint(&manifest).unwrap()
    );
    assert_eq!(
        fs::metadata(&manifest_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let validate = || {
        ingest()
            .arg("--config")
            .arg(&config_path)
            .args(["validate-manifest", "--manifest"])
            .arg(&manifest_path)
            .arg("--source-path")
            .arg(&source)
            .env("HOME", home)
            .output()
            .unwrap()
    };
    assert!(validate().status.success());
    fs::write(&source, "changed after scan").unwrap();
    assert!(!validate().status.success());
    fs::write(&source, "current evidence").unwrap();
    fs::write(home.join("projects.json"), "{\"rules\":[]}").unwrap();
    assert!(!validate().status.success());
}
