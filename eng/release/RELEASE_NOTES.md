## Prerelease v0.1.0-preview.28

This preview speeds up WinRT calls, adds read-only runtime diagnostics, brings safe Classic COM bindings to WMI queries and UI Automation, and expands Flat Win32 thread support. The npm and PyPI code generators now default to their own languages. These changes are relative to preview.27.

## Packages and installation

- `@microsoft/dynwinrt` / `@microsoft/dynwinrt-codegen` — JavaScript/TypeScript runtime and code generator.
- `dynwinrt` / `dynwinrt-codegen` — Native Python runtime and standalone code generator.

- **Platforms:** Windows x64 and ARM64 (API availability varies by Windows version, SDK, package identity, and hardware).
- **Runtimes:** Node.js 18+ (x64/ARM64); CPython 3.11–3.15 (including 3.14t and 3.15t).
- **Compatibility:** Match JS runtime and codegen versions; generated Python packages require `dynwinrt>=0.1.0rc28,<0.2.0`.

```powershell
npm install @microsoft/dynwinrt@0.1.0-preview.28
npm install -D @microsoft/dynwinrt-codegen@0.1.0-preview.28
python -m pip install --pre "dynwinrt==0.1.0rc28" "dynwinrt-codegen==0.1.0rc28"
```

## Highlights

### WinRT performance and runtime diagnostics

