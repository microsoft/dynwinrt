# Copilot Agent Instructions

This file provides instructions for the GitHub Copilot coding agent when working on this repository.

## Project Overview

`dynwinrt` is a Rust library for dynamically invoking Windows Runtime (WinRT) APIs. It includes:
- **Core library** (`crates/dynwinrt/`) — Rust runtime using libffi for dynamic WinRT method invocation
- **JS binding** (`bindings/js/`) — napi-rs binding for Node.js/Electron
- **Python binding** (`bindings/py/`) — PyO3 binding for Python
- **Code generator** (`tools/dynwinrt-codegen/`) — Source for dynwinrt-codegen, which generates typed JavaScript (`.js`) + TypeScript declarations (`.d.ts`), or Python (`.py` + optional `.pyi`) wrappers from .winmd metadata

Classic COM and flat Win32 have separate JavaScript/TypeScript and Python
projections and isolated 3-layer runtime subpaths. Flat Win32 uses its own
native ABI, resource, and contract model; see
[the Win32 architecture](../docs/architecture/flat-win32-contracts.md).
For examples, see [Classic COM](../docs/guides/windows/classic-com-usage.md)
and [flat Win32](../docs/guides/windows/flat-win32-usage.md).

## Published package documentation

Keep runtime and codegen READMEs on npm and PyPI short (roughly 150–250 lines).
Use absolute `https://github.com/microsoft/dynwinrt/blob/main/...` repository
links. Put detailed contracts, matrices and migrations in the
[Node.js](../docs/guides/node/runtime-reference.md) or
[Python](../docs/guides/python/runtime-reference.md) runtime reference or a
topic guide under `docs/guides/`, then link to it from the package page.

## Pull request writing

When preparing, writing, or revising a PR title or body, follow
[`pr-writing`](skills/pr-writing/SKILL.md) and use the
[PR template](PULL_REQUEST_TEMPLATE.md) for the body structure.

## Code review

When reviewing pull requests, commits, or local diffs, follow
[`code-review`](skills/code-review/SKILL.md). When a change also touches
Classic COM, `Windows.Win32.winmd`, native pointers/handles, or COM codegen,
apply [`classic-com-abi`](skills/classic-com-abi/SKILL.md) as well.

## Build & Test Commands

```bash
# Build everything
cargo build

# Core library tests (WinAppSDK-specific tests require their SDK inputs)
cargo test -p dynwinrt

# dynwinrt-codegen unit, integration, and snapshot tests
cargo test -p dynwinrt-codegen

# Python binding (requires CPython 3.11-3.15 and maturin)
cd bindings/py
python -m venv .venv && .venv/Scripts/Activate.ps1
pip install pytest maturin
maturin build
pip install target/wheels/*.whl --force-reinstall
python -m pytest tests/ -v

# JS binding (requires Node.js 18+)
cd bindings/js
npm install
npm run build

# Check the CLI version and generate JS and Python bindings from the repo root
cargo run -p dynwinrt-codegen -- --version
cargo run -p dynwinrt-codegen -- generate --target Windows.Foundation:Uri -o generated_js
cargo run -p dynwinrt-codegen -- generate --target Windows.Foundation:Uri --lang py -o generated_py

# E2E test (full pipeline: winmd → generate → call real WinRT APIs)
.\tests\e2e\e2e_test.ps1 -SkipBuild -Lang py
```

The [codegen CLI](../tools/dynwinrt-codegen/README.md) supports both languages
under Cargo (default `js`). npm `@microsoft/dynwinrt-codegen` defaults to `js`
and rejects `py`; the PyPI `dynwinrt-codegen` wheel (`package-py`) defaults
to `py` and rejects `js`.

Repeat `--target` or use a v1 JSON `--spec` for batch generation. Repeat
`--winmd` for generation inputs and `--ref` for resolution-only metadata.
Use `search --lang py <query>` for Python support checks. `search` and `inspect`
accept `--folder` and can fall back to `DYNWINRT_WIN32_WINMD` for COM and
Win32; `generate` requires explicit Win32 metadata.

## Testing Layers

Test each invariant at the lowest layer that can observe it. Add another layer only when it exercises a distinct boundary.

