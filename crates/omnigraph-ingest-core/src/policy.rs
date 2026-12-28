use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(any(test, feature = "scan"))]
use std::fs;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Name patterns to skip. `*` matches any run of characters and `?` one
/// character, ignoring case. A trailing `/` makes a pattern apply to folders,
/// otherwise it applies to files.
const DEFAULT_EXCLUDE: &[&str] = &[
    "node_modules/",
    "build/",
    "dist/",
    "__pycache__/",
    "venv/",
    ".venv/",
    "keyfiles/",
    "*sandbox*/",
    "*secret*/",
    "*password*/",
    "*credentials*/",
    "*private_key*/",
    "*secret*",
    "*password*",
    "*credentials*",
    "*private_key*",
    "*.key",
    "*.pem",
    "*.p12",
    "*.pfx",
    "*.jks",
    "*.kdbx",
];
/// Program files inside archives are never extracted.
const ARCHIVE_EXCLUDE: &[&str] = &["*.exe", "*.dll"];

/// What to scan and what to skip. The fingerprint covers the effective
/// `exclude` list, so writing out the default does not change it.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub folders: Vec<String>,
    #[serde(default)]
    moved_folders: Vec<Move>,
    #[serde(default = "default_exclude")]
    exclude: Vec<String>,
}

fn default_exclude() -> Vec<String> {
    DEFAULT_EXCLUDE
        .iter()
        .map(|pattern| (*pattern).to_owned())
        .collect()
}

/// A folder that used to be at `from`; references to it resolve to `to`.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Move {
    from: String,
    to: String,
}

/// Case-insensitive glob over a single name, supporting `*` and `?`.
fn matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n) = (0, 0);
    let (mut star, mut resume) = (None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            resume = n;
            p += 1;
        } else if let Some(position) = star {
            p = position + 1;
            resume += 1;
            n = resume;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|character| *character == '*')
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ProjectMap {
    pub rules: Vec<ProjectRule>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ProjectRule {
    pub prefix: PathBuf,
    pub slug: String,
    pub name: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ScanError {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Inventory {
    pub files: Vec<PathBuf>,
    pub errors: Vec<ScanError>,
    pub symlinks: Vec<PathBuf>,
    pub excluded: BTreeMap<String, usize>,
}

impl Policy {
    pub fn relocate(&self, path: &Path, home: &Path) -> PathBuf {
        for rule in &self.moved_folders {
            if let Ok(relative) = path.strip_prefix(home.join(&rule.from)) {
                return home.join(&rule.to).join(relative);
            }
        }
        path.to_owned()
    }

    pub fn fingerprint(&self) -> String {
        let policy = serde_json::to_vec(self).expect("serializable policy");
        crate::hex(&Sha256::digest(policy))
    }

    /// Checks the folder list and the exclude patterns.
    pub fn validate(&self) -> Result<(), String> {
        if self.folders.is_empty() {
            return Err("policy.folders is empty".into());
        }
        for pattern in &self.exclude {
            let name = pattern.strip_suffix('/').unwrap_or(pattern);
            if name.is_empty() || name.contains('/') {
                return Err(format!(
                    "exclude pattern {pattern:?} must be one file or folder name, such as \"*.key\" or \"build/\""
                ));
            }
        }
        Ok(())
    }

    pub fn excludes_folder(&self, name: &str) -> bool {
        self.exclude.iter().any(|pattern| {
            pattern
                .strip_suffix('/')
                .is_some_and(|pattern| matches(pattern, name))
        })
    }

    pub fn excludes_file(&self, name: &str) -> bool {
        self.exclude
            .iter()
            .filter(|pattern| !pattern.ends_with('/'))
            .any(|pattern| matches(pattern, name))
    }

    pub fn archive_member_allowed(&self, name: &str) -> bool {
        let normalized = name.replace('\\', "/");
        let parts: Vec<_> = normalized.split('/').collect();
        if normalized.starts_with('/')
            || parts.iter().any(|part| {
                *part == ".." || part.starts_with('.') || part.eq_ignore_ascii_case("__macosx")
            })
            || parts.first().is_some_and(|part| part.contains(':'))
        {
            return false;
        }
        let (file, folders) = parts.split_last().expect("split yields a part");
        !folders.iter().any(|folder| self.excludes_folder(folder))
            && !self.excludes_file(file)
            && !ARCHIVE_EXCLUDE.iter().any(|pattern| matches(pattern, file))
    }

    pub fn excludes_source(&self, uri: &str, home: &Path) -> bool {
        let Ok(url) = url::Url::parse(uri) else {
            return false;
        };
        if let Ok(path) = self.local_path(uri, home)
            && path.parent().is_some_and(|parent| {
                parent
                    .components()
                    .any(|part| self.excludes_folder(&part.as_os_str().to_string_lossy()))
            })
        {
            return true;
        }
        url.fragment().is_some_and(|fragment| {
            fragment
                .split('&')
                .filter_map(|part| part.strip_prefix("member="))
                .any(|member| {
                    url::Url::parse(&format!("file:///{member}"))
                        .ok()
                        .and_then(|member| member.to_file_path().ok())
                        .is_some_and(|path| {
                            path.parent().is_some_and(|parent| {
                                parent.components().any(|part| {
                                    self.excludes_folder(&part.as_os_str().to_string_lossy())
                                })
                            })
                        })
                })
        })
    }

    pub fn local_path(&self, uri: &str, home: &Path) -> Result<PathBuf, String> {
        let url = url::Url::parse(uri).map_err(|error| error.to_string())?;
        if url.query().is_some() {
            return Err("file reference contains a query".into());
        }
        let path = self.relocate(
            &url.to_file_path()
                .map_err(|_| "not a local file reference")?,
            home,
        );
        if self
            .folders
            .iter()
            .any(|root| path.starts_with(home.join(root)))
        {
            Ok(path)
        } else {
            Err("outside the scanned folders".into())
        }
    }

    pub fn project<'a>(
        &self,
        path: &Path,
        projects: &'a ProjectMap,
        home: &Path,
    ) -> Option<&'a str> {
        self.project_rule(path, projects, home)
            .map(|rule| rule.slug.as_str())
    }

    pub fn project_rule<'a>(
        &self,
        path: &Path,
        projects: &'a ProjectMap,
        home: &Path,
    ) -> Option<&'a ProjectRule> {
        projects
            .rules
            .iter()
            .find(|rule| path.starts_with(self.relocate(&rule.prefix, home)))
    }

    #[cfg(any(test, feature = "scan"))]
    pub fn scan(&self, home: &Path) -> Inventory {
        let mut inventory = Inventory::default();
        for root in &self.folders {
            let root = home.join(root);
            self.walk(&root, &mut inventory);
        }
        inventory.files.sort();
        inventory
    }

    #[cfg(any(test, feature = "scan"))]
    fn walk(&self, directory: &Path, inventory: &mut Inventory) {
        let entries = match fs::symlink_metadata(directory).and_then(|meta| {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                fs::read_dir(directory)
            } else {
                Err(std::io::Error::other(
                    "source directory is not a real directory",
                ))
            }
        }) {
            Ok(entries) => entries,
            Err(error) => {
                inventory.errors.push(ScanError {
                    path: directory.into(),
                    reason: error.to_string(),
                });
                return;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    inventory.errors.push(ScanError {
                        path: directory.into(),
                        reason: error.to_string(),
                    });
                    continue;
                }
            };
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) => {
                    inventory.errors.push(ScanError {
                        path,
                        reason: error.to_string(),
                    });
                    continue;
                }
            };
            if kind.is_symlink() {
                inventory.symlinks.push(path.clone());
            }
            let exclusion = if name.starts_with('.') || kind.is_symlink() {
                Some("hidden_or_symlink")
            } else if kind.is_dir() && self.excludes_folder(&name) {
                Some("excluded_folder")
            } else if !kind.is_dir() && self.excludes_file(&name) {
                Some("excluded_file")
            } else {
                None
            };
            if let Some(reason) = exclusion {
                *inventory.excluded.entry(reason.into()).or_default() += 1;
            } else if kind.is_dir() {
                self.walk(&path, inventory);
            } else if kind.is_file() {
                inventory.files.push(path);
            } else {
                inventory.errors.push(ScanError {
                    path,
                    reason: "not a regular file".into(),
                });
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_policy() -> Policy {
    serde_json::from_str(include_str!("test-policy.json")).expect("valid test policy")
}

/// Resolve a shared policy relative to the real config, including symlinked installs.
pub fn read_config<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let obj = config
        .as_object_mut()
        .ok_or("expected a configuration object")?;
    // The calling workflow owns this namespace. Never merge its keys into CLI settings.
    if let Some(workflow) = obj.remove("workflow")
        && !workflow.is_object()
    {
        return Err("workflow must be an object".into());
    }
    if let Some(file) = obj.remove("policy_file") {
        if obj.contains_key("policy") {
            return Err("choose either policy or policy_file".into());
        }
        let policy = path
            .parent()
            .ok_or("invalid config path")?
            .join(file.as_str().ok_or("invalid policy_file")?);
        let bytes = std::fs::read(&policy).map_err(|e| format!("{}: {e}", policy.display()))?;
        obj.insert(
            "policy".into(),
            serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
        );
    }
    serde_json::from_value(config).map_err(|e| e.to_string())
}

