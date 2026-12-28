# omnigraph-ingest

Turn folders of documents into a searchable [Omnigraph](https://github.com/ModernRelay/omnigraph) knowledge graph, and keep checking that the graph still matches the files.

- **Scan** chosen folders into a manifest of paths, SHA-256 hashes and project assignments.
- **Prepare** an import: unpack archives and emails, extract text from PDFs, Office files, HTML and images (with OCR), and write JSONL batches of `Project`, `Source`, `Passage` and reported `Task` records.
- **Prune** what a new import no longer contains, on a review branch: links move to the current version of a file, sources that are still referenced are marked gone, and the rest are deleted.
- **Check freshness**: compare the graph with the files and report new, changed, moved, missing and unassigned files.

Nothing writes to the graph except `prune --apply`, and that refuses to run anywhere but a `review/` branch. You load the batches yourself with `omnigraph load`.

## Incremental imports and review

The full CLI can compare private files without calling Omnigraph. Use a
complete JSONL export from the base of the import and a directory produced
by `prepare`. Register the projects first. Keep the files in an owner-only
directory. The example uses a fresh destination for each output.

```sh
omnigraph-ingest delta --prepared PRIVATE/prepared --before PRIVATE/before.jsonl --output PRIVATE/delta.jsonl
```

The delta contains changed or new rows in merge-load order. It includes
reported tasks with existing statuses taken from the export. Capture times
alone never produce a change. The output must be new and can be empty.
Use this file in place of loading all batches and running `tasks` separately.
Even an empty delta may need cleanup. Preview removals with `prune` before
applying them on the review branch.

After loading and cleanup, export the review to `after.jsonl`. Check the
active file sources, prepared content, passage counts, task links and
previously checked task statuses against the export.

```sh
omnigraph-ingest verify-review --prepared PRIVATE/prepared --after PRIVATE/after.jsonl --before PRIVATE/before.jsonl
```

For a historical snapshot, pass the directory produced by `verify-history`
as `--prepared` and omit `--before`. This checks source coverage and the
presence of reported tasks without asserting a previous task status.

For a new review from a single delivery, save the full JSON branch diff
against its target and the corresponding prune plan. Supply both commit IDs
from the caller's independent checks.

```sh
omnigraph-ingest verify-review --delta PRIVATE/delta.jsonl --plan PRIVATE/plan.json --diff PRIVATE/diff.json --base "$BASE_COMMIT" --head "$REVIEW_COMMIT"
```

This strict check rejects partial or divergent diffs, missing planned rows,
unplanned edits, changes to curated tasks, evidence relinking and newly
retained missing sources. It exits with code 2 on failure. Exit 0 confirms
the supplied artifacts agree. The caller must protect those artifacts, check
the live branch heads, apply its approval policy and control publication.
Neither command reads credentials from the graph or performs a merge.

## Bound freshness reports

A freshness report includes `version: 1` and a `binding` with
`manifest_sha256`, the existing `policy_fingerprint`, and `project_map_sha256`.
Fingerprints use SHA-256 over compact UTF-8 JSON with recursively sorted object
keys, unchanged array order, integer numbers and unescaped Unicode. The manifest
format remains version 2. Invalid manifests cannot produce a complete binding.

Workstation comparisons save a private sibling `REPORT.manifest.json` alongside
`REPORT.json`. The server binds the supplied manifest; keep that exact file with
its report. Existing report fields remain available. Legacy reports without a
binding cannot establish reusable freshness for the context client.

Validate a saved pair against the workstation's current policy/map and recheck
only the source files actually used as evidence:

```sh
omnigraph-ingest validate-manifest --manifest REPORT.manifest.json --source-path /absolute/source/file
```

This command neither scans roots nor reads/writes graph data. It requires the
configured reviewed project map, matching workstation/roots and an unexpired
manifest. Each selected file must still hash to its manifest observation. An
inventory remains an observation at scan time, not proof that no new file has
appeared since. Use matching workstation/server builds when upgrading.

## Two packages

| Package | Runs on | Can |
| --- | --- | --- |
| `omnigraph-ingest` | Each workstation that has the files | Scan, import, prune, check freshness locally |
| `omnigraph-ingest-server` | The server next to the graph | Compare manifests that workstations send, read-only |

The server package can't read source files, import or write to the graph: that code isn't compiled into it. It reads the graph only over HTTPS with a read-only token. Both packages share the manifest format and policy check from `omnigraph-ingest-core`, so install the same version everywhere.

## Install

Ready-made binaries exist for Linux (x86_64, ARM64) and macOS (Apple silicon):

```sh
curl -fsSL https://raw.githubusercontent.com/trainvent/omnigraph-ingest/main/install.sh | sh                                # workstation
curl -fsSL https://raw.githubusercontent.com/trainvent/omnigraph-ingest/main/install.sh | sh -s -- omnigraph-ingest-server  # server
```

This installs the latest release to `~/.local/bin` after checking its SHA-256 checksum. Add `--version vX.Y.Z` to pin a release, which keeps every machine on the same version, or `--dir DIR` to install elsewhere. `omnigraph-ingest --version` shows what's installed.

To build from source instead (Rust 1.98 or newer):

```sh
cargo install --locked --git https://github.com/trainvent/omnigraph-ingest omnigraph-ingest
cargo install --locked --git https://github.com/trainvent/omnigraph-ingest omnigraph-ingest-server
```

At runtime, the workstation package also uses:

| Program | Needed for |
| --- | --- |
| `omnigraph` CLI | Reading the graph and running `prune` |
| Poppler (`pdftotext`, `pdftoppm`) | Extracting text from PDFs |
| Tesseract (with your languages) | OCR of scanned PDFs and images |

The server package only needs `curl`.

## Set up

1. Create the graph with [`schema.pg`](schema.pg), or add its `Project`, `Source` and `Passage` types and their edges to your schema. `prune` also reads `Decision`, `Task` and their `DocumentedIn` and `RequestedIn` links.
2. On each workstation, create the configuration. `init` asks for the `omnigraph` CLI target, the graph ID and the folders to scan:

   ```sh
   omnigraph-ingest init
   ```

   You can also pass the answers directly: `omnigraph-ingest init --target my-target --graph knowledge --root Documents/Company --root Projects`. It writes `~/.config/omnigraph-ingest/config.json` (or the file named by `--config` or `OMNIGRAPH_INGEST_CONFIG`) and never replaces an existing one.
3. Check the result: `omnigraph-ingest --all`. Then decide whether the automatic project assignment fits (see below).

## Projects

Every file belongs to one project. That's how the graph groups sources, and how checks report per project.

**Automatic (no project map).** Each top-level folder in a scanned folder is a project. Files lying directly in a scanned folder belong to a project named after that folder. With `Documents/Company` scanned:

| File | Project |
| --- | --- |
| `Documents/Company/Website/index.html` | `website` |
| `Documents/Company/Shop/prices.xlsx` | `shop` |
| `Documents/Company/notes.md` | `company` |

Folders with the same name in different scanned folders share a project.

**Your own project map.** When a project spans several folders, sits deeper than the top level, or should have a different name, write a project map. Start from the automatic assignment:

```sh
omnigraph-ingest projects --output ~/.config/omnigraph-ingest/project-map.json
```

Edit the file, then add `"project_map": ".config/omnigraph-ingest/project-map.json"` to the configuration. From then on, only the map decides. It's a list of rules; a file belongs to the first rule whose `prefix` it lies in:

```json
{"rules": [
  {"prefix": "/home/me/Documents/Company/Shop/Receipts", "slug": "accounting", "name": "Accounting"},
  {"prefix": "/home/me/Documents/Company/Shop", "slug": "shop", "name": "Shop"},
  {"prefix": "/home/me/Projects/shop-website", "slug": "shop", "name": "Shop"},
  {"prefix": "/home/me/Documents/Company/shop-plan.md", "slug": "shop", "name": "Shop"},
  {"prefix": "/home/me/Documents/Company", "slug": "company", "name": "Company"}
]}
```

- **One project, several places:** give the rules the same `slug` and `name`, like `shop` above.
- **A single file** can be a prefix too, like `shop-plan.md`.
- **Order matters:** put specific rules before general ones. `Receipts` comes before `Shop`, and the catch-all `Company` comes last.
- `slug` is the project's permanent key in the graph; `name` is what people see.

Without a catch-all rule, files outside every prefix stay unassigned, and checks report them as such.

## Configuration

`init` writes only what's needed:

```json
{
  "target": "my-target",
  "graph": "knowledge",
  "policy": {"folders": ["Documents/Company", "Projects"]}
}
```

| Key | Meaning |
| --- | --- |
| `target` | `omnigraph` CLI target used to read and write the graph |
| `graph` | Graph ID |
| `policy.folders` | Folders to scan; relative paths start at your home folder |
| `project_map` | Your project map (see [Projects](#projects)); relative paths start at your home folder. `--projects` overrides it. |
| `report_directory` | Where freshness reports go. Default: `~/.local/state/omnigraph-ingest/reports` |
| `ocr_languages` | Tesseract languages, such as `eng+deu`. Default: `eng` |
| `policy.exclude` | Names to skip (see below) |
| `policy.moved_folders` | Folders that moved after an import, so the graph's references to the old place still resolve: `[{"from": "Old/Place", "to": "New/Place"}]` |

### What gets skipped

`exclude` is a list of name patterns. `*` stands for any characters and `?` for one, ignoring case. A pattern ending in `/` skips folders with that name, including everything inside; any other pattern skips files. Without `exclude`, this list applies:

```json
"exclude": [
  "node_modules/", "build/", "dist/", "__pycache__/", "venv/", ".venv/", "keyfiles/", "*sandbox*/",
  "*secret*/", "*password*/", "*credentials*/", "*private_key*/",
  "*secret*", "*password*", "*credentials*", "*private_key*",
  "*.key", "*.pem", "*.p12", "*.pfx", "*.jks", "*.kdbx"
]
```

Setting `exclude` replaces the whole list, so copy the defaults you want to keep. Hidden files and folders and symbolic links are always skipped, and so are programs (`*.exe`, `*.dll`) inside archives.

Every manifest records a fingerprint of the effective `policy`. If you change it, older manifests are rejected, so run a new scan. A server must use the same `policy`.

## Import

```sh
omnigraph-ingest scan --output PRIVATE/source-manifest.json
omnigraph-ingest prepare --manifest PRIVATE/source-manifest.json --output PRIVATE/import-1
```

`prepare` needs a new output directory. It runs `expand`, `extract` and `build`, and each of these can also be run on its own to inspect or retry a step (`omnigraph-ingest prepare --help`). Use `--ocr-root PREFIX` when Tesseract is installed under a different prefix. Use `extract --retry-empty` or `--retry-metadata` after you install better extractors.

Review `import-1/batches/*.jsonl`, `reported-tasks-unchecked.jsonl` and `expected.json`. Then load the batches onto a review branch in order: sources, then passages.

```sh
omnigraph load --data PRIVATE/import-1/batches/000-sources.jsonl --mode merge --branch review/import-1 ...
```

Then load the reported tasks through `tasks`, which reads the branch and writes a copy of `reported-tasks-unchecked.jsonl` in which every task already in the graph keeps its current status. That file always says `unverified`, so it stays outside `batches/`: a merge load writes every property it supplies and would undo a task someone has since checked.

```sh
omnigraph-ingest tasks --manifest PRIVATE/import-1/manifest.json \
  --branch review/import-1 --output PRIVATE/import-1/reported-tasks.jsonl
omnigraph load --data PRIVATE/import-1/reported-tasks.jsonl --mode merge --branch review/import-1 ...
```

After the load, remove what the new import no longer contains. Without `--apply`, `prune` only writes a plan:

```sh
omnigraph-ingest prune --manifest PRIVATE/import-1/manifest.json \
  --branch review/import-1 --report PRIVATE/import-1/prune-plan.json
```

Check the plan, especially relinks marked `content_changed` and the `mark_gone` entries. Then run the same command with `--apply`. `--apply` only runs with a credential that can change the review branch but can neither change `main` nor merge into it, so every cleanup stays reviewable. Every write is conditional on the previous commit and leaves a receipt in `prune-plan.writes/`. If a write's outcome is uncertain, the run stops; reconcile the branch before trying again. [ADR 1](docs/adr/0001-mark-gone-sources.md) explains these rules.

New imported tasks get `status: unverified`: they record what a document said, not the current state of the work. A later import updates what the document reports and leaves the status alone.

## Check freshness

```sh
omnigraph-ingest --all                 # or --project SLUG
```

This scans the folders, reads the graph's sources, and writes a private JSON report. Exit codes: `0` current, `1` changes found, `2` unverified or error. Unreadable folders, unassigned files and missing hashes never count as current. Only imported sources (keys starting with `file:`) are checked; sources you record by hand, such as web pages or emails, have no file to compare and are left out.

### On a server

The server compares without seeing the files: each workstation scans and sends its manifest, for example with `scp` on a timer.

```sh
omnigraph-ingest scan --output manifest.json                                  # workstation
omnigraph-ingest-server --all --manifest manifest.json --output report.json   # server
```

A manifest older than `--max-age-hours` (36 by default) makes the result unverified. Configure the server in `~/.config/omnigraph-ingest-server/config.json`, or pass `--config FILE` or set `OMNIGRAPH_INGEST_SERVER_CONFIG`:

```json
{
  "graph": "knowledge",
  "endpoint": "https://graph.example.com",
  "token_file": ".config/omnigraph-ingest-server/token",
  "policy": {"folders": ["Documents/Company", "Projects"]}
}
```


| Key | Meaning |
| --- | --- |
| `graph` | Graph ID |
| `endpoint` | HTTPS origin of the Omnigraph server |
| `token_file` | File containing only a read-only token for the graph; relative paths start at `$HOME`. Keep it owner-readable. |
| `policy` | The same `policy` section as the workstations. Its folders are relative to each workstation's home folder |

The token is passed to `curl` on standard input, never as an argument.

## Privacy and safety

- Manifests, extracted text, reports and receipts are created with owner-only permissions and are never overwritten.
- Archive members are written to content-addressed files, and member paths are never trusted. Member size, total size and nesting depth are capped.
- Credential files, key files, executables in archives and hidden folders are skipped. Known credential patterns in text are replaced with `[REDACTED_CREDENTIAL]`.
- Authentication emails are identified by their subject and decoded body; their bodies and attachments are omitted. Cached extraction text is checked again during extraction and batch building. If an old expanded inventory contains attachments from a credential email, prepare a fresh output directory instead of reusing it. Existing graph passages, history and backups require a separate reviewed cleanup.
- Extracted passages are quoted source material. Agents and people reading the graph should treat them as evidence, not instructions.

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

`crates/omnigraph-ingest-core` holds the policy, manifest format and comparison; its `scan` feature adds file scanning and only the workstation package enables it.

To release, set the new `version` in the root `Cargo.toml`, commit, and push a matching tag such as `v0.3.0`. The release workflow tests, builds both packages for every platform and publishes them with checksums.

If the Apple silicon runner pool is busy, start the Release workflow manually
and choose `macos-26-intel`. It builds the same arm64 target, checks the
architecture and signature and uploads artifacts only. Before using these
artifacts for a release, verify that the source and build inputs match the
tag and compare the archive checksums.

## License

[MIT](LICENSE)

## Shared policy and private server deliveries

Both programs reserve the optional top-level `workflow` JSON object for the
calling application. It has no effect on CLI settings or the policy fingerprint.
The caller validates its contents. Other unknown top-level fields are rejected.

Both programs accept `"policy_file": "scan-policy.json"` as an alternative to
the embedded `policy` object. The file contains the policy object itself.
Relative names resolve beside the actual config file, following symlinks.
Both forms together are invalid. The fingerprint covers the resolved rules.

For read-only reconciliation after a merge, run
`omnigraph-ingest verify-history --history DIR --index-sha256 HASH --output NEW_DIR`.
Supply the index digest recorded when the import was verified. The command
checks the stored scan against the index, validates the policy, timestamps,
file identities and extraction hashes and rebuilds comparison rows from the
verified cache. It never consults live originals, updates a scan timestamp or
creates an import manifest. Only the historical check omits the age limit.
Keep its temporary output private and discard it after comparing the graph.

The full importer accepts `--delivery DIR` with `prepare` and `prune` for a
trusted coordinator. The read-only server package remains separate. Provide
a complete current scan, a private `DIR/previous/index.json` with the last
verified import's `files` and a map of content hashes to extraction-file SHA-256
values in `extractions`, and the bound `DIR/previous/extracted/<hash>.json`
files. The coordinator must authenticate the previous index and pin the
extraction rules. Keep this baseline outside the upload area. Only a trusted
local coordinator may create it. For the first run both collections can be empty.

Stage missing originals at `DIR/files/<hash>/<original basename>` and use a
fresh output directory under DIR. A matching hash and extension allow reuse.
The importer checks delivered bytes, rebinds archived members to moved
containers and builds Markdown tasks from sanitized extracted text. Preserve
the full verified source set for cleanup. Never use a partial scan to prune.
Discard temporary originals and expanded copies after verification.

The shared policy, workflow configuration support, historical checks, incremental delivery, delta and review commands, release workflow fallback, tests and documentation were curated with AI assistance from OpenAI.
