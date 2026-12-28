# Server and automation

[Overview](../../README.md) · [Configuration](configuration.md) · [Import and review](imports.md)

## Server checks

`omnigraph-ingest-server` compares a workstation manifest with the graph over HTTPS using `curl` and a read-only token. It has no scanner, importer or graph writer. Use the same release of both CLIs and the same effective scan policy.

```sh
curl -fsSL https://raw.githubusercontent.com/trainvent/omnigraph-ingest/main/install.sh | sh -s -- omnigraph-ingest-server
```

The installer supports `--version v0.5.0` to pin a release and `--dir DIR` to change the destination. Set up a private `~/.config/omnigraph-ingest-server/config.json`. The CLI also accepts `--config FILE` or `OMNIGRAPH_INGEST_SERVER_CONFIG`.

```json
{
  "graph": "knowledge",
  "endpoint": "https://graph.example.com",
  "token_file": ".config/omnigraph-ingest-server/token",
  "policy": {"folders": ["Documents/Company", "Projects"]}
}
```

Use the server's HTTPS origin as `endpoint`. The token file must contain only the read-only token. Restrict its permissions to the server user. A relative token path starts at the server user's home. The policy folders refer to the workstation. Both programs support a shared [policy file](configuration.md#workstation).

On the workstation, create a fresh manifest.

```sh
omnigraph-ingest scan --output manifest.json
```

Transfer it privately to the server. In the directory containing the received file, run the comparison with a new output path.

```sh
omnigraph-ingest-server --all --manifest manifest.json --output report.json
```

Use `--project SLUG` for one project. The default `--max-age-hours` is 36. A new report cannot make an overdue scan current. Both CLIs use the same [freshness exit codes](../../README.md#check-freshness). Only sources with keys starting with `file:` participate. Manually entered references are outside the comparison.

## Report validation

Report version 1 includes a `binding` with `manifest_sha256`, `policy_fingerprint` and `project_map_sha256`. The manifest format is version 2. Fingerprints use SHA-256 over compact UTF-8 JSON with recursively sorted keys, preserved array order, integer numbers and unescaped Unicode.

A bound workstation report named `report.json` has a sibling `report.manifest.json`. Server reports use the exact manifest supplied to the server. Keep each pair together. A missing or incomplete binding prevents reuse.

To check selected evidence on the original workstation, configure a reviewed project map and use the exact path recorded in the manifest.

```sh
omnigraph-ingest validate-manifest --manifest report.manifest.json \
  --source-path "$HOME/Documents/Company/notes.md"
```

The command checks the scan age, policy, project map, workstation paths and selected file hashes. It prints a binding. The caller must compare it with the report binding and check the report status and graph commit. The command does not query the graph or rescan folders for new files.

## Historical verification

Use the full CLI to reconstruct a previous import from a private history directory. Supply the index digest saved when the import was verified.

```sh
omnigraph-ingest verify-history --history "$history" \
  --index-sha256 "$index_sha256" --output "$work/rebuilt"
omnigraph-ingest verify-review --prepared "$work/rebuilt" --after "$work/after.jsonl"
```

The history contains `scan.json`, `index.json` and `extracted/`. The first command checks file identities, timestamps, policy, the index and extraction digests. It needs a new output directory. The second compares the rebuilt rows with a saved graph export. Without `--before` it cannot compare task statuses with an earlier graph.

Historical reconstruction omits the scan age limit. It never refreshes the scan, reads the original files or creates an import manifest. Discard temporary comparison files after verification.

## Partial file deliveries

A trusted coordinator can run the full CLI on a server with `prepare --delivery DIR` and `prune --delivery DIR`. Supply a complete current scan even when only some original files need transferring.

| Relative to `DIR` | Contents |
| --- | --- |
| `previous/index.json` | Previous verified import's `files` and an `extractions` map from content hashes to extraction-file SHA-256 digests |
| `previous/extracted/<hash>.json` | Verified cached extractions |
| `files/<hash>/<original basename>` | Original bytes for files that cannot be reused |

For the first run, both index collections can be empty. Authenticate the previous index, pin the extraction rules and protect the baseline from uploads. Use a fresh output directory under `DIR`.

The importer verifies delivered bytes, reuses matching content hashes and extensions, rebinds archived members to moved containers and builds Markdown tasks from sanitized extracted text. Keep the complete source set for cleanup. Discard temporary originals and expanded copies after verification.

## Development

Build from source with Rust 1.98 or newer. From a checkout you can install either package and run the workspace checks.

```sh
cargo install --locked --path crates/omnigraph-ingest
cargo install --locked --path crates/omnigraph-ingest-server
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The shared core crate owns the policy, manifest and comparison logic. Only the full package enables its `scan` feature.

To release, update the workspace version, internal dependency and lockfile, commit the changes and push a matching `vX.Y.Z` tag. The [release workflow](../../.github/workflows/release.yml) tests and packages both programs and publishes checksums.

If the Apple silicon runner pool is busy, start the workflow manually and choose `macos-26-intel`. It builds the same arm64 target, checks the architecture and signature and uploads artifacts only. Before using these artifacts for a release, verify that the source and build inputs match the tag and compare the archive checksums.