#[cfg(test)]
mod default_tests {
    use super::*;

    #[test]
    fn omitted_exclude_matches_the_written_out_default_and_fingerprint() {
        let minimal: Policy = serde_json::from_str(r#"{"folders":["Company"]}"#).unwrap();
        let explicit: Policy = serde_json::from_value(serde_json::json!({
            "folders": ["Company"],
            "exclude": DEFAULT_EXCLUDE,
        }))
        .unwrap();
        assert_eq!(minimal.fingerprint(), explicit.fingerprint());
    }

    #[test]
    fn default_patterns_separate_folders_from_files() {
        let policy: Policy = serde_json::from_str(r#"{"folders":["Company"]}"#).unwrap();
        assert!(policy.excludes_folder("node_modules"));
        assert!(policy.excludes_folder("My-Sandbox"));
        assert!(policy.excludes_folder("Passwords"));
        assert!(!policy.excludes_folder("buildings"));
        assert!(!policy.excludes_file("build"));
        assert!(policy.excludes_file("Server.KEY"));
        assert!(policy.excludes_file("my-password-list.txt"));
        assert!(!policy.excludes_file("keynote.md"));
        assert!(!policy.excludes_file("sandbox.md"));
        assert!(!policy.archive_member_allowed("docs/passwords/list.txt"));
        assert!(!policy.archive_member_allowed("tools/setup.exe"));
        assert!(policy.archive_member_allowed("docs/sandbox.md"));
    }

    #[test]
    fn glob_handles_stars_and_question_marks() {
        assert!(matches("*.k?y", "a.key"));
        assert!(matches("a*b*c", "aXXbYYc"));
        assert!(!matches("a*b*c", "aXXbYY"));
        assert!(matches("*", ""));
        assert!(!matches("?", ""));
    }

    #[test]
    fn patterns_must_be_single_names() {
        let policy: Policy =
            serde_json::from_str(r#"{"folders":["Company"],"exclude":["docs/build/"]}"#).unwrap();
        assert!(policy.validate().is_err());
    }
}
