use omnigraph_ingest_core::{
    manifest::{DEFAULT_MAX_AGE_HOURS, Manifest, now_ms},
    policy::Policy,
    report::{self, SOURCE_QUERY, Snapshot},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

const CONFIG_ENV: &str = "OMNIGRAPH_INGEST_SERVER_CONFIG";
const DEFAULT_CONFIG: &str = ".config/omnigraph-ingest-server/config.json";
const API_CONTRACT: &str = "0.14";
const HTTP_TIMEOUT_SECONDS: &str = "60";
const HELP: &str = "Compare a workstation manifest from omnigraph-ingest with the graph. Read-only.\n\nomnigraph-ingest-server --manifest MANIFEST.json (--project KEY | --all) --output REPORT.json [--max-age-hours 36] [--config FILE]\n\nConfiguration: --config FILE, then $OMNIGRAPH_INGEST_SERVER_CONFIG, then ~/.config/omnigraph-ingest-server/config.json.\nExit codes: 0 current, 1 changes found, 2 incomplete verification or error.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    graph: String,
    endpoint: String,
    token_file: PathBuf,
    policy: Policy,
}

struct Args {
    config: Option<PathBuf>,
    manifest: PathBuf,
    project: Option<String>,
    output: PathBuf,
    max_age_hours: u64,
}

fn parse(args: Vec<String>) -> Result<Option<Args>, String> {
    let (mut config, mut manifest, mut project, mut output) = (None, None, None, None);
    let mut max_age_hours = DEFAULT_MAX_AGE_HOURS;
    let mut scope = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{arg} needs {name}"));
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(None);
            }
            "--version" => {
                println!("omnigraph-ingest-server {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--all" | "--project" => {
                if scope {
                    return Err("choose exactly one of --project or --all".into());
                }
                scope = true;
                if arg == "--project" {
                    project = Some(value("a key")?);
                }
            }
            "--config" => config = Some(value("a path")?.into()),
            "--manifest" => manifest = Some(value("a path")?.into()),
            "--output" => output = Some(value("a path")?.into()),
            "--max-age-hours" => {
                max_age_hours = value("a value")?
                    .parse()
                    .map_err(|_| "invalid maximum age")?;
            }
            _ => return Err(format!("unknown argument: {arg}")),
        }
    }
    if !scope {
        return Err(HELP.into());
    }
    if max_age_hours == 0 {
        return Err("maximum manifest age must be positive".into());
    }
    Ok(Some(Args {
        config,
        manifest: manifest.ok_or("--manifest is required")?,
        project,
        output: output.ok_or("--output is required")?,
        max_age_hours,
    }))
}

fn load_config(explicit: Option<PathBuf>, home: &Path) -> Result<Config, String> {
    let path = explicit
        .or_else(|| env::var_os(CONFIG_ENV).map(PathBuf::from))
        .unwrap_or_else(|| home.join(DEFAULT_CONFIG));
    let config: Config = omnigraph_ingest_core::policy::read_config(&path)
        .map_err(|error| format!("Invalid configuration {}: {error}", path.display()))?;
    config
        .policy
        .validate()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(config)
}

fn read_snapshot(config: &Config, home: &Path) -> Result<Snapshot, Box<dyn std::error::Error>> {
    let mut endpoint = url::Url::parse(&config.endpoint)?;
    if endpoint.scheme() != "https"
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err("endpoint must be an HTTPS origin without credentials or query".into());
    }
    endpoint.set_path(&format!("/graphs/{}/query", config.graph));
    let path = home.join(&config.token_file);
    let token = fs::read_to_string(&path)
        .map_err(|error| format!("Cannot read token file {}: {error}", path.display()))?;
    let token = token.trim();
    if token.is_empty() || token.contains(char::is_whitespace) {
        return Err(format!("{} must contain exactly one token", path.display()).into());
    }
    let mut child = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail-with-body",
            "--max-time",
            HTTP_TIMEOUT_SECONDS,
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let body = json!({"query": SOURCE_QUERY,"branch":"main"}).to_string();
    // The token goes to curl on stdin so it never appears in process arguments.
    let request = format!(
        "url = {}\nrequest = POST\nheader = {}\nheader = {}\nheader = {}\ndata = {}\n",
        serde_json::to_string(endpoint.as_str())?,
        serde_json::to_string(&format!("Authorization: Bearer {token}"))?,
        serde_json::to_string(&format!("Omnigraph-Http-Api: {API_CONTRACT}"))?,
        serde_json::to_string("Content-Type: application/json")?,
        serde_json::to_string(&body)?
    );
    child
        .stdin
        .take()
        .ok_or("cannot open HTTP input")?
        .write_all(request.as_bytes())?;
    let response = child.wait_with_output()?;
    if !response.status.success() {
        return Err(format!(
            "graph read failed: {}",
            String::from_utf8_lossy(&response.stderr)
        )
        .into());
    }
    Ok(serde_json::from_slice(&response.stdout)?)
}

fn run() -> Result<u8, Box<dyn std::error::Error>> {
    let Some(args) = parse(env::args().skip(1).collect())? else {
        return Ok(0);
    };
    let home = PathBuf::from(env::var("HOME")?);
    let config = load_config(args.config.clone(), &home)?;
    let manifest = fs::read(&args.manifest)
        .map_err(|error| error.to_string())
        .and_then(|bytes| {
            serde_json::from_slice::<Manifest>(&bytes).map_err(|error| error.to_string())
        });
    let document = report::build(
        manifest,
        || read_snapshot(&config, &home).map_err(|error| error.to_string()),
        &config.policy,
        args.project.as_deref(),
        args.max_age_hours,
        now_ms(),
    )?;
    report::save_new(&args.output, &document)?;
    println!(
        "{}",
        json!({"status":document["status"],"projects":document["projects"],"report":args.output})
    );
    Ok(report::exit_code(&document))
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
