mod config;
mod pipeline;
mod projects;
mod setup;

use omnigraph_ingest_core::{
    manifest::{DEFAULT_MAX_AGE_HOURS, Manifest, now_ms},
    policy::ProjectMap,
    report::{self, SOURCE_QUERY, Snapshot},
};
use serde_json::json;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

const HELP: &str = "Scan, import and check sources on a workstation. Checks never change the graph.\n\nomnigraph-ingest init [--target TARGET] [--graph GRAPH] [--root FOLDER]...\nomnigraph-ingest scan [--projects MAP.json] --output MANIFEST.json\nomnigraph-ingest (--project KEY | --all) [--projects MAP.json] [--target TARGET] [--output REPORT.json]\nomnigraph-ingest projects --output MAP.json\nomnigraph-ingest validate-manifest --manifest MANIFEST.json\n\nWithout a project map, each top-level folder in a root is a project. `projects` writes that map for you to edit and set as project_map.\n\nPipeline commands: expand, extract, build, prepare, verify-history, delta, verify-review, tasks, prune (use COMMAND --help).\nEvery command accepts --config FILE (default: $OMNIGRAPH_INGEST_CONFIG, then ~/.config/omnigraph-ingest/config.json).\nExit codes: 0 current, 1 changes found, 2 incomplete verification or error.";

struct Args {
    scan: bool,
    project: Option<String>,
    target: String,
    projects: Option<PathBuf>,
    output: Option<PathBuf>,
}

fn parse(args: Vec<String>, home: &Path) -> Result<Args, String> {
    let config = config::get();
    let mut args = args.into_iter().peekable();
    let scan = args.peek().is_some_and(|arg| arg == "scan");
    if scan {
        args.next();
    }
    let mut result = Args {
        scan,
        project: None,
        target: config.target.clone(),
        projects: config.project_map(home),
        output: None,
    };
    let mut scope = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--all" | "--project" => {
                if scope || scan {
                    return Err("choose exactly one of --project or --all for a check".into());
                }
                scope = true;
                if arg == "--project" {
                    result.project = Some(args.next().ok_or("--project needs a key")?);
                }
            }
            "--target" => result.target = args.next().ok_or("--target needs a value")?,
            "--projects" => {
                result.projects = Some(args.next().ok_or("--projects needs a path")?.into())
            }
            "--output" => result.output = Some(args.next().ok_or("--output needs a path")?.into()),
            _ => return Err(format!("unknown argument: {arg}")),
        }
    }
    if scan && result.output.is_none() {
        return Err("scan requires --output".into());
    }
    if !scan && !scope {
        return Err(HELP.into());
    }
    Ok(result)
}

fn read_snapshot(target: &str) -> Result<Snapshot, String> {
    let response = Command::new("omnigraph")
        .args([
            "query",
            "--target",
            target,
            "--graph",
            &config::get().graph,
            "--branch",
            "main",
            "-e",
            SOURCE_QUERY,
            "--format",
            "json",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    if !response.status.success() {
        return Err(format!(
            "graph read failed: {}",
            String::from_utf8_lossy(&response.stderr)
        ));
    }
    serde_json::from_slice(&response.stdout).map_err(|error| error.to_string())
}

fn capture(args: &Args, home: &Path) -> Result<Manifest, String> {
    let projects: ProjectMap = match &args.projects {
        Some(path) => fs::read(path)
            .map_err(|error| {
                format!(
                    "Cannot read reviewed project map {}: {error}",
                    path.display()
                )
            })
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))?,
        None => projects::derive(config::policy(), home)?,
    };
    Ok(Manifest::capture(home, projects, config::policy()))
}

fn write_projects(args: &[String], home: &Path) -> Result<u8, Box<dyn std::error::Error>> {
    let output = match args {
        [flag, path] if flag == "--output" => PathBuf::from(path),
        _ => return Err("usage: omnigraph-ingest projects --output MAP.json".into()),
    };
    let map = projects::derive(config::policy(), home)?;
    report::save_new(&output, &serde_json::to_value(&map)?)?;
    println!(
        "{}",
        json!({"project_map":output,"projects":map.rules.len()})
    );
    Ok(0)
}

