# Build CI

The `Build` workflow in `.github/workflows/build.yml` runs independent Rust
validation and native package builds in parallel. It does not change the
shipping Cargo release profile, coverage instrumentation, or the separate
Python release matrix.

## Scheduling and artifacts

After change classification, full validation starts lightweight checks, Rust
validation, and native package builds in parallel without blocking heavy lanes
on `format` (`format` still strictly gates `test`, `e2e`, and `ci-success`):

| Job                        | Responsibility                                                                                       |
| -------------------------- | ---------------------------------------------------------------------------------------------------- |
| `format`                   | `cargo fmt --check`, CI/artifact contract tests, release notes, and Python package source metadata   |
| `test-rust-core`           | Core contracts, `dynwinrt` x64/i686, `jswinrt_rs` Win32/C-oracle x64/i686, and COM cleanup contracts |
| `test-rust-codegen-lib`    | `dynwinrt-codegen` unit (`--lib --bins`) and doc tests against pinned Windows and Win32 metadata     |
| `test-rust-codegen-tests`  | `dynwinrt-codegen` integration test binaries via `cargo-nextest` with strict `tsc`/`mypy`/`pyright`  |
| `test-census`              | Release `ci-codegen-x64` Win32/Classic COM coverage & capability determinism baselines               |
| `test-native-collections`  | Release-profile collection/callback regressions natively on x64, i686, and ARM64 hosts               |
| `build-codegen-x64`        | Release x64 generator                                                                                |
| `build-bindings-x64`       | Production release x64 JS distribution and CPython 3.12 x64 development-profile wheel                |
| `build-js-test-hooks`      | Separate release x64 JS distribution with native test fixtures                                       |
| `build-arm64`              | Release ARM64 generator/runtime and the ARM64 C-oracle compile check                                 |
| `build-python-arm64`       | Native ARM64 production CPython 3.12 wheel build on `windows-11-arm`                                 |
| `e2e-runtime`              | Production x64 JS/Python tests, WinRT/COM/Win32 (`py,ts,com,com-py,win32,win32-py`), long paths, dispatcher |
| `e2e-python-codegen`       | Runtime-backed Python codegen integration tests and packaging/src-layout checks                      |
| `e2e-native`               | TSFN, generated unsafe COM, native completion, borrowed copies, and Win32 cleanup fixtures           |
| `e2e-arm64`                | Native ARM64 JS/Python tests and full E2E (`-Lang ts,com,win32,py,com-py,win32-py`) on `windows-11-arm` |

The E2E consumers (`e2e-runtime`, `e2e-python-codegen`, `e2e-native`) depend
only on their x64 producers, not the ARM64 lane or Rust test jobs. The `test`
and `e2e` check names aggregate their respective validation lanes; the `e2e`
aggregate retains its Rust-test prerequisite without delaying any E2E consumer.
`dynwinrt` and `dynwinrt-codegen` assemble the dual-architecture final artifacts
only after Rust, E2E and the relevant builds succeed. `ci-success` checks every
job result and performs the cross-job download and verification of the final
`dynwinrt` artifact (never downloading an artifact in the same job that uploaded
it). Failure, cancellation, a missing result or an unexpected skip fails these
gates.

Shared `Swatinem/rust-cache` buckets cache third-party Cargo dependencies only
(`cache-all-crates: false`) so workspace artifacts are never reused across runs.
Pinned NuGet metadata (`Windows.Win32.winmd`, Windows SDK corpus, and
`WinAppSDK.InteractiveExperiences`), npm packages, pip caches, and declaration
compilers (`tsc`, `pyright`) are cached by immutable version or manifest hashes;
`restore-windows-metadata.ps1` still verifies the corpus SHA256 on every run.

The `Mixed-language coverage` workflow (`.github/workflows/coverage.yml`) runs
five parallel collector jobs (`coverage-rust-core`, `coverage-rust-codegen-lib`,
`coverage-rust-codegen-tests`, `coverage-python`, `coverage-js`) via
`eng/coverage/coverage.ps1 -Phase ...`, then merges all `.profraw` data,
instrumented binaries, Python reports, and JavaScript reports in the final
`coverage` gate job (`-Phase Report`) while preserving local single-command
`.\eng\coverage\coverage.ps1` execution.

