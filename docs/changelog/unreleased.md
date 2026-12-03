# [Unreleased]

## `serve`: concurrency cap and thread control on `/scan`

### Added
- **Concurrency cap** — at most 2 `/scan` requests run at once (a CAS
  slot counter shared across connection threads). Excess requests get
  `429 Too Many Requests` with a `Retry-After` header and a JSON error
  body; the slot is released by an RAII guard on completion, error, or
  panic. `/impact` and `/scans` are unaffected — they stay cheap and
  uncapped. This keeps concurrent remote scans from saturating disk/CPU
  on a machine that is also running other workloads.
- **`?threads=N` query param** on `/scan` — overrides the scanner's
  thread count (`ScanOptions.num_threads`, clamped to a sane maximum).
  Invalid values get `400`. The GUI path is unchanged: it delegates to
  the same `scan_directory` with default options.
- `gui_common::scan_directory_with_options` added; `scan_directory`
  delegates to it so the GUI and `serve` share one scan entry point.

### Verified
- 4 concurrent `/scan` requests against the live tailnet server: 2
  returned `200`, 2 returned `429` with the expected error body.
- `?threads=abc` → `400`; single-file scan → `200`; sequential scans
  after the burst complete normally (slots release correctly).
- `cargo build --bin space-analyzer-cli` clean.

## `serve`: scan history and on-demand scans over HTTP

### Added
- **`GET /scans?limit=N`** — returns scan-history records from the app
  database, newest first (`limit` default 20, clamped to 200). Same records
  the GUI History view shows, including `duplicate_count` and
  `prev_total_size_bytes`/`prev_total_files` deltas. Index-only embedding
  anchors are excluded by the underlying query.
- **`GET /scan?path=...`** — runs a real scan via
  `gui_common::scan_directory` (unlimited depth, same engine as the GUI)
  and returns the `ScanReport` JSON — identical shape to `scan -f json`.
  The run is persisted via `Database::save_scan` so it appears in `/scans`
  and the GUI History view; a persistence failure does not fail the
  request.
- Startup banner and module docs updated to list all four routes.

### Verified
- Live server on the tailnet interface: `/scans` returned real history;
  `/scan?path=...Downloads` returned a full `ScanReport` (3,269 files,
  4.34 GB) and the record appeared in `/scans` immediately after.
- `cargo build --bin space-analyzer-cli` clean.

## Impact reports over HTTP: the `serve` subcommand

### Added
- **`space-analyzer-cli serve`** — a read-only HTTP door over the same
  `file_relations::analyze_file_dependencies` the `dependencies` subcommand
  and the Duplicates-page panel use. `GET /impact?path=...` returns the
  `DependencyReport` JSON; `GET /health` answers liveness. Built so an
  agent supervisor on the owner's tailnet can demand an impact report
  *before* any agent deletes anything: the server analyzes only, it never
  deletes, moves, or modifies.
- Startup guard: binding a non-loopback address without a shared token is
  refused (reports contain local file paths). Token via `--token` or the
  `SPACE_ANALYZER_SERVE_TOKEN` environment variable, presented as
  `X-Serve-Token` or `Authorization: Bearer`. Default bind is loopback,
  port 8642. Nothing is written to disk and no report data leaves the
  machine except to the caller who asked.

## Deletion-impact preview: verified hardlink detection

### Added
- **Real NTFS hardlink detection** in `file_relations::analyze_file_dependencies`.
  The target's file identity (`dwVolumeSerialNumber` + 64-bit `nFileIndex` via
  `CreateFileW`/`GetFileInformationByHandle`, Windows-only) is compared against
  every same-size sibling — a match is a *verified* hardlink, not a guess.
  `hardlink_count` is now `nNumberOfLinks - 1` (other names for the same
  data, across all directories), `hardlink_files` lists the verified
  same-directory links, and the summary reports both plus a "space is only
  reclaimed when the LAST link is deleted" note. Same-size+same-mtime
  siblings that fail the identity check remain `potential_duplicate_count`
  heuristic candidates. Non-Windows builds degrade gracefully to the
  heuristic only.
- Duplicates-page impact panel gains a **"Hardlinks"** stat card (verified
  count), and the related-files list shows verified hardlinks before
  context siblings.