fn validate_manifest(args: &[String], home: &Path) -> Result<u8, Box<dyn std::error::Error>> {
    let mut path = None;
    let mut selected_paths = Vec::new();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or("manifest validation flag needs a path")?;
        match flag.as_str() {
            "--manifest" if path.is_none() => path = Some(PathBuf::from(value)),
            "--source-path" => selected_paths.push(PathBuf::from(value)),
            _ => return Err("usage: omnigraph-ingest validate-manifest --manifest MANIFEST.json [--source-path PATH]...".into()),
        }
    }
    let path = path.ok_or("--manifest is required")?;
    let manifest: Manifest = serde_json::from_slice(&fs::read(path)?)?;
    manifest.validate(config::policy(), now_ms(), DEFAULT_MAX_AGE_HOURS)?;
    if manifest.home != home
        || manifest.roots
            != config::policy()
                .folders
                .iter()
                .map(|root| home.join(root))
                .collect::<Vec<_>>()
    {
        return Err("manifest belongs to another workstation or source-root set".into());
    }
    let map = config::get()
        .project_map(home)
        .ok_or("manifest reuse requires a configured reviewed project map")?;
    let map: ProjectMap = serde_json::from_slice(&fs::read(map)?)?;
    if report::canonical_fingerprint(&map)? != report::canonical_fingerprint(&manifest.projects)? {
        return Err("manifest uses a different reviewed project map".into());
    }
    for path in &selected_paths {
        let observed = manifest
            .files
            .iter()
            .find(|file| &file.path == path)
            .ok_or("selected source is absent from manifest")?;
        let uri = url::Url::from_file_path(path).map_err(|_| "invalid selected source path")?;
        omnigraph_ingest_core::check::checked_path(config::policy(), home, uri.as_str())?;
        if observed.error.is_some()
            || fs::symlink_metadata(path)?.file_type().is_symlink()
            || observed.content_hash.as_deref()
                != Some(&omnigraph_ingest_core::check::hash_file(path)?)
        {
            return Err("selected source changed or cannot be verified against manifest".into());
        }
    }
    println!(
        "{}",
        json!({"valid":true,"binding":report::manifest_binding(&manifest)?,"checked_paths":selected_paths})
    );
    Ok(0)
}

fn split_config(args: Vec<String>) -> Result<(Option<PathBuf>, Vec<String>), String> {
    let mut config = None;
    let mut rest = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--config" {
            if config.is_some() {
                return Err("duplicate --config".into());
            }
            config = Some(args.next().ok_or("--config needs a path")?.into());
        } else {
            rest.push(arg);
        }
    }
    Ok((config, rest))
}

fn run() -> Result<u8, Box<dyn std::error::Error>> {
    let (config_path, args) = split_config(env::args().skip(1).collect())?;
    if args.first().is_some_and(|arg| arg == "--version") {
        println!("omnigraph-ingest {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    let help = args.iter().any(|arg| arg == "--help" || arg == "-h");
    let home = PathBuf::from(env::var("HOME")?);
    if args.first().is_some_and(|arg| arg == "init") && !help {
        return setup::init(&args[1..], &config::path(config_path, &home), &home);
    }
    if !help {
        config::init(config_path, &home)?;
    }
    if let Some(result) = pipeline::dispatch(&args) {
        return result;
    }
    if help {
        println!("{HELP}");
        return Ok(0);
    }
    if args.first().is_some_and(|arg| arg == "validate-manifest") {
        return validate_manifest(&args[1..], &home);
    }
    if args.first().is_some_and(|arg| arg == "projects") {
        return write_projects(&args[1..], &home);
    }
    let args = parse(args, &home)?;
    if args.scan {
        let manifest = capture(&args, &home)?;
        let output = args.output.as_ref().expect("scan output checked");
        report::save_new(output, &serde_json::to_value(&manifest)?)?;
        println!(
            "{}",
            json!({"manifest":output,"files":manifest.files.len(),"scan_errors":manifest.inventory.errors.len()})
        );
        return Ok(0);
    }
    let manifest = capture(&args, &home);
    let now = now_ms();
    let destination = args.output.clone().unwrap_or_else(|| {
        config::get()
            .report_directory(&home)
            .join(format!("{now}.json"))
    });
    let manifest_document = manifest
        .as_ref()
        .ok()
        .map(serde_json::to_value)
        .transpose()?;
    let document = report::build(
        manifest,
        || read_snapshot(&args.target),
        config::policy(),
        args.project.as_deref(),
        DEFAULT_MAX_AGE_HOURS,
        now,
    )?;
    let paired_manifest = destination.with_extension("manifest.json");
    if document.get("binding").is_some() {
        if destination.exists() {
            return Err("report destination already exists".into());
        }
        report::save_new(
            &paired_manifest,
            &manifest_document.ok_or("bound manifest is missing")?,
        )?;
    }
    report::save_new(&destination, &document)?;
    println!(
        "{}",
        json!({"status":document["status"],"projects":document["projects"],"report":destination,"manifest":if document.get("binding").is_some() {Some(paired_manifest)} else {None}})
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
