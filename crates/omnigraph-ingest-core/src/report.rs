use crate::{
    check::{Source, check_manifest},
    manifest::Manifest,
    policy::Policy,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

/// Reads every imported source with its project, as the comparison expects.
pub const SOURCE_QUERY: &str = r#"query freshness_sources() {
  match { $p: Project $s: Source $s sourceFor $p }
  return { $p.slug as project, $s.slug as source, $s.uri as uri,
           $s.contentHash as content_hash, $s.capturedAt as captured_at,
           $s.goneSince as gone_since, $s.bytes as bytes }
}"#;
const COVERAGE: &str = "Physical file manifest from the workstation. Existing archive members follow their enclosing file hash; archives are not re-extracted. Content claims and previously missed archive members are not verified.";

pub const FORMAT_VERSION: u32 = 1;

pub fn canonical_fingerprint(value: &impl Serialize) -> Result<String, String> {
    fn encode(value: &Value) -> Result<String, String> {
        Ok(match value {
            Value::Object(object) => {
                let mut keys: Vec<_> = object.keys().collect();
                keys.sort();
                let pairs = keys
                    .into_iter()
                    .map(|key| {
                        Ok(format!(
                            "{}:{}",
                            serde_json::to_string(key).map_err(|e| e.to_string())?,
                            encode(&object[key])?
                        ))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                format!("{{{}}}", pairs.join(","))
            }
            Value::Array(values) => format!(
                "[{}]",
                values
                    .iter()
                    .map(encode)
                    .collect::<Result<Vec<_>, _>>()?
                    .join(",")
            ),
            Value::Number(number) if !number.is_i64() && !number.is_u64() => {
                return Err("fingerprints require integer JSON numbers".into());
            }
            _ => value.to_string(),
        })
    }
    let value = serde_json::to_value(value).map_err(|error| error.to_string())?;
    Ok(crate::hex(&Sha256::digest(encode(&value)?.as_bytes())))
}

pub fn manifest_binding(manifest: &Manifest) -> Result<Value, String> {
    Ok(json!({
        "manifest_sha256": canonical_fingerprint(manifest)?,
        "policy_fingerprint": manifest.policy_fingerprint,
        "project_map_sha256": canonical_fingerprint(&manifest.projects)?,
    }))
}

#[derive(Deserialize)]
pub struct Snapshot {
    pub rows: Vec<Source>,
    pub graph_commit_id: String,
}

/// Builds the freshness report. A manifest or graph read that failed makes the
/// report `unverified`, never `current`.
pub fn build(
    manifest: Result<Manifest, String>,
    snapshot: impl FnOnce() -> Result<Snapshot, String>,
    policy: &Policy,
    project: Option<&str>,
    max_age_hours: u64,
    now: u64,
) -> Result<Value, String> {
    let manifest = match manifest.and_then(|manifest| {
        manifest.validate(policy, now, max_age_hours)?;
        Ok(manifest)
    }) {
        Err(reason) => {
            return Ok(
                json!({"version":FORMAT_VERSION,"checked_at_unix_ms":now,"status":"unverified","manifest_status":"missing_invalid_or_overdue","reason":reason,"projects":{}}),
            );
        }
        Ok(manifest) => manifest,
    };
    if let Some(selected) = project
        && !manifest
            .projects
            .rules
            .iter()
            .any(|rule| rule.slug == selected)
    {
        return Err(format!(
            "project {selected} has no reviewed inventory mapping"
        ));
    }
    let binding = manifest_binding(&manifest)?;
    Ok(match snapshot() {
        Err(error) => {
            json!({"version":FORMAT_VERSION,"checked_at_unix_ms":now,"status":"unverified","manifest_status":"current","binding":binding,"reason":error,"projects":{}})
        }
        Ok(snapshot) => {
            let report = check_manifest(snapshot.rows, &manifest, policy, project);
            json!({"version":FORMAT_VERSION,"checked_at_unix_ms":now,"manifest_started_at_unix_ms":manifest.scan_started_at_unix_ms,"manifest_finished_at_unix_ms":manifest.scan_finished_at_unix_ms,"manifest_status":"current","binding":binding,"graph_commit_id":snapshot.graph_commit_id,
                "coverage":COVERAGE,
                "status":report.status,"projects":report.projects,"sources":report.sources,"unindexed_files":report.unindexed_files,"inventory":report.inventory})
        }
    })
}

/// 0 current, 1 changes found, 2 unverified.
pub fn exit_code(report: &Value) -> u8 {
    match report["status"].as_str() {
        Some("current") => 0,
        Some("stale") => 1,
        _ => 2,
    }
}

/// Writes a new owner-only JSON file and refuses to replace an existing one.
pub fn save_new(path: &Path, document: &Value) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    serde_json::to_writer_pretty(&mut file, document)?;
    file.write_all(b"\n")?;
    Ok(())
}

#[cfg(test)]
mod binding_tests {
    use super::*;

    #[test]
    fn canonical_hash_preserves_unicode_arrays_and_large_integer_values() {
        let value = json!({"é":"Grüße\n", "z":[null,true,18446744073709551615u64]});
        assert_eq!(
            canonical_fingerprint(&value).unwrap(),
            "f638517bb9267d1b565a61971130fa78783732792bc734b5642b7f766322ab01"
        );
        assert!(canonical_fingerprint(&json!({"x":1.5})).is_err());
    }

    #[test]
    fn invalid_manifest_report_is_versioned_without_a_binding() {
        let report = build(
            Err("missing manifest".into()),
            || unreachable!(),
            &crate::policy::test_policy(),
            None,
            36,
            100,
        )
        .unwrap();
        assert_eq!(report["version"], FORMAT_VERSION);
        assert_eq!(report["status"], "unverified");
        assert!(report.get("binding").is_none());
    }
}