### Verified
- Test tree with 2 real hardlinks + 1 copy + 1 same-stem + 15 noise siblings:
  `hardlink_count: 2`, both hardlinks in `hardlink_files`, the copy correctly
  stays a `potential_duplicate`, `total_related: 4`, impact MEDIUM.
- `cargo test --lib file_relations` 4/4 ✅ (test now creates a real
  `fs::hard_link` and asserts verified classification); `dotnet build` 0
  errors ✅; clippy clean.

## Deletion-impact preview: honest impact, one implementation

### Fixed
- **Impact rating no longer counts directory neighbors.** Every sibling file
  used to inflate `total_related`, so any file in a folder with 10+ entries
  reported "HIGH — deleting would affect N files". `total_related` now counts
  only impact-relevant relations (same-stem pairs, symlinks pointing at the
  target, potential duplicates); `sibling_files` remains as context and the
  summary labels it "context only — not affected by deletion".
- **`hardlink_count` renamed to `potential_duplicate_count`.** The Rust
  analyzer never verified NTFS link counts — it counted same-size +
  same-mtime siblings, which is a duplicate *heuristic*. The new name (and
  doc comments) say what it actually measures; the WinUI `DependencyReport`
  model and origin-tracer wording updated to match.
- **Dangling symlinks no longer report "file does not exist".** Existence is
  now checked via `symlink_metadata`, and a symlink whose target is missing
  reports the link plus a "dangling or inaccessible" note instead of an
  early error.
- **AI assistant `preview_impact` now runs the same Rust `dependencies`
  analysis as the Duplicates-page panel** (`ScannerService.GetDependencyReportAsync`)
  instead of a divergent C# implementation that used `fsutil hardlink list`
  and same-size-only sibling matching. `ToolResultPresenter` renders the
  `DependencyReport` shape (size, duplicate/same-stem/symlink/sibling badges,
  full summary). The Duplicates panel gains a "Dupes?" stat card and caps the
  sibling list at 50 rows.
- **Removed dead code**: the paired-extension lookup could never fire (the
  same-stem check already catches every case it covered).

### Added
- Regression test `test_plain_siblings_do_not_count_toward_impact` covering
  the sibling-inflation bug.

### Verified
- `dependencies` on a test tree (1 duplicate + 1 same-stem + 15 noise
  siblings): `total_related: 2`, impact LOW (was MEDIUM+ before).
- `cargo test --lib file_relations` 4/4 ✅; `dotnet build` 0 errors ✅.

## Default scan depth is now unlimited

### Changed
- **CLI `scan` defaults to unlimited traversal depth.** The implicit depth-5
  cap silently under-reported deep trees: a real `AppData\Roaming\Atomic Chat`
  scan reported **4.43 GB** where the true size is **40.43 GB** (~9x under).
  AppData, `node_modules`, conda/pixi/uv envs and Unity installs routinely run
  10+ levels deep, so any capped default produces confidently wrong totals.
  `--shallow` (depth 1) and `--max-depth N` remain as explicit opt-ins for
  faster partial scans; `--deep` is now redundant but kept for compatibility.
- **`Depth:` label and `depth_limited` flag follow the real mode**: default
  scans now report `Depth: unlimited` and `depth_limited: false` in JSON;
  `--max-depth`/`--shallow` runs still flag their totals as partial.
- **`gui_common::scan_directory` non-deep path uses unlimited depth**
  (`ScanOptions::default()` has `max_depth: None`); the `deep` parameter is
  retained for API compatibility. The WinUI `DepthMode.Default` setting passes
  no depth flag to the CLI, so it inherits the fix automatically.
