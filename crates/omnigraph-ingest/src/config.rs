use omnigraph_ingest_core::policy::Policy;
use serde::Deserialize;
use std::{
    env,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub const CONFIG_ENV: &str = "OMNIGRAPH_INGEST_CONFIG";
const DEFAULT_CONFIG: &str = ".config/omnigraph-ingest/config.json";
const DEFAULT_REPORT_DIRECTORY: &str = ".local/state/omnigraph-ingest/reports";
const DEFAULT_OCR_LANGUAGES: &str = "eng";

static CONFIG: OnceLock<Config> = OnceLock::new();

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub target: String,
    pub graph: String,
    pub project_map: Option<PathBuf>,
    pub report_directory: Option<PathBuf>,
    #[serde(default = "default_ocr_languages")]
    pub ocr_languages: String,
    pub policy: Policy,
}

fn default_ocr_languages() -> String {
    DEFAULT_OCR_LANGUAGES.into()
}

impl Config {
    pub fn project_map(&self, home: &Path) -> Option<PathBuf> {
        self.project_map.as_ref().map(|path| home.join(path))
    }
    pub fn report_directory(&self, home: &Path) -> PathBuf {
        home.join(
            self.report_directory
                .as_deref()
                .unwrap_or(Path::new(DEFAULT_REPORT_DIRECTORY)),
        )
    }
}

/// `explicit`, then `$OMNIGRAPH_INGEST_CONFIG`, then
/// `~/.config/omnigraph-ingest/config.json`.
pub fn path(explicit: Option<PathBuf>, home: &Path) -> PathBuf {
    explicit
        .or_else(|| env::var_os(CONFIG_ENV).map(PathBuf::from))
        .unwrap_or_else(|| home.join(DEFAULT_CONFIG))
}

pub fn init(explicit: Option<PathBuf>, home: &Path) -> Result<(), String> {
    let path = path(explicit, home);
    if !path.exists() {
        return Err(format!(
            "No configuration at {}. Create one with: omnigraph-ingest init",
            path.display()
        ));
    }
    let config: Config = omnigraph_ingest_core::policy::read_config(&path)
        .map_err(|error| format!("Invalid configuration {}: {error}", path.display()))?;
    config
        .policy
        .validate()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    CONFIG
        .set(config)
        .map_err(|_| "configuration already loaded".to_string())
}

#[cfg(not(test))]
pub fn get() -> &'static Config {
    CONFIG.get().expect("configuration loaded before use")
}

#[cfg(test)]
pub fn get() -> &'static Config {
    CONFIG.get_or_init(|| {
        serde_json::from_str(include_str!("../tests/fixtures/config.json"))
            .expect("valid test configuration")
    })
}

pub fn policy() -> &'static Policy {
    &get().policy
}
