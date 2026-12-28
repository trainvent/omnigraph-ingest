# Try a local import

[Overview](../../README.md) · [Configuration](configuration.md) · [Import and review](imports.md)

## Prepare one document

Install [the full CLI](../../README.md#install) and run these commands in a POSIX shell. The commands create one Markdown file in a new directory under your home folder. This example uses a separate configuration and runs offline. The `demo` target and graph are placeholders.

```sh
demo=$(mktemp -d "$HOME/ingest-demo.XXXXXXXX")
mkdir "$demo/notes"
printf '%s\n' 'The launch meeting is on Friday.' > "$demo/notes/launch.md"

omnigraph-ingest init --config "$demo/config.json" \
  --target demo --graph demo --root "$demo/notes"
omnigraph-ingest scan --config "$demo/config.json" --output "$demo/scan.json"
omnigraph-ingest prepare --config "$demo/config.json" \
  --manifest "$demo/scan.json" --output "$demo/import"
```

Continue directly from `init` to `scan` as shown above. The `--all` hint from `init` is for a configured graph connection.

Look for **one source and one passage** in the final JSON summary. The loadable records are in `$demo/import/batches/`. The original file stays in `$demo/notes/`.

To inspect the text that would enter the graph, run the following command. The first line should include `The launch meeting is on Friday.`

```sh
head -n 1 "$demo/import/batches/001-passages.jsonl"
```

## Load and verify the local graph (optional)

Run this in the same shell with the `omnigraph` CLI installed (tested with 0.18.0). This step downloads the v0.5.0 schema and creates a standalone graph in the example directory.

```sh
curl -fsSL https://raw.githubusercontent.com/trainvent/omnigraph-ingest/v0.5.0/schema.pg \
  -o "$demo/schema.pg"
graph="file://$demo/graph.omni"
omnigraph init "$graph" --schema "$demo/schema.pg"
for batch in "$demo"/import/batches/*.jsonl; do
  omnigraph load --target "$graph" --mode merge --data "$batch"
done
omnigraph export --target "$graph" > "$demo/after.jsonl"
omnigraph-ingest verify-review --config "$demo/config.json" \
  --prepared "$demo/import" --after "$demo/after.jsonl"
```

Omnigraph may report missing indexes on the new graph. The export check works without those indexes. The last command should print `{"sources":1,"status":"verified"}`. The graph, export and example configuration all live under `$demo`. You can remove that directory when finished.

The local graph is self-contained. For a shared graph, follow [Import and review](imports.md) and work on a review branch.
