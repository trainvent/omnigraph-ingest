use crate::policy::{Inventory, Policy, ProjectMap};
#[cfg(any(test, feature = "scan"))]
use crate::{
    check::{checked_path, hash_file},
    hex,
};
use serde::{Deserialize, Serialize};
#[cfg(any(test, feature = "scan"))]
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
#[cfg(any(test, feature = "scan"))]
use std::{fs, path::Path};

pub const FORMAT_VERSION: u32 = 2;
pub const DEFAULT_MAX_AGE_HOURS: u64 = 36;
const MILLIS_PER_HOUR: u64 = 3_600_000;

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct FileObservation {
    pub path: PathBuf,
    pub bytes: Option<u64>,
    pub content_hash: Option<String>,
    pub error: Option<String>,
    pub root: PathBuf,
    pub relative: String,
    pub extension: String,
    pub modified_ns: Option<u64>,
    pub project_slug: Option<String>,
    pub project_name: Option<String>,
    pub slug: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Manifest {
    pub version: u32,
    pub scan_started_at_unix_ms: u64,
    pub scan_finished_at_unix_ms: u64,
    pub home: PathBuf,
    pub roots: Vec<PathBuf>,
    pub policy_fingerprint: String,
    pub projects: ProjectMap,
    pub inventory: Inventory,
    pub files: Vec<FileObservation>,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after Unix epoch")
        .as_millis()
        .try_into()
        .expect("timestamp fits u64")
}

impl Manifest {
    #[cfg(any(test, feature = "scan"))]
    pub fn capture(home: &Path, projects: ProjectMap, policy: &Policy) -> Self {
        let started = now_ms();
        let inventory = policy.scan(home);
        let files = inventory
            .files
            .iter()
            .map(|path| {
                let root = policy
                    .folders
                    .iter()
                    .map(|root| home.join(root))
                    .find(|root| path.starts_with(root))
                    .expect("inventory file in approved root");
                let project = policy.project_rule(path, &projects, home);
                let mut observed = FileObservation {
                    path: path.clone(),
                    relative: path
                        .strip_prefix(&root)
                        .expect("path under source root")
                        .to_string_lossy()
                        .into(),
                    root,
                    extension: path
                        .extension()
                        .map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase()))
                        .unwrap_or_else(|| "(none)".into()),
                    project_slug: project.map(|project| project.slug.clone()),
                    project_name: project.map(|project| project.name.clone()),
                    ..FileObservation::default()
                };
                let result = (|| {
                    let uri = url::Url::from_file_path(path)
                        .map_err(|_| "invalid source path".to_owned())?;
                    checked_path(policy, home, uri.as_str())?;
                    let meta = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
                    if !meta.is_file() || meta.file_type().is_symlink() {
                        return Err("not a regular source file".to_owned());
                    }
                    observed.bytes = Some(meta.len());
                    hash_file(path)
                })();
                observed.modified_ns = fs::metadata(path)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .and_then(|duration| duration.as_nanos().try_into().ok());
                match result {
                    Ok(hash) => {
                        observed.slug = Some(format!(
                            "file:{}:{hash}",
                            hex(&Sha256::digest(path.to_string_lossy().as_bytes()))
                        ));
                        observed.content_hash = Some(hash);
                    }
                    Err(error) => observed.error = Some(error),
                }
                observed
            })
            .collect();
        Self {
            version: FORMAT_VERSION,
            scan_started_at_unix_ms: started,
            scan_finished_at_unix_ms: now_ms(),
            home: home.into(),
            roots: policy.folders.iter().map(|root| home.join(root)).collect(),
            policy_fingerprint: policy.fingerprint(),
            projects,
            inventory,
            files,
        }
    }

    pub fn validate(&self, policy: &Policy, now: u64, max_age_hours: u64) -> Result<(), String> {
        self.validate_inventory(policy, now)?;
        if now - self.scan_started_at_unix_ms > max_age_hours.saturating_mul(MILLIS_PER_HOUR) {
            return Err("workstation manifest is overdue; freshness is unverified".into());
        }
        Ok(())
    }

    /// Check a recorded inventory without claiming the workstation is current.
    pub fn validate_inventory(&self, policy: &Policy, now: u64) -> Result<(), String> {
        if self.version != FORMAT_VERSION {
            return Err("unsupported manifest version".into());
        }
        if self.policy_fingerprint != policy.fingerprint() {
            return Err("manifest uses a different source policy; publish a new scan".into());
        }
        if self.scan_started_at_unix_ms > self.scan_finished_at_unix_ms
            || self.scan_finished_at_unix_ms > now
        {
            return Err("manifest timestamps are inconsistent or in the future".into());
        }
        let paths: HashSet<_> = self.files.iter().map(|file| &file.path).collect();
        if paths.len() != self.files.len() || paths != self.inventory.files.iter().collect() {
            return Err("manifest file inventory is inconsistent".into());
        }
        for file in &self.files {
            let uri =
                url::Url::from_file_path(&file.path).map_err(|_| "invalid manifest source path")?;
            if policy.local_path(uri.as_str(), &self.home)? != file.path {
                return Err("manifest source path is not normalized".into());
            }
            if file.error.is_none()
                && (file.bytes.is_none()
                    || !file.content_hash.as_ref().is_some_and(|hash| {
                        hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                    }))
            {
                return Err("manifest file lacks a valid hash or size".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::test_policy;
    use std::path::Path;

    fn empty() -> Manifest {
        Manifest {
            version: FORMAT_VERSION,
            scan_started_at_unix_ms: 100,
            scan_finished_at_unix_ms: 100,
            home: "/workstation".into(),
            roots: test_policy()
                .folders
                .iter()
                .map(|root| Path::new("/workstation").join(root))
                .collect(),
            policy_fingerprint: test_policy().fingerprint(),
            projects: ProjectMap { rules: vec![] },
            inventory: Inventory::default(),
            files: vec![],
        }
    }

    #[test]
    fn validity_requires_recent_matching_policy_and_consistent_timestamps() {
        let policy = test_policy();
        let manifest = empty();
        assert!(manifest.validate(&policy, 101, 36).is_ok());
        assert!(
            manifest
                .validate(&policy, 100 + 37 * MILLIS_PER_HOUR, 36)
                .is_err()
        );
        assert!(manifest.validate(&policy, 99, 36).is_err());
        let mut mismatch = manifest.clone();
        mismatch.policy_fingerprint = "different".into();
        assert!(mismatch.validate(&policy, 101, 36).is_err());
        let mut mismatch = manifest.clone();
        mismatch.version += 1;
        assert!(mismatch.validate(&policy, 101, 36).is_err());
    }

    #[test]
    fn malformed_or_out_of_scope_inventory_is_rejected() {
        let policy = test_policy();
        let mut manifest = empty();
        manifest.files.push(FileObservation {
            path: "/private.txt".into(),
            bytes: Some(0),
            content_hash: Some("0".repeat(64)),
            error: None,
            ..FileObservation::default()
        });
        manifest.inventory.files.push("/private.txt".into());
        assert!(manifest.validate(&policy, 101, 36).is_err());
        manifest.files.clear();
        assert!(manifest.validate(&policy, 101, 36).is_err());
    }
}