- **Core Rust (`crates/dynwinrt`)**: native ABI layout, ownership and drop order, failure rollback, bounds, threading and reentrancy.
- **Codegen (`tools/dynwinrt-codegen`)**: metadata parsing, fail-closed contract validation, IR and projection rules, and focused declaration and type checks. Avoid duplicating live JS/Python E2E scripts in Rust string fixtures.
- **Language bindings (`bindings/js/__test__`, `bindings/py/tests`)**: host argument validation, `using`/`with`, GC and GIL behavior, export partitioning and `stubtest`.
- **Live E2E (`tests/e2e/`)**: generate bindings, call real Windows APIs and strictly type-check consumers.

## E2E Testing

The E2E test framework validates the full pipeline: reading .winmd metadata → generating code → calling real Windows APIs.

### How it works

1. **Test specs** are defined in `tests/e2e/e2e_specs.json` (schema: `tests/e2e/e2e_specs.schema.json`) — each entry describes:
   - `instantiate`: how to create an instance (`activate`, `static_factory`, or `none`)
   - `checks`: array of assertions (`property_equals`, `property_exists`, `method_equals`, `method_result_contains`, `static_equals`, `static_not_null`)

2. **Runners** (`tests/e2e/runners/py_runner.py`, `tests/e2e/runners/ts_runner.ts`, `tests/e2e/runners/com/*.mjs`, `tests/e2e/runners/com_py/*.py`, `tests/e2e/runners/win32/*.mjs`, and `tests/e2e/runners/win32_py/*.py`) execute generated WinRT, Classic COM, and flat Win32 bindings.

3. **Orchestrator** (`tests/e2e/e2e_test.ps1`) handles build, temporary code generation, and runner invocation. Use `-Lang com,com-py` for Classic COM or `-Lang win32,win32-py` for flat Win32; all four require `DYNWINRT_WIN32_WINMD` or an installed `Microsoft.Windows.SDK.Win32Metadata` package.

4. **Adding new test cases**: Add entries to `tests/e2e/e2e_specs.json`:
```json
{
  "namespace": "Windows.Foundation",
  "class": "Uri",
  "langs": ["py", "ts"],
  "instantiate": { "kind": "static_factory", "method": "create_uri", "args": ["https://example.com"] },
  "checks": [
    { "kind": "property_equals", "member": "host", "expected": "example.com" },
    { "kind": "method_result_contains", "member": "combine_uri", "args": ["sub/page"], "contains": "sub/page" },
    { "kind": "static_equals", "member": "escape_component", "args": ["hello world"], "expected": "hello%20world" }
  ]
}
```

### Testable WinRT APIs (no extra dependencies needed)

These APIs are available on any Windows 10/11 machine without WinAppSDK:
- `Windows.Foundation`: Uri, PropertyValue, WwwFormUrlDecoder, MemoryBuffer, Deferral
- `Windows.Data.Xml.Dom`: XmlDocument
- `Windows.Globalization`: Calendar, Language, GeographicRegion, CurrencyIdentifiers
- `Windows.Devices.Geolocation`: Geopoint (factory with struct parameter)
- `Windows.Storage.Streams`: Buffer
- `Windows.Security.Cryptography`: CryptographicBuffer

## Architecture Notes

### Type System Flow
```
.winmd metadata → MetadataTable (arena) → TypeHandle → MethodHandle → libffi call → WinRTValue
```

### Key Design Decisions
- **MetadataTable** is a global singleton (`LazyLock<Arc<MetadataTable>>`) shared across all bindings
- **Interface registration** is by IID (GUID) — each IID maps to one vtable with methods
- **Method invocation** returns a single `WinRTValue` (not a list) in Python binding
- **Generated code** uses relative imports (`from .module import Class`) — must be in a Python package

### Classic COM implementation rule

For Classic COM, Windows.Win32 metadata, pointer, handle, ownership, or native
ABI changes, follow
[`classic-com-abi`](skills/classic-com-abi/SKILL.md). Model native type plus
parameter contract before language projection, keep COM separate from WinRT,
and fail closed when layout or ownership is incomplete. JavaScript ergonomics
belong to the codegen projection layer; the renderer must not infer ABI
semantics. Classic COM changes must preserve existing WinRT models, generated
output, runtime behavior, and the `@microsoft/dynwinrt` root API.

### Declaration Type-Checking

