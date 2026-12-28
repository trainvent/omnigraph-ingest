# omnigraph-ingest

Prepare documents for [Omnigraph](https://github.com/ModernRelay/omnigraph) and check whether the graph still matches the files on disk. The CLI turns folders into JSONL records for projects, sources, text passages and tasks reported in Markdown.

[Install](#install) · [Local example](docs/dev/local-example.md) · [Workflows](#choose-a-workflow) · [Server checks](docs/dev/automation.md#server-checks)

## Install

Use the full CLI on Linux (x86_64 or ARM64) or macOS (Apple silicon).

```sh
curl -fsSL https://raw.githubusercontent.com/trainvent/omnigraph-ingest/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
omnigraph-ingest --version
```

The installer checks the [release](https://github.com/trainvent/omnigraph-ingest/releases/latest) checksum and installs to `~/.local/bin`. For read-only checks on a server, install [`omnigraph-ingest-server`](docs/dev/automation.md#server-checks) instead.

You can scan and prepare documents offline. Reading or loading a graph requires the `omnigraph` CLI. PDF and image extraction use [additional tools](docs/dev/imports.md#prepare-a-complete-inventory).

## Choose a workflow

| Goal | Commands | Result |
| --- | --- | --- |
| [Configure your own folders](docs/dev/configuration.md) | `init`, `projects` | Scan rules and project assignments |
| [Prepare a first import](docs/dev/imports.md) | `scan`, `prepare` | A file manifest and JSONL batches |
| [Update an existing graph](docs/dev/imports.md#incremental-import) | `delta`, `prune` | Changed rows and a cleanup plan |
| [Check a review](docs/dev/imports.md#verify-the-result) | `verify-review` | Validation of a graph export or branch diff |
| [Check for changes on disk](#check-freshness) | `--all` or `--project SLUG` | A freshness report for `main` |
| [Check a saved inventory](docs/dev/automation.md#historical-verification) | `verify-history` | Comparison rows rebuilt from cached extractions |

**Graph writes are explicit.** Use `omnigraph load` to load batches. The only ingest command that changes graph data is `prune --apply`, which requires a `review/` branch and restricted credentials. Your application controls scheduling, approval and merging.

## Check freshness

Run this after [configuring an Omnigraph target and graph ID](docs/dev/configuration.md).

```sh
omnigraph-ingest --all
```

The check compares local files with imported sources on `main` and prints the report path. Use `--project SLUG` to limit the report to one project.

| Exit code | Meaning for freshness checks |
| --- | --- |
| `0` | The checked sources are current. |
| `1` | Changes were found. Inspect the report before importing. |
| `2` | Verification was incomplete or failed. Check the report and standard error. |

## Data handling

Keep manifests, extracted text, exports and reports private and outside scanned folders. Review [exclusions and redaction limits](docs/dev/configuration.md#exclusions-and-privacy) before importing sensitive documents. Treat passages as quoted source material. Tasks extracted from documents start as `unverified`.

## Development

[Build, test and release](docs/dev/automation.md#development) · [Graph schema](schema.pg) · [Cleanup rationale](docs/adr/0001-mark-gone-sources.md) · [MIT license](LICENSE)

The shared policy, workflow configuration support, historical checks, incremental delivery, delta and review commands, release workflow fallback, tests, README and linked usage guides were curated with AI assistance from OpenAI.
