# Configuration

[Overview](../../README.md) · [Import and review](imports.md) · [Server and automation](automation.md)

## Workstation

For a shared graph, configure a target in the `omnigraph` CLI and use a graph with the types and keyed relationships in [schema.pg](../../schema.pg). The local quick start uses a standalone graph. Commands that query a graph by ID, such as `--all`, need a target that can resolve that ID.

Run `omnigraph-ingest init` for interactive setup, or supply an existing target, graph ID and folders. Replace the example values with your own.

```sh
omnigraph-ingest init --target my-target --graph knowledge \
  --root Documents/Company --root Projects
```

`init` refuses to replace an existing configuration. The CLI looks for `--config FILE`, then `OMNIGRAPH_INGEST_CONFIG`, then `~/.config/omnigraph-ingest/config.json`. A minimal file looks like this.

```json
{
  "target": "my-target",
  "graph": "knowledge",
  "policy": {"folders": ["Documents/Company", "Projects"]}
}
```

| Optional setting | Purpose |
| --- | --- |
| `project_map` | Path to [project rules](#projects). Use `--projects FILE` to override it for a scan or freshness check. |
| `report_directory` | Freshness reports default to `~/.local/state/omnigraph-ingest/reports`. |
| `ocr_languages` | Tesseract language codes. Default `eng`. Use `eng+deu` for English and German. |
| `policy.exclude` | File and folder names to skip. An explicit list replaces all defaults. |
| `policy.moved_folders` | Map old source paths to new ones, for example `[{"from":"Old/Place","to":"New/Place"}]`. |
| `policy_file` | Use a separate policy file in place of the inline `policy` object. |

Relative roots, project maps and report directories start at the user's home directory. Both CLIs resolve a relative `policy_file` beside the actual config file, following symlinks. The policy file contains the policy object itself, for example `{"folders":["Projects"]}`. Both programs reserve the optional top-level `workflow` object for the caller. It has no effect on scan rules. Other unknown top-level settings are rejected.

## Projects

By default, the first folder below a scan root determines the project. Files directly inside a root use the root name. Folders with the same name under different roots share a project.

| File under the `Documents/Company` root | Project |
| --- | --- |
| `Website/index.html` | `website` |
| `Shop/prices.xlsx` | `shop` |
| `notes.md` | `company` |

For custom assignments, generate a starting map and review it.

```sh
omnigraph-ingest projects --output "$HOME/.config/omnigraph-ingest/project-map.json"
```

Add `"project_map": ".config/omnigraph-ingest/project-map.json"` to your config. The first matching prefix wins. Put specific rules first. A prefix can point to a single file. Give related folders the same permanent `slug` and display `name`.

```json
{
  "rules": [
    {"prefix": "/home/me/Documents/Company/Shop/Receipts", "slug": "accounting", "name": "Accounting"},
    {"prefix": "/home/me/Documents/Company/Shop", "slug": "shop", "name": "Shop"},
    {"prefix": "/home/me/Projects/shop-website", "slug": "shop", "name": "Shop"},
    {"prefix": "/home/me/Documents/Company", "slug": "company", "name": "Company"}
  ]
}
```

A configured map replaces automatic assignment. Files outside every prefix stay unassigned and prevent complete verification.

## Exclusions and privacy

Rules match one name at a time, ignoring case. `*` matches any number of characters and `?` matches one. A trailing `/` selects a directory and its contents. Hidden entries and symbolic links are skipped. The archive reader also excludes `*.exe` and `*.dll`.

These are the default exclusions. **Supplying `exclude` replaces the entire list.** Keep the defaults you need and add any other sensitive file types, such as `*.p8`.

```json
{
  "exclude": [
    "node_modules/", "build/", "dist/", "__pycache__/", "venv/", ".venv/", "keyfiles/", "*sandbox*/",
    "*secret*/", "*password*/", "*credentials*/", "*private_key*/",
    "*secret*", "*password*", "*credentials*", "*private_key*",
    "*.key", "*.pem", "*.p12", "*.pfx", "*.jks", "*.kdbx"
  ]
}
```

Each manifest includes a fingerprint of the effective policy. After a policy change, scan again and update any server using the same policy.

- Store intermediate files outside the scan roots in a private directory. Manifests include paths and hashes. Exports and extracted passages can contain document text.
- Archives are filtered during expansion. Transferring an original ZIP can transfer excluded files inside it. Archive expansion limits member size, total size and nesting depth.
- The extractor replaces recognized credentials with `[REDACTED_CREDENTIAL]`. Review sensitive content before loading. Detection cannot identify every secret.
- Recognized authentication emails omit bodies and attachments. If an old expanded inventory contains those attachments, prepare a new import from scratch. Existing graph data, history and backups require separate review.