- **JavaScript / TypeScript (`.d.ts` and `bindings/js` declarations)**: Any change to generated `.d.ts` output or JS binding declarations must include `tsc --noEmit --strict` verification (`skipLibCheck: false`) covering both positive usage and `@ts-expect-error` negative cases. Reuse the shared helper in `tools/dynwinrt-codegen/tests/support/mod.rs` and run `cargo test -p dynwinrt-codegen` with `DYNWINRT_REQUIRE_TSC=1` (pointing `DYNWINRT_TSC` to a local `tsc` if `bindings/js/node_modules` is absent). Do not weaken checks with `strict: false`, `skipLibCheck: true`, or `[key: string]: any` escape hatches. WinRT TS E2E (`.\tests\e2e\e2e_test.ps1 -Lang ts`) also enforces strict `tsc --noEmit` across all generated `.d.ts` files and `tests/e2e/typecheck/ts_generated_api.ts` against `bindings/js/dist/winrt.d.ts`.
- **Python (`.pyi` stubs and runtime protocols)**: Any change to generated `.pyi` stubs or `bindings/py` runtime typing must be verified with both `mypy --strict` and `pyright` (including negative cases) plus recursive API verification via `python bindings\py\tests\run_stubtest.py dynwinrt --allowlist bindings\py\stubtest_allowlist.txt --ignore-disjoint-bases`. Reuse the shared Python type-checker helpers in `tools/dynwinrt-codegen/tests/common/mod.rs` and run `cargo test -p dynwinrt-codegen` with `DYNWINRT_REQUIRE_MYPY=1` and `DYNWINRT_REQUIRE_PYRIGHT=1` (setting `DYNWINRT_TEST_PYTHON` / `DYNWINRT_PYRIGHT` as needed). WinRT Python E2E (`.\tests\e2e\e2e_test.ps1 -Lang py`) also enforces full-package `mypy --strict` and `pyright` (strict mode across all generated `.pyi` stubs and `tests/e2e/typecheck/python_generated_api.py`).

### Code Generator (dynwinrt-codegen)
- `src/codegen/winrt/javascript/project/` + `ir.rs` — Build the JavaScript/TypeScript projection IR from parsed metadata
- `src/codegen/winrt/javascript/render/` — Render CommonJS `.js` and `.d.ts` declarations
- `src/codegen/winrt/javascript/generator.rs` — Index-file generation and ESM/CommonJS facades
- `src/codegen/winrt/python/generator/` + `stubs.rs` — Python `.py` and `.pyi` generation
- `src/codegen/winrt/shared/` — Shared WinRT dependency, import, and documentation helpers
- `--lang js` generates CommonJS `.js`, ESM index facades, and `.d.ts` with the `DynWinRtType`/`DynWinRtValue` API (camelCase)
- `--lang py` generates `.py`, `.pyi`, and a `py.typed` marker by default using the `DynWinRTType`/`DynWinRTValue` API (snake_case); `--no-pyi` opts out

### Python Binding API Names
- Types: `DynWinRTType.i32_type()`, `DynWinRTType.hstring()`, `DynWinRTType.bool_type()`, etc.
- Values: `DynWinRTValue.from_i32()`, `DynWinRTValue.from_hstring()`, `DynWinRTValue.from_bool()`
- GUID: `WinGUID.parse('...')`
- Method call: `method_handle.invoke(obj, [args])` → returns single `DynWinRTValue`
- `IReference<T>` values project as native values plus `None`; generated `IReference_*` wrappers remain accepted for input compatibility
- Generated `Object` positions stay raw `DynWinRTValue`s; `unbox_object(raw, preserve_type=False)` and `to_winrt_object(value, property_type=None)` convert boxed values explicitly, with tags, typed arrays, `Point`/`Size`/`Rect` and `PropertyType` in `dynwinrt.values` (never guess a WinRT type)
- `dynwinrt.values.object_value_view(map, preserve_type=False)` is the opt-in, live converting view of a generated map that QueryInterface confirms as `IMap`/`IMapView<String or Guid, Object>`; reads unbox, writes use `to_winrt_object`, and `view.raw` stays native

### Common Issues
- `test_initialize` is `#[ignore]` — requires `WINAPPSDK_BOOTSTRAP_DLL_PATH` env var
- Python `@property` must come before `@prop.setter` — codegen reorders methods for this
- Windows SDK winmd is at `C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd`