Intermediate `ci-*` artifacts are inputs, **not release-ready packages**.
Downloads use the current workflow run. Each input includes a file-hash manifest
with the commit, run, package version, architecture, Cargo profile, feature set
and, for wheels, CPython ABI. Consumers verify it before using the payload.
The full JS distribution is transferred, including declarations and COM/Win32
sidecars. Assembly requires identical architecture-independent files and keeps
both native binaries; it never overlays test-hook files onto production.

Rust test executables still need their own `cargo test` builds. In particular,
the runtime-backed `implementation_naming_test` is not replaced by a generator
executable. Coverage binaries and the separate Python release workflow's
packaging configurations are not shared with production.

## Documentation-only pull requests

Pull requests that change only `.md` files take the lightweight path. The suffix
match is case-insensitive (`.MD` and `.mD` qualify), but does not include
`.markdown`, `.mdx`, or other file types. New Markdown files in any directory
qualify without editing a path list, including guides, sample and packaged
READMEs, release notes, and `docs/status` Markdown reports.

There are currently no Markdown exclusions: the repository's Markdown is not
used as generator or native-test behavior input. Package READMEs and release
notes affect published descriptions, not native APIs, so they receive source
metadata and release-note checks rather than native rebuilds. A future
behavior-input exception must identify its exact file and actual consumer;
ordinary documentation must not acquire a directory-wide exclusion.

Classification compares the PR merge base to its head using complete Git
history, not just the latest commit. Both old and new rename paths must qualify;
renaming code to Markdown or Markdown to code requires full validation.
Markdown additions, modifications and deletions qualify. Any non-Markdown
change, including JSON/CSV baselines, schemas, scripts, workflow files, sample
code/configuration, and unknown non-Markdown paths, requires full validation.
An empty diff uses full validation. Invalid statuses never select the
lightweight path; malformed or unavailable history fails classification
rather than guessing that the change is documentation-only.

The lightweight path runs the scheduling, artifact, prebuilt-selection and
release-note configuration regressions, plus Python package source metadata
validation, without compiling native code. The metadata check validates README
declarations, presence and the same description headings checked in wheels;
it does not build wheels. Stable check names still run and validate the
explicitly expected heavy-job skips; no package artifact is created. Pushes
to `main` and version tags always use full validation. The workflow is not
hidden behind a top-level path filter.

This policy selects jobs in `Build` only. `Mixed-language coverage` separately
excludes `.md` files (case-insensitive) from its pull request path filter.
A change to any other watched file, including `coverage.yml` itself, still
triggers coverage. Pushes to `main` and manual coverage runs are unchanged.
The Python release workflow can still run for matching Markdown paths.

## Using a prebuilt generator locally

Ordinary developer commands are unchanged: omitting a generator override uses
Cargo with the selected `-CargoProfile` and `-CargoTarget`. `-SkipBuild` alone
skips initial native builds, but still permits the existing Cargo generation
path. To prohibit generator rebuilds, supply a real executable explicitly:

```powershell
.\tests\e2e\e2e_test.ps1 -SkipBuild `
    -Codegen C:\artifacts\dynwinrt-codegen.exe

.\tests\e2e\e2e_test.ps1 -SkipBuild -Suite implementations `
    -Codegen C:\artifacts\dynwinrt-codegen.exe -Lang py,ts
```

`DYNWINRT_CODEGEN` provides the same default for both PowerShell entrypoints and
the JavaScript generated-unsafe, native-completion and borrowed-copy tests.
An explicit `-Codegen` takes precedence. Missing/invalid explicit files fail;
they never silently fall back to Cargo or a stale local binary.

Binding artifacts must already be installed when using `-SkipBuild`: the full
matching JS distribution in `bindings\js\dist`, and a compatible wheel in the
selected Python environment. The JS fixture npm scripts retain their local
`build:test-hooks` behavior. CI instead runs their AVA tests directly against a
verified, separately downloaded test-hooks distribution.

Run the lightweight regressions with:

```powershell
python -m pip install -r eng\ci\requirements.txt
python -m unittest discover -s eng\ci -p "test_*.py" -v
node --test bindings\js\scripts\run-codegen.test.mjs
.\tests\e2e\e2e_preparation.tests.ps1
.\tests\e2e\prebuilt_codegen.tests.ps1
.\eng\release\validate_release_notes.ps1
.\eng\release\test_validate_release_notes.ps1
python eng\release\python\verify_python_release.py source
```

Parallelism removes the old Rust-test barrier and duplicate release builds;
actual hosted run times still depend on runner capacity and artifact transfer.
Measure completed runs before treating a wall-clock improvement as established.