- Pack or unpack a WinRT struct in one native call instead of crossing the JS or Python boundary once per field. See the updated [WinRT benchmarks](https://github.com/microsoft/dynwinrt/blob/main/docs/benchmarks/BENCHMARK_ANALYSIS.md). ([#432](https://github.com/microsoft/dynwinrt/pull/432), [#433](https://github.com/microsoft/dynwinrt/pull/433), [#434](https://github.com/microsoft/dynwinrt/pull/434))
- Fuse JS factory lookup and dispatch for generated static methods and non-composable constructors. Speed up Python object getters by returning `None` directly for null results and caching projected return types on first use. ([#438](https://github.com/microsoft/dynwinrt/pull/438), [#439](https://github.com/microsoft/dynwinrt/pull/439))
- Release remaining JS Classic COM owners before the last explicit COM or WinRT apartment lease closes. Share one Windows App SDK Bootstrap initialization across matching Python calls. ([#437](https://github.com/microsoft/dynwinrt/pull/437), [#436](https://github.com/microsoft/dynwinrt/pull/436))
- Compare read-only snapshots from `getRuntimeDiagnostics()` / `get_runtime_diagnostics()` to track apartment state and live WinRT, Classic COM, and Win32 resources. End-to-end tests now check for leaks after teardown. ([#440](https://github.com/microsoft/dynwinrt/pull/440), [#442](https://github.com/microsoft/dynwinrt/pull/442))

### Classic COM (JS/TS and Python)

- Negotiate WIC pixel formats with writable GUIDs and pass nullable scalar in/out positions to DirectShow seeking methods. ([#443](https://github.com/microsoft/dynwinrt/pull/443))
- Read only initialized elements from caller-sized output arrays. Timed WMI enumeration with `IEnumWbemClassObject.next(timeout, count)` returns both the HRESULT and fetched rows, including partial results on timeout. ([#445](https://github.com/microsoft/dynwinrt/pull/445))
- Query WMI with safe `IWbemClassObject` bindings and read managed `VARIANT` outputs from audited WMI and property bag methods. ([#446](https://github.com/microsoft/dynwinrt/pull/446))
- Use safe bindings for `IUIAutomation` through `IUIAutomation6`, retrieve And/Or condition children as arrays, and read Shell strings with `IShellItem2.getString` / `get_string`. ([#447](https://github.com/microsoft/dynwinrt/pull/447))

### Flat Win32 (JS/TS and Python)

- Use borrowed `GetCurrentProcess` and `GetCurrentThread` pseudo-handles without closing them. `GetThreadDescription` preserves the HRESULT, copies the string on success, and frees the native allocation. See the new [Flat Win32 guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/flat-win32-usage.md). ([#450](https://github.com/microsoft/dynwinrt/pull/450), [#451](https://github.com/microsoft/dynwinrt/pull/451))
- Check JS/Python call plan parity and report typed omission reasons with `win32-census --winmd <PATH> --json --include-omissions`. The [Flat Win32 census](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/flat-win32-contracts.md) covers `9,524 / 18,321` exports (`51.98%` across 183 namespaces) with Win32 metadata `71.0.14-preview`. ([#449](https://github.com/microsoft/dynwinrt/pull/449))

### Codegen, guides, and samples

- Check the installed version with `--version` / `-V` and use `-o` for `--output`. Group `generate --help` by task, hide internal census commands from top-level help, and simplify npm argument forwarding. ([#453](https://github.com/microsoft/dynwinrt/pull/453))
- Repeat `--winmd` for generation inputs and `--ref` for resolution-only metadata. Set packaging defaults in a v1 `--spec`, including Python stubs and wheels, Bootstrap, and native DLLs. Use `search --lang` for language-specific support checks. `search` and `inspect` accept `--folder` and can use `DYNWINRT_WIN32_WINMD` for COM and Win32 discovery; `generate` still needs explicit Win32 metadata. ([#454](https://github.com/microsoft/dynwinrt/pull/454))
- Start with `Uri` in the [getting started guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/getting-started.md), then choose [samples by task and prerequisites](https://github.com/microsoft/dynwinrt/blob/main/samples/README.md). The updated guides cover [Python packaging](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/generated-packages.md) and separate everyday Classic COM examples from the [advanced reference](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-advanced.md). ([#460](https://github.com/microsoft/dynwinrt/pull/460), [#458](https://github.com/microsoft/dynwinrt/pull/458))
- Shorten npm and PyPI READMEs, update Rust, npm, and PyPI package metadata, and refresh the roadmap, Python checklist, and contributor guidance. ([#444](https://github.com/microsoft/dynwinrt/pull/444), [#459](https://github.com/microsoft/dynwinrt/pull/459), [#431](https://github.com/microsoft/dynwinrt/pull/431), [#457](https://github.com/microsoft/dynwinrt/pull/457))
- Install the same [dynwinrt agent plugin](https://github.com/microsoft/dynwinrt/tree/main/plugins/dynwinrt) through the GitHub Copilot CLI, Claude Code, or Codex marketplace. [llms.txt](https://github.com/microsoft/dynwinrt/blob/main/llms.txt) links to API selection, generation, and lifetime guidance. ([#461](https://github.com/microsoft/dynwinrt/pull/461))

## Upgrade notes

Upgrade runtime and codegen together, delete existing generated directories, and regenerate cleanly.

- **Runtime-only upgrades:** Existing `preview.27` JS and Python bindings, including generated Classic COM `*Unsafe` companions, continue to run on the `preview.28` runtimes without regeneration. Regenerate to use the new projections and generated fast paths.
- **Classic COM imports:** Regeneration replaces `IEnumWbemClassObjectUnsafe`, `IWbemClassObjectUnsafe`, and `IUIAutomationUnsafe` with safe `IEnumWbemClassObject`, `IWbemClassObject`, and `IUIAutomation` bindings. Import them from the generated `com` entrypoint instead of `com/unsafe`. Use `projectAs` / `project_as` for existing native values. Pass only the timeout and count to the WMI enumerator's `next`, not raw output buffers. See the [JS](https://github.com/microsoft/dynwinrt/tree/main/samples/js/com) and [Python](https://github.com/microsoft/dynwinrt/tree/main/samples/python/com) samples.
- **Classic COM coverage:** Stricter checks for interface pointer depth, counted text bounds, and initialized output ranges also remove some previously safe projections. With Win32 metadata `71.0.14-preview`, the [complete safe census](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/classic-com-support.md) is `5,699 / 7,929` interfaces (`71.88%`), down from `5,718` in preview.27. Check affected targets with `inspect` before regenerating.
- **Codegen language:** npm `@microsoft/dynwinrt-codegen` defaults to `js` and rejects `--lang py`. PyPI `dynwinrt-codegen` defaults to `py` and rejects `--lang js`. Use the package for your target language or a Cargo workspace build, which supports both and defaults to `js`. This also applies to the resolved language from `--spec`. ([#455](https://github.com/microsoft/dynwinrt/pull/455))
- **JS apartments:** Finish callbacks and await pending deliveries before leaving the last explicit apartment lease. Remaining apartment-owned Classic COM handles become unusable, even after re-entry.
- **Python Windows App SDK:** Each matching `init_winappsdk()` call returns an independent lease. Conflicting versions, tags, minimum versions, options, or Bootstrap DLL selections raise `ValueError` without changing the active initialization. Release all leases or call `shutdown_winappsdk()` before changing settings.

## Known boundaries

- **Bootstrap and WinUI:** Bootstrap DLL discovery is opt-in, not part of initialization. Deploy the Windows App Runtime, release WinAppSDK objects before `shutdown()`, and meet redistribution terms. `Microsoft.UI.Interop` requires `Microsoft.Internal.FrameworkUdk.dll` via Bootstrap or package identity.
- **Callbacks:** JS full-signature delegates and implementations are owner-thread-only. Background void notifications queue up to 1,024 pending calls per delegate; a full or closing queue returns `E_FAIL`. Python `agile=True` applies to standalone `DynWinRTImplementation.create()`, not generated `.implement()` or the objects passed to callbacks.
- **Electron and SEA:** `withByteView()` fails closed under Electron's V8 sandbox (use `toBuffer()` for `IBuffer`). Unpack `.node` and `_native/**/*.dll` via `asarUnpack`. SEA requires the matching native addon on disk.
- **Python:** On 3.14t/3.15t, import `dynwinrt` and generated modules on the main thread first. `RoApartment` and `projected_lifetime_scope()` are thread-local. Embedded hosts must stop callbacks, drain in-flight work, and call `shutdown_python_callbacks()` before finalizing Python.
- **Experimental APIs:** Classic COM, Flat Win32, and WinUI hosting remain experimental. Flat Win32 is unsupported on 32-bit (`i686`); census figures measure generation, not live API availability.

Details: [Python runtime](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/python/runtime-reference.md), [JavaScript runtime](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/node/runtime-reference.md), [code generator](https://github.com/microsoft/dynwinrt/blob/main/tools/dynwinrt-codegen/README.md), [Classic COM guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/windows/classic-com-usage.md), [Flat Win32 architecture](https://github.com/microsoft/dynwinrt/blob/main/docs/architecture/flat-win32-contracts.md), [troubleshooting guide](https://github.com/microsoft/dynwinrt/blob/main/docs/guides/troubleshooting.md), and [README](https://github.com/microsoft/dynwinrt#readme).