- **WinUI labels updated**: live result shows "Default (unlimited)"; history
  records show neutral "Default" (older records in that slot were genuinely
  depth-5-capped and the stored columns can't distinguish them).
- **`--help` text and AI-assistant `run_scan` tool description** updated to
  match the new default.

### Fixed
- **Live Ollama tests could not actually skip.** `skip_unless_ollama` in
  `tests/unit/ollama_{function_calling,reliability}_test.rs` printed "SKIP"
  but returned `()`, so the test ran anyway and panicked on the first request.
  The helpers now return `bool` and callers early-return; a new
  `skip_unless_model` additionally checks `/api/tags` for the required model
  so tests skip (rather than 404) when Ollama is up but the model is not yet
  pulled. Server-level probes (`is_available`, `list_models`, `get_version`)
  keep a reachability-only check so they still run without any model.
- **Same model-presence gap in `src/ollama/features.rs` live tests** — all four
  now skip on missing model instead of failing on a 404 mid-download.

### Verified
- Default `scan` of `Atomic Chat` now reports 40.43 GB with
  `depth_limited: false` (previously 4.43 GB with the warning).
- `cargo build --bin space-analyzer-cli` ✅; `cargo fmt --all` ✅;
  `cargo clippy --workspace --all-targets` ✅; `cargo test --workspace` ✅.

## Scan report: skipped links & orphan temp dirs

### Added
- **`ScanResult.skipped_links` / `ScanReport.skipped_links`** — junctions and
  symlinks encountered while `follow_symlinks` is off are now recorded (path +
  resolved target via `read_link`) instead of being silently skipped. Motivating
  case: `C:\Users\<user>\.ollama` is a junction into `D:\AI\Models\...`; a scan
  that does not traverse it under-reports the profile tree with no indication
  anything was missed. Text output gains a "LINKS SKIPPED" section listing each
  link and its target, plus a hint to re-run with `--follow-symlinks`.
- **`ScanResult.orphan_temp_dirs` / `orphan_temp_bytes`** — directories whose
  name starts with `~` are the pip/npm convention for unpack-then-rename temp
  dirs; interrupted installs leave them behind permanently and they are
  unreachable by the package's real import name (e.g. `site-packages\torch\~ib`
  beside the live `torch\`). The scanner now lists up to 200 such dirs and sums
  the bytes of files beneath them; the text summary prints an "Orphan temp dirs"
  warning line. `has_tilde_ancestor` checks directory components only, so
  `~$report.xlsx`-style lock files in normal dirs do not count.
- **JSON/JSONL surfaces**: `--format json` emits `skipped_links` (array of
  `{path, target}`), `orphan_temp_dirs`, `orphan_temp_bytes`, and
  `orphan_temp_bytes_human`; `--format jsonl` summary records emit
  `skipped_link_count`, `orphan_temp_dir_count`, and `orphan_temp_bytes`.
- New `SkippedLink` type in `scan-engine/src/types.rs`, exported from
  `scan-engine` and carried through `ScanReport` (`gui_common.rs`) and
  `scan_directory`/`from_shared`.

### Fixed
- **`system hibernate` preview saw 0 savings on real systems**: `hiberfil.sys`
  carries SYSTEM-only ACLs, so `Path::metadata()` fails for non-elevated callers
  and the preview reported "hiberfil.sys not found" while the file held ~12.7 GB.
  The preview now enumerates `C:\` and reads the `DirEntry` metadata, which uses
  the `WIN32_FIND_DATA` already returned by the directory listing (it carries the
  size) and never opens the file.

### Verified
- `cargo build --bin space-analyzer-cli` ✅; `cargo clippy -p scan-engine` ✅
- Synthetic-tree test: a junction to a sibling dir is listed under LINKS SKIPPED
  with its target resolved and its contents excluded from totals; a `~orphan123`
  dir is reported with its byte total; JSON and text renderers both emit the new
  fields.

## Scanner engine rework

### Removed
- **`gpu-compute` crate removed** — GPU acceleration was never implemented; post-processing
  always fell back to CPU with rayon. The crate added build complexity and a CUDA
  dependency path for zero runtime benefit. All post-processing (extension counts,
  size histograms, top-N largest files, per-directory aggregates) now runs in
  `scan-engine/src/post_process.rs` with rayon parallelism.

### Changed
- **Parallel metadata collection** — `scan_directory_sync` now walks the tree
  sequentially (WalkDir is inherently sequential) but processes per-entry metadata
  syscalls in parallel using `rayon::par_iter`. Results are merged after the walk,
  giving a measurable speedup on large directory trees.
- **`should_include_file` is now a static method** — no longer takes `&self` since
  it doesn't use instance state, making it safe to call from parallel closures.
- **Directory size caching** — `scan_directory_sync` now checks each directory's
  mtime against a persistent cache (`dir_cache` SQLite table). When a directory's
  mtime matches the cached entry, its entire subtree is skipped and cached totals
  (`total_size_bytes`, `file_count`) are reused instead of re-walking. Controlled
  via the `--dir-cache` CLI flag, which also stores results back to the cache
  after the scan for use on subsequent runs.

## CI pipeline

### Fixed
- **`just ci` now passes end-to-end**: `fmt-check` → `clippy-strict` → `test` all green
  (`cargo fmt --all -- --check` exit 0, `cargo clippy --workspace --all-targets -- -D warnings`
  exit 0, `cargo test --workspace` 125 passed / 0 failed).
- **71 pre-existing rustfmt deviations fixed** with `cargo fmt --all` (only
  recently-edited files affected: `src/cli/{args,dedup,diff,helpers,live_scan,search,system}.rs`,
  `tests/unit/{cli_test,shared_scanner_test}.rs`).

# [4.3.0] - 2026-10-24

### Added
- **Unit tests for age filtering** (`--min-age`/`--max-age`): `helpers.rs` tests for
  `parse_age_days`/`validate_age_window` (plain values, negative, fractional, empty,
  inverted windows); `shared_scanner_test.rs` tests proving scans respect
  `min_age_days`, `max_age_days`, and that an inverted window matches nothing.
- **Unit tests for `diff` subcommand**: `diff.rs` tests for `format_size_delta`,
  `diff_hash_map`, `diff_dir_entries`, `diff_largest_files` (changed-only, empty
  when unchanged, sorted by abs delta).
- **Unit tests for `system` subcommand**: `system.rs` tests for `require_apply`
  destructive-action gate (rejects no-apply, apply-without-yes, yes-without-apply),
  `available_shortcuts` shape (5 actions + names/descriptions), `emit` JSON path.
- **Unit tests for CLI arg parsing**: `args.rs` tests for `--min-age`/`--max-age` on
  scan+search, `--apply`/`--yes` on system (live on `SystemArgs`, not `SystemCommand`),
  `diff --id1/--id2`.
- **Integration tests in `cli_test.rs`**: `scan --min-age` excludes recently-modified
  files; `search --extension` filters results; `system list --format json` emits a
  shortcuts array with `count: 5`; `system hibernate` preview succeeds without
  `--apply`; `diff` with missing scan ids fails clearly.

### Fixed
- **`parse_age_days` signature** changed from `Result<Option<u64>>` to `Result<u64>`:
  clap could not downcast `Option<u64>` from a value parser returning `Option<u64>`;
  clap wraps `Option` automatically for `T`-returning parsers.
- **`set_modified` uses `OpenOptions::write(true)`** on Windows so `SetFileTime`
  (required for age-filter tests on temp files) is permitted.

### Verified
- `cargo build --workspace` ✅ exit 0
- `cargo clippy --workspace --all-targets` ✅ exit 0; zero warnings
- `cargo test --workspace` (excl. `node_modules_cleaner`) ✅ all tests pass

## File organization

### Changed
- **Stray root screenshots/media relocated**: all PNG screenshots (`art-direction`,
  `docs-page`, `health-final`, `image-generation`, `media-library`,
  `music-video-*`, `mv-final`, `queue-page`, `settings-page`, `vertical-display`,
  `visualizer-page`) and media files (`test-track.mp3`, `test-upload.wav`) moved from
  the repo root into `docs/screenshots/ux-audit-2026-10-24/{page,media}/` per AGENTS.md
  convention.
- **Native Media AI Studio UI screenshots moved out of this repo**: all 14 screenshots
  that depict NMAI Studio (Art Direction, Docs, Diagnostics/Health, Job Queue,
  Settings, Music Video Studio, Visualizer, Image Generation, Media Library) plus both
  media files were relocated to
  `D:\Backup of Important Data for Windows 11 Upgrade\Native Media AI Studio\docs\screenshots\ux-audit-2026-10-24/`.
  Vision review confirmed they all show NMAI Studio UI, not Space Analyzer.

## Scan progress visibility fixes

### Fixed
- **Live progress now renders by default** (`src/cli/scan.rs`): removed the `--verbose`
  requirement and `--no-animation` gate from the live progress display. The live view
  now renders whenever stderr is a terminal (or `SPACE_ANALYZER_FORCE_LIVE` is set),
  regardless of animation flags. The fallback spinner also now shows without
  `--verbose` when live progress can't render.
- **Live progress no longer cleared before results** (`src/cli/scan.rs`): removed the
  premature `live.finish()` call that cleared the last progress frame before `output_results()`
  printed, leaving a blank gap between progress and the final report.
- **GPU post-processing progress gap closed** (`scan-engine/src/scanner_progress.rs`):
  added a "finalizing" progress callback (99.5%) after `processor.process()` completes,
  so users no longer see 99% then silence while large entry lists are aggregated,
  categorized, and sorted.
- **`--clean` dedup progress messages** (`src/cli/dedup.rs`): added "Scanning for
  duplicate files" and "N files indexed" messages before the content-hashing walk so
  users know `--clean` is actively working instead of appearing stuck.
- **Progress events now include `elapsed_secs`** (`scan-engine/src/types.rs`,
  `scan-engine/src/scanner_progress.rs`, `src/cli/scan.rs`): every progress snapshot
  records how long the scan has been running, so watchers and GUIs can display elapsed
  time and compute estimated time remaining.
- **`finalizing` progress callback uses accumulated counters** (`scan-engine/src/scanner_progress.rs`):
  the 99.5% "finalizing" event now reports the correct `files_scanned` and `total_size`
  instead of zeros, by using the in-loop accumulators rather than `result.*` fields
  that aren't populated until `apply_gpu_result` runs.

## Scan progress streaming and Windows native build environment

### Changed
- **Scan progress is reported during directory enumeration**, before the scanner
  finishes buffering the tree. Progress events identify `enumerating`, `scanning`,
  `processing`, and `complete` phases; enumeration reports discovered-entry counts
  without mislabeling them as already-scanned files. File processing emits updates at
  least every 500 ms or 1,024 entries. The CLI JSON stream and progress log carry the
  phase data, and the WinUI scan status and assistant tool bubble show the current phase.

### Fixed
- **MSVC-targeted Rust builds no longer inherit MinGW C objects accidentally.** When
  the shell exports `CC=gcc` from MSYS2, AWS-LC can compile GNU objects that the
  `x86_64-pc-windows-msvc` linker cannot consume. Build from the Visual Studio
  developer environment with `CC` cleared for that command; see `gui-winui/README.md`.

### Verified
- Release CLI build succeeded from the Visual Studio developer environment with
  `CC` cleared; the WinUI output scanner matched the release binary.
- `cargo fmt --all -- --check`, Clippy, and all 30 `scan-engine` tests passed.
- Workspace tests passed with three slow live Ollama tests skipped. In the full
  `just verify` run, those three live model requests timed out; the other 122 library
  tests passed.

## Rust workspace modernization: edition 2024, full dependency refresh & cudarc 0.19 migration

### Changed
- **Rust edition 2021 → 2024** across all 5 workspace crates (`src/`, `scan-engine/`,
  `native/win-usn/`, `native/file_deduplicator/`,
  `native/node_modules_cleaner/`) and `rustfmt.toml`.
- **All behind-major dependency upgrades** (user chose "all major upgrades"): `zip`
  2→8.6, `tokio-tungstenite` 0.21→0.30, `toml` 0.8→1.1, `tower-http` 0.6→0.7,
  `base64` 0.22→0.23, `ndarray` 0.16→0.17, `rand` 0.9→0.10,
  `napi`/`napi-derive` 2→3, `md5` 0.7→0.8. The transitive RustCrypto stack
  (`aes`/`cipher`/`digest`/`hmac`/`sha1`/`pbkdf2`) and `tungstenite`/`thiserror` 2.x
  followed automatically.
- **`cudarc` 0.19 API migration** was part of the removed `gpu-compute` crate;
  no longer applicable.
- **Edition-2024 source API fixes**: `unsafe extern "system"` in
  `scan-engine/src/formatting.rs`; closure pattern `&c`→`entry.1` in
  `src/workflows/insights.rs`; match-ergonomics loop fix in `src/cli/output.rs`
  (`map(|&(c,s)| (*c,*s))`).

### Fixed
- **Empty-directory detection bug** (`scan-engine/src/scanner_sync.rs`): a directory
  containing only hidden/dotfiles was incorrectly reported as empty when hidden files
  were excluded. Empty-dir detection now uses every entry walked on disk (including
  hidden/excluded ones) so a dir holding only hidden files is not treated as empty.
- **`node_modules_cleaner` recursion + display bugs**
  (`native/node_modules_cleaner/src/main.rs`): `is_nested_node_modules` now recurses
  properly (was excluding all project-level `node_modules`); display unit bugs fixed
  (`82.74 MB GB`, `Very large (0 GB)`).
- **Unit-test struct literals** updated for the new `ScanReport` fields
  (`category_reclaimable`, `reclaim_tier_sizes`, `is_index_only`) in
  `tests/unit/gui_data_flow_test.rs`, `gui_test.rs`, `native_scanner_test.rs`,
  `shared_scanner_test.rs`.

### Verified
- `cargo build --workspace` ✅
- `cargo clippy --workspace --all-targets` ✅ (exit 0; only pre-existing style nits)
- `cargo test --workspace` ✅ (all crates pass)
- `cargo build -p win-usn --features napi` ✅

## CLI user-experience improvements

### Added
- **Shell completions** (`src/cli/args.rs`, `src/cli/mod.rs`): new
  `space-analyzer-cli completions <shell>` subcommand generates tab-completion
  scripts for bash, zsh, fish, powershell, and elvish. Add the generated script to
  your shell profile for tab-completion of flags, subcommands, and values.
- **`--quiet` flag** (`src/cli/args.rs`): global flag that suppresses all non-essential
  human-facing output (banners, progress, recommendations, export/report notices).
  Errors and machine-readable output (`--format json|csv|jsonl|md`) still print.
- **Config file support** (`src/cli/config.rs` new, `src/cli/scan_command.rs`):
  reads defaults from `<config_dir>/space-analyzer/config.toml` (Windows:
  `%APPDATA%\space-analyzer\config.toml`; Linux/macOS: `~/.config/space-analyzer/config.toml`),
  or from `--config <file>`. CLI flags always override config values. Supported keys:
  `format`, `top`, `threads`, `no_animation`, `include_hidden`, `no_gpu`.
- **Proper exit codes** (`src/main.rs`): follows the GNU/clig.dev convention —
  `0` success, `1` general error (scan failure, I/O error), `2` usage error
  (bad arguments, invalid flags, path errors). Scripts can distinguish usage
  problems from runtime failures.
- **Broken-pipe (EPIPE) handling** (`src/main.rs`): when output is piped to a
  consumer that closes early (e.g. `head`, `less`), the CLI exits quietly with
  the appropriate code instead of printing a broken-pipe error.

### Changed
- **Quiet-aware output**: animated banner, completion animation, permission warnings,
  export/report notices, and thread-pool warnings are all suppressed under `--quiet`.
- **Config-driven scan defaults**: `--format`, `--top`, `--threads`,
  `--no-animation`, `--include-hidden`, and `--no-gpu` can all be set in
  `config.toml` and overridden per-invocation on the command line.

## Scanner performance, output schema & drill-down

### Added
- **`--drill <N>`** CLI flag: for the top N largest directories, walks their
  immediate children on the filesystem and attaches child subdirectory sizes and
  largest files inside each (`ScanReport.drill_down: HashMap<String, DirDrillDown>`).
  Lets a consumer see what is consuming space without re-scanning or manual digging.
  New types `DirDrillDown { children, largest_files }` in `gui_common.rs`.
- **`--progress-log <file>`** CLI flag: appends machine-readable progress events
  (one JSON object per line) to a file while the scan runs. Independent of stderr
  (live view) and stdout (final JSON), so a GUI or log watcher can tail structured
  progress. Each line is a progress snapshot; the final line is
  `{"type":"complete",...}`.
- **Human-readable size companions** across all output surfaces: `--format json`,
  `--format jsonl`, and `--format text` now emit `*_human` fields (e.g.
  `total_size_human`, `size_human`) alongside raw byte counts so results are
  interpretable without mental arithmetic.

### Changed
- **JSON output schema unified**: `generate_jsonl` and the curated
  `generate_json_pretty` now use consistent field names (`total_size` for
  directories, `size` for files) instead of the old `size_bytes` outlier.
- **Scan performance**: progress callback throttled to every 5,000 entries (was
  200), cutting ~25x the per-callback HashMap clones; `live_files` sort moved out
  of the hot per-file loop into the callback path. Home-directory deep scan dropped
  ~255s → ~180s (~30% faster).
- **Rayon thread pool** built once at CLI startup (`scan_command.rs`) instead of
  per-scan inside the scanner, where `build_global()` would silently fail (ignoring
  `--threads`) if the pool was already initialized. Warns if `--threads` can't apply.
- **Partial-scan elevation warning**: when ≥5 permission-denied errors occur the CLI
  warns to re-run from an elevated (Administrator) terminal.

### Removed
- Dead `ScanProgress.completed` field (set, never read).
- Dead `ScanOptions.size_buckets` and `cuda_enabled` fields (scanner never read
  `cuda_enabled`; `settings.cuda_enabled` is a separate struct).
- Dead `ScanResult.size_distribution` field (never output).
- 300-line deprecated async `scan_with_progress` (marked unused; sync path is used).

### Verified
- `cargo clippy --workspace --all-targets` ✅ (exit 0; zero warnings)
- `cargo test --workspace` ✅ (all crates pass)

## Runtime: .NET 11

### Changed
- **SDK pinned to 11.0.100** (`gui-winui/global.json`). The previous pin was
  `10.0.302`, which no machine here satisfies — only the 11.0.100 SDK is installed,
  so every `dotnet build` / `just run-gui` failed with "A compatible .NET SDK was not
  found". `rollForward: latestFeature` keeps the pin on the 11 line.
- **WinUI 3 app retargeted to `net11.0-windows10.0.22621.0`** (was `net10.0`).
  `SupportedOSPlatformVersion` stays `10.0.19041.0`, so the app still runs on
  Windows 10 2004+; only the compile-time API surface moved.
- **Test + helper projects retargeted to `net11.0`**: `SpaceAnalyzer.Tests`,
  `TestJson`, `tools/csharp-analyzer`. A `net10.0` test project cannot reference a
  `net11.0` application, so all three had to move together.
- **Microsoft.* packages to 11.0.0**: `Microsoft.Data.Sqlite` (10.0.11 → 11.0.0) and
  `System.Diagnostics.PerformanceCounter` (10.0.11 → 11.0.0).
  `Microsoft.WindowsAppSDK` stays on 2.4.0 — it is the newest **complete** runtime
  installed here (Framework + DDLM + Main.2 + Singleton), and 2.4.0 is independent of
  the .NET TFM. `LiveChartsCore.SkiaSharpView.WinUI` 2.0.5 and
  `SQLitePCLRaw.bundle_e_sqlite3` 3.0.5 are unchanged.
- **Path references updated for the new TFM**: `justfile` (`run-gui`),
  `scripts/utility/package_winui.ps1`, `scripts/utility/capture_winui3_screenshots.py`,
  `scripts/test/gui_macro_test.py`, and `CONTRIBUTING.md` all hard-coded the
  `net10.0-windows10.0.22621.0` output directory and would have failed to locate the
  built exe.

### Notes
- .NET 11 is an STS release (supported to 2028-11-14), same end date as .NET 10 LTS,
  so this does not shorten the support window.
- .NET 11 raises the x64 CPU baseline to **x86-64-v2** (SSE4.2 / POPCNT / CX16) and
  ARM64 to **LSE**. Hardware older than ~2009 will not start the runtime. Any machine
  that cannot meet this needs to stay on .NET 10.
- Behavioural changes worth knowing: `Math.Round`/`MathF.Round` now round correctly,
  float→small-int casts saturate instead of wrapping, and `DateOnly`/`TimeOnly`
  `TryParse` throw on invalid input. None are hit by this codebase (verified by the
  test suite), but they are silent-at-compile-time changes.

### Verified
- `dotnet build gui-winui/SpaceAnalyzer.sln -p:Platform=x64` ✅ 0 errors, 26 warnings
  (all pre-existing `CsWinRT1032` in `LiveChartsFactory.cs` / `DashboardPage.xaml.cs`;
  no new warning types vs the net10.0 baseline).
- `dotnet test gui-winui/SpaceAnalyzer.Tests` ✅ 17/17 passed on net11.0.
- App launches on net11.0 — window title "Space Analyzer Pro — Dashboard", responding.
- `cargo test --workspace` ✅ 356 passed, 0 failed (Rust core unaffected).
