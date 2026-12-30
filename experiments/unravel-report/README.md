# DeskKeeper · Unravel report experiment (B1)

A small **read-only companion**, not a replacement for `dk.exe`. It consumes an existing `deskkeeper-export-v1` JSON export (schema version 1, either raw or a successful `--json` envelope) and prints one JSON summary. It does not open SQLite, enumerate files, run DeskKeeper, move assets, modify system settings, invoke a model, or perform any authorization action. It does not claim to verify evidence or inspect the underlying asset; it reports the evidence tags recorded in the export.

The Python standard-library adapter validates the JSON, rejects ambiguous duplicate keys/IDs, and converts only status, evidence level and source to fixed-width records. The compiled **Unravel** program owns all seven counts, including which records need review. Unknown enum values are retained as unknown, not silently treated as safe. Output includes the exact input SHA-256, no asset path or ID. Counts may overlap; `review_required` is a triage hint, never a migration decision. In particular DeskKeeper itself does not launch applications: `app_launch_verified` remains a claim needing review even if its source says `dk`.

Limits: at most 100,000 records and 32 MiB JSON, no partial report on rejection; the native DeskKeeper exporter itself caps its asset query at 100,000 rows, so a valid report describes only the supplied export, not necessarily the complete database. The adapter validates the reporting projection (ID/status/evidence level/source) rather than every non-reporting field of the export. The engine accepts a `DKR1` prefix and exactly three coded bytes per record (max 300,004 bytes). Engine status 2 rejects malformed input. The adapter rejects nonfinite JSON, duplicate engine arguments, symlinks and non-regular inputs; it bounds reads, engine runtime and response output. The exact B1 ELF SHA-256 `489f08fa2b5126022ad4c12269d5712a885dc81013b107fb0bc10f8e42b75646` is pinned. It executes a kernel-sealed in-memory snapshot of those verified bytes, not the caller-supplied path. Linux/WSL2 with memfd sealing is required; unsupported sealing fails closed. This is not a sandbox against a compromised host or kernel. No proof was run: `--unproved` is explicit. The current engine is Linux x86-64 / WSL2, **not** a native Windows PE executable.

## Build and run in an isolated Linux / WSL checkout

Use the already-reviewed compiler from Unravel candidate `693556bb0db7a10dd5aa9c6f43244303813b0258`, CI run `52486539391`, artifact `18147087971` (ZIP SHA-256 `9e184d48c61955232dc0747799b0f2edfbe793b93017a9801963831b761cb15c`). The checkout must have its matching libraries, `editors/toolchain.sh` and executables installed at the standard build paths, no editor redirect. Do not replace your normal toolchain. The release compiler hash is enforced in `build.sh`; the matching library checkout is an explicit prerequisite.

```sh
mkdir -p /tmp/dk-report-b1-example
bash build.sh /absolute/path/to/reviewed/Unravel /tmp/dk-report-b1-example
DK_REPORT_ENGINE=/tmp/dk-report-b1-example/dk-unravel-report python3 test_report.py -v
python3 report.py --engine /tmp/dk-report-b1-example/dk-unravel-report /absolute/path/to/synthetic-export.json
```

The test suite creates only temporary synthetic exports, checks the input remains byte-identical and no extra output files appear. To generate a practice export from the Windows program, use a **new synthetic test database** with explicit `--db`, not your real default database; export JSON to a separate test location, then provide that file's WSL path. No Rust code or database schema was changed. Existing Windows native Rust tests still require their intended environment, and a real `dk.exe` synthetic export round trip is a separate local acceptance gate.
