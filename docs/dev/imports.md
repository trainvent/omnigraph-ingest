# Import and review

[Overview](../../README.md) · [Local example](local-example.md) · [Configuration](configuration.md) · [Server and automation](automation.md)

Use the full `omnigraph-ingest` CLI and a [configured Omnigraph target](configuration.md#workstation). These commands assume a graph with the [import schema](../../schema.pg), a target with review permissions and an unused branch name. Set the first two variables to the same values as in your ingest config. Run the steps in one shell and stop on any error.

## Prepare a complete inventory

```sh
target=my-target
graph=knowledge
branch=review/import-1
work=$(mktemp -d)
omnigraph-ingest scan --output "$work/scan.json"
omnigraph-ingest prepare --manifest "$work/scan.json" --output "$work/prepared"
```

Check that `scan_errors` is zero. Inspect `expected.json` and the JSONL files in `$work/prepared/batches/` before loading. Use a fresh output directory for each run. Keep it outside the scanned folders.

| Input | Additional software |
| --- | --- |
| Markdown, plain text, HTML, supported Office documents, ZIP and email | Built-in readers |
| PDF text | Poppler (`pdftotext`) |
| Scanned PDFs and images | Tesseract with the configured languages, plus `pdftoppm` for PDF pages |

`prepare` runs `expand`, `extract` and `build`. Use `omnigraph-ingest prepare --help` for individual step arguments. For a nonstandard OCR installation, set `--ocr-root`. After improving extraction support, use `extract --retry-empty` or `extract --retry-metadata` before rebuilding.

## Create a review branch

The shell function keeps all graph operations on the same target and graph. The export captures the starting state for the later checks.

```sh
run_graph() {
  omnigraph "$@" --target "$target" --graph "$graph"
}
run_graph branch create "$branch" --from main
run_graph export --branch "$branch" > "$work/before.jsonl"
```

Choose **one** of the two load paths below. Keep the branch free of concurrent edits. The commands below assume the variables and `run_graph` function from the preceding steps are still defined.

## First import

For a graph with no previous file import, load the source batch first, then the numbered passage batches. Run the task step only when the importer produced a task file.

```sh
(
  set -e
  for batch in "$work"/prepared/batches/*.jsonl; do
    run_graph load --mode merge --branch "$branch" --data "$batch"
  done
)
```

If all batches succeeded, load any reported tasks.

```sh
if [ -f "$work/prepared/reported-tasks-unchecked.jsonl" ]; then
  omnigraph-ingest tasks --manifest "$work/prepared/manifest.json" \
    --branch "$branch" --output "$work/tasks.jsonl" &&
  run_graph load --mode merge --branch "$branch" --data "$work/tasks.jsonl"
fi
```

Never load the unchecked file directly. `tasks` preserves the status of existing tasks and marks new ones as `unverified`. A document's reported status is separate from the current status in Omnigraph.

For a first import with no previous sources, continue to [Verify the result](#verify-the-result).

## Incremental import

Use this path when all projects already exist with matching names. `delta` compares the prepared records with the starting export and writes only new or changed rows. It preserves existing task statuses from that export and ignores changes to capture and modification times alone.

```sh
omnigraph-ingest delta --prepared "$work/prepared" \
  --before "$work/before.jsonl" --output "$work/delta.jsonl"
```

Inspect the delta. It includes task rows, so skip the separate task step.

```sh
if [ -s "$work/delta.jsonl" ]; then
  run_graph load --mode merge --branch "$branch" --data "$work/delta.jsonl"
fi
```

## Preview cleanup

An empty delta can still mean files disappeared. **Only use a complete inventory covering the full set of imported file sources.** A partial scan can make valid sources appear missing.

```sh
omnigraph-ingest prune --manifest "$work/prepared/manifest.json" \
  --branch "$branch" --report "$work/plan.json"
```

Inspect the proposed deletions, `relink` entries with `content_changed` and sources to `mark_gone`. [The cleanup decision](../adr/0001-mark-gone-sources.md) explains how references are preserved.

If cleanup is needed and the plan is approved, run the same command with `--apply` and a separate report path such as `"$work/applied.json"`. This recomputes the plan and writes to the branch. The credential must be able to change the review branch and must lack permission to change or merge into `main`. Each write depends on the previous commit. If a response is lost, check branch history and the receipts in `$work/applied.writes/` before retrying.

## Verify the result

Export the finished review. This offline check examines active file sources, passage counts and content, reported task links and the preservation of previously checked task statuses.

```sh
run_graph export --branch "$branch" > "$work/after.jsonl"
omnigraph-ingest verify-review --prepared "$work/prepared" \
  --before "$work/before.jsonl" --after "$work/after.jsonl"
```

For a single incremental delivery, also check the full branch diff against the delta and cleanup plan. Use the original `main` commit ID and the final review commit ID recorded independently by your workflow. Check that both live heads still match. Run this only for a nonempty diff.

```sh
run_graph branch diff "$branch" --into main --json > "$work/diff.json"
omnigraph-ingest verify-review --delta "$work/delta.jsonl" \
  --plan "$work/plan.json" --diff "$work/diff.json" \
  --base "${BASE_COMMIT:?Set the original main commit ID}" \
  --head "${REVIEW_COMMIT:?Set the verified review commit ID}"
```

The strict diff check rejects incomplete or divergent comparisons, missing planned rows, unexpected edits, changes to curated tasks, evidence relinking and newly retained missing sources. Both checks read local files. Exit `0` means verification succeeded. On exit `2`, stop and investigate. Your workflow controls approval, merge and branch closure.
