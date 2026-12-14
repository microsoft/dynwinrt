# CI, packaging, test truthfulness & docs

Load this reference when a diff touches `eng/`, `.github/workflows/`,
`bindings/*/scripts/`, packaging/wheel/artifact verification, native PE imports,
security boundaries, test harnesses, or documentation.

Related docs:
[`lazy-system-helpers.md`](../../../../docs/architecture/lazy-system-helpers.md),
[`codegen-and-compat.md`](codegen-and-compat.md).

## Packaging, native imports, `test-hooks` isolation & security

- **Binary & import-table hygiene:** Production `.node` and `.pyd` artifacts
  must not leak `test-hooks` exports or add unintended static/delay PE DLL
  imports; lazy system helpers must load via `LOAD_LIBRARY_SEARCH_SYSTEM32` and
  stay green under `npm run test:imports`, `verify-runtime-artifact.mjs`, and
  `bindings/js/scripts/check-ui-helper-imports.mjs`.
- **Untrusted input boundaries:** Check untrusted buffer lengths, offsets, WinMD
  metadata, and CLI/CI paths against integer overflow, arbitrary pointer
  adoption, and path or command injection.
- **Codegen, packaging & DLL-loading filesystem safety and ownership:** For
  codegen output, wheel/package emission, and native DLL fallback loading, check
  symlink/reparse-point escapes (including walker-internal `scandir` and
  ancestor paths under Windows long-path prefixes), path traversal (`..`), and
  cleanup of obsolete legacy packaging artifacts. Before overwriting or removing
  any file (including `py.typed`), verify generated-header/manifest ownership;
  preflight manifest consistency and clean orphan `__init__.py`/`.pyi` files
  across `--pyi`/`--no-pyi` switches; and share one manifest-aware ownership
  boundary across *all* collectors and no-inventory cleanup fallbacks when
  multiple domains (e.g., WinRT + Classic COM) share `--output`.
- **Packaging version chain & real import validation:** Verify PEP 440
  consistency end-to-end (Cargo -> wheel filename -> `METADATA` ->
  `Requires-Dist` lower bound, ensuring `+local` never enters `>=`) and confirm
  built packages actually `import` rather than checking ZIP structure alone.
- **Release & change-classification contracts:** When adding paths, packages, or
  artifacts, verify `eng/ci/classify_changes.py`, runtime artifact merging, and
  wheel verification scripts remain aligned.

## Validation, test truthfulness & documentation accuracy

- **Real typecheckers & truthful native tests:** Confirm tests exercise real
  strict typecheckers (`tsc --strict` with `skipLibCheck: false` and no
  `[key: string]: any` or `strict: false` escape hatches in declaration stubs,
  `pyright` strict mode, `mypy --strict`, and `stubtest`), negative fail-closed
  and `@ts-expect-error` checks, and truthful native boundaries (complete
  vtables/QI rather than substring-only checks or silent skips). For codegen and
  projection PRs, also follow the local generation and smoke-load checks in
  [`codegen-and-compat.md`](codegen-and-compat.md).
- **Fail-closed test gates & environment portability:** When adding or
  tightening `DYNWINRT_REQUIRE_*` gates, tool/metadata resolvers, or E2E
  scripts, verify:
  - *(a) Explicit paths fail fast:* explicitly configured tool or metadata paths
    (`DYNWINRT_TSC`, `DYNWINRT_PYRIGHT`, `DYNWINRT_TEST_PYTHON`,
    `DYNWINRT_WINDOWS_WINMD`, `DYNWINRT_WIN32_WINMD`) fail fast even when
    `DYNWINRT_REQUIRE_*` is unset rather than silently skipping.
  - *(b) Sibling & runner parity:* sibling tests and companion E2E runners honor
    pinned metadata env vars and the new requirement flags instead of hardcoding
    machine SDK paths or silently returning.
  - *(c) Hermetic & portable invocation:* enabling a local type-check gate
    neither introduces hidden network or internal-proxy dependencies (such as
    unisolated `pip install` or hardcoded internal registry URLs) nor assumes
    uniform `.js` vs `.cmd`/`.exe` invocation without checking. Python tests
    honoring `DYNWINRT_REQUIRE_PYRIGHT=1` must resolve `DYNWINRT_PYRIGHT` (e.g.,
    npm `pyright.cmd` in CI) before falling back to `python -m pyright`.
  - *(d) Split-job CI & PowerShell harnesses:* when refactoring or splitting CI
    jobs/phases, verify `GITHUB_ENV` vs step-local env-var propagation
    (`DYNWINRT_TSC`, `DYNWINRT_PYRIGHT`, `DYNWINRT_REQUIRE_*`) and cached tool
    availability (`tsc`, `pyright`, `mypy`, `node`) in every split job, inspect
    live CI logs for silent `"Skipping:"` lines or suspiciously fast (`~0.01s`)
    skipped tests, and ensure PowerShell negative-assertion harnesses reset
    `$global:LASTEXITCODE = 0` when expected failures invoke native tools (such
    as `cargo-llvm-cov`) installed locally.
- **Apartment-isolated tests:** Tests requiring a truly uninitialized COM
  apartment must run in a separate subprocess because in-process tests may
  retain a process-wide MTA. In parallel Rust unit tests on Windows, avoid
  in-process `CoInitializeEx(MTA)` + `CoUninitialize()` (which tears down the
  process-wide implicit MTA observed by sibling parallel test threads); use
  per-thread STA or a subprocess.
- **Deterministic async readiness over fixed sleeps:** Never rely on
  `Atomics.wait` or fixed sleeps for OS threadpool async completion readiness
  in tests; wait on observable completion state (e.g., `IAsyncInfo.Status` or
  completion callbacks) with a bounded timeout instead.
- **Process-global subsystem test serialization:** Serialize parallel unit tests
  that inspect or assert process-wide subsystem lease counts (`Winsock`,
  `GDI+`) to avoid TOCTOU adopt/drop crashes.
- **Documentation & PR accuracy:** Confirm README, architecture docs, and PR
  descriptions match observed runtime behavior, failure modes, escape hatches,
  and compatibility boundaries.
