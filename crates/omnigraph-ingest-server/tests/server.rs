#![cfg(unix)]

use omnigraph_ingest_core::{
    manifest::Manifest,
    policy::{Policy, ProjectMap},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const POLICY: &str = include_str!("../../omnigraph-ingest-core/src/test-policy.json");
const TOKEN: &str = "reader-token-for-tests";

struct Workspace {
    home: tempfile::TempDir,
}

impl Workspace {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path();
        for path in ["Company", "Shared/Company", "Projects", "bin"] {
            fs::create_dir_all(home.join(path)).unwrap();
        }
        // Stub curl: records its arguments and request, answers with the snapshot.
        let curl = home.join("bin/curl");
        fs::write(
            &curl,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/curl-args\"\ncat > \"$HOME/curl-request\"\ncat \"$HOME/snapshot.json\"\n",
        )
        .unwrap();
        fs::set_permissions(&curl, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            home.join("snapshot.json"),
            json!({"rows":[],"graph_commit_id":"test-commit"}).to_string(),
        )
        .unwrap();
        fs::write(
            home.join("token"),
            format!(
                "{TOKEN}
"
            ),
        )
        .unwrap();
        let workspace = Self { home: directory };
        workspace.config("https://graph.example.test", POLICY);
        workspace
    }
    fn home(&self) -> &Path {
        self.home.path()
    }
    fn config(&self, endpoint: &str, policy: &str) {
        let policy: Value = serde_json::from_str(policy).unwrap();
        fs::write(
            self.home().join("config.json"),
            json!({"graph":"knowledge","endpoint":endpoint,"token_file":"token","policy":policy})
                .to_string(),
        )
        .unwrap();
    }
    fn manifest(&self) -> PathBuf {
        let policy: Policy = serde_json::from_str(POLICY).unwrap();
        let projects: ProjectMap = serde_json::from_value(
            json!({"rules":[{"prefix":self.home().join("Company"),"slug":"example","name":"Example"}]}),
        )
        .unwrap();
        let path = self.home().join("manifest.json");
        let manifest = Manifest::capture(self.home(), projects, &policy);
        fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        path
    }
    fn compare(&self, manifest: &Path, output: &str) -> (Output, Value) {
        let report = self.home().join(output);
        let result = Command::new(env!("CARGO_BIN_EXE_omnigraph-ingest-server"))
            .args(["--all", "--manifest"])
            .arg(manifest)
            .arg("--output")
            .arg(&report)
            .env("HOME", self.home())
            .env(
                "OMNIGRAPH_INGEST_SERVER_CONFIG",
                self.home().join("config.json"),
            )
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.home().join("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .output()
            .unwrap();
        let document = fs::read(&report)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        (result, document)
    }
}

#[test]
fn compares_without_original_files_and_keeps_the_token_out_of_arguments() {
    let workspace = Workspace::new();
    fs::write(workspace.home().join("Company/new.md"), b"new document").unwrap();
    let manifest = workspace.manifest();
    assert!(
        !fs::read_to_string(&manifest)
            .unwrap()
            .contains("new document")
    );
    for root in ["Company", "Shared", "Projects"] {
        fs::remove_dir_all(workspace.home().join(root)).unwrap();
    }
    let (output, report) = workspace.compare(&manifest, "report.json");
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(report["manifest_status"], "current");
    assert_eq!(report["graph_commit_id"], "test-commit");
    assert_eq!(report["unindexed_files"][0]["state"], "new");
    let arguments = fs::read_to_string(workspace.home().join("curl-args")).unwrap();
    assert!(!arguments.contains(TOKEN));
    let request = fs::read_to_string(workspace.home().join("curl-request")).unwrap();
    assert!(request.contains(TOKEN));
    assert!(request.contains("https://graph.example.test/graphs/knowledge/query"));
    assert_eq!(
        fs::metadata(workspace.home().join("report.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn overdue_or_missing_manifest_is_explicitly_unverified() {
    let workspace = Workspace::new();
    let manifest = workspace.manifest();
    let mut payload: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    payload["scan_started_at_unix_ms"] = json!(1);
    payload["scan_finished_at_unix_ms"] = json!(2);
    fs::write(&manifest, payload.to_string()).unwrap();
    for (input, output) in [
        (manifest, "overdue.json"),
        (workspace.home().join("absent.json"), "missing.json"),
    ] {
        let (result, report) = workspace.compare(&input, output);
        assert_eq!(result.status.code(), Some(2));
        assert_eq!(report["status"], "unverified");
        assert_eq!(report["manifest_status"], "missing_invalid_or_overdue");
    }
}

#[test]
fn a_different_policy_makes_the_manifest_unverified() {
    let workspace = Workspace::new();
    let manifest = workspace.manifest();
    let mut policy: Value = serde_json::from_str(POLICY).unwrap();
    policy["exclude"] = json!(["*.tmp"]);
    workspace.config("https://graph.example.test", &policy.to_string());
    let (result, report) = workspace.compare(&manifest, "report.json");
    assert_eq!(result.status.code(), Some(2));
    assert_eq!(report["manifest_status"], "missing_invalid_or_overdue");
}

#[test]
fn plain_http_endpoints_are_refused() {
    let workspace = Workspace::new();
    workspace.config("http://graph.example.test", POLICY);
    let manifest = workspace.manifest();
    let (result, report) = workspace.compare(&manifest, "report.json");
    assert_eq!(result.status.code(), Some(2));
    assert_eq!(report["status"], "unverified");
    assert!(report["reason"].as_str().unwrap().contains("HTTPS origin"));
    assert!(!workspace.home().join("curl-args").exists());
}

#[test]
fn existing_report_is_never_overwritten() {
    let workspace = Workspace::new();
    let manifest = workspace.manifest();
    fs::write(workspace.home().join("report.json"), b"keep me").unwrap();
    let (result, _) = workspace.compare(&manifest, "report.json");
    assert_eq!(result.status.code(), Some(2));
    assert_eq!(
        fs::read(workspace.home().join("report.json")).unwrap(),
        b"keep me"
    );
}

#[test]
fn reports_bind_the_exact_manifest_and_reviewed_map() {
    let workspace = Workspace::new();
    let path = workspace.manifest();
    let (_, document) = workspace.compare(&path, "bound-report.json");
    let manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(document["version"], 1);
    assert_eq!(
        document["binding"]["manifest_sha256"],
        omnigraph_ingest_core::report::canonical_fingerprint(&manifest).unwrap()
    );
    assert_eq!(
        document["binding"]["project_map_sha256"],
        omnigraph_ingest_core::report::canonical_fingerprint(&manifest["projects"]).unwrap()
    );
    assert_eq!(
        document["binding"]["policy_fingerprint"],
        manifest["policy_fingerprint"]
    );
}
