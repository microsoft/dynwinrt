# Native Layer Performance Analysis

> **Recorded benchmark snapshot (December 2026 — Perf Wave P0–P8).** These
> measurements document specific revisions and hardware, not permanent
> performance guarantees. Re-run the commands below before making current
> performance decisions.

## Perf Wave Recorded Benchmark Snapshot (December 2026)

End-to-end `--release` (`opt-level = 3`, `lto = true`, `codegen-units = 1`) comparison of **`origin/main` (`38885356`, including Wave 7 Python Classic COM)** against **Perf Wave P0–P8 (`origin/dev/perf` `7064a869`, PRs `#307`–`#311` and `#316`–`#321`)**, measured sequentially on the same host with live Windows API assertions before every timing loop.

### Host & Toolchain

| Component | Version / Details |
|-----------|-------------------|
| CPU | Intel(R) Xeon(R) Platinum 8370C @ 2.80 GHz (8 cores / 16 logical processors) |
| OS | Microsoft Windows 11 Enterprise 10.0.26300 (Build 26300) |
| Rust | `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1` (`--release`, LTO, `codegen-units = 1`) |
| Node.js | `v26.13.0` (`npm 11.20.0`) |
| Python | `CPython 3.13.17`, `maturin 1.16.0` |
| Windows SDK WinRT metadata | `Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd` |
| Win32 metadata | `Microsoft.Windows.SDK.Win32Metadata.71.0.14-preview` (`Windows.Win32.winmd`, 24,355,840 B) |

---

### 1. Core Rust (`crates/dynwinrt` — `core_micro`)

`crates/dynwinrt/benches/core_micro.rs` was introduced in P0 (`#307`). Because `origin/main` (`38885356`) predates P0, the `38885356` column was measured by overlaying P0's initial `core_micro.rs` (`10b79277`) and its `[[bench]]` entry onto a temporary detached `38885356` worktree under the identical `--release` LTO profile. By contrast, `7064a869` runs the current `core_micro.rs`, which includes P4b's (`#320`) updates to use typed `IUriRuntimeClass` interface signatures (`table.interface(uri_iid)` at lines 56, 63, 97, and 104) and a QI-verified `IInspectable` argument (`WinRTValue::query_interface` at line 398) for `property_value/create_inspectable`. Consequently, rows marked `¹` compare the pre-P4b unverified path against the P4b QI-verified end-to-end path rather than identical harness inputs. All values are Criterion point estimates.

| Benchmark | `main` (`38885356`) | Perf Wave (`7064a869`) | Speedup |
|-----------|--------------------:|-----------------------:|--------:|
| `handle_bind/i_uri_method_slot_19_get_port` | 183.63 ns | 48.52 ns | **3.78x** |
| `handle_bind/i_uri_method_slot_22_combine_uri` | 207.76 ns | 48.35 ns | **4.30x** |
| `fast_getters/call_getter_i32/get_Port` | 7.55 ns | 5.03 ns | **1.50x** |
| `fast_getters/call_getter_bool/get_Suspicious` | 7.88 ns | 6.55 ns | **1.20x** |
| `fast_getters/call_getter_hstring/get_Host` | 22.22 ns | 20.50 ns | **1.08x** |
| `fast_getters/call_getter_object/get_QueryParsed` | 33.66 ns | 33.80 ns | 1.00x |
| `metadata_iid/ivector_hstring_iid` | 1,907.20 ns | 19.27 ns | **98.98x** |
| `value_type_data/basic_geoposition_24b_alloc_set3_drop` | 340.45 ns | 40.05 ns | **8.50x** |
| `property_value/create_string` | 1,295.30 ns | 348.72 ns | **3.71x** |
| `property_value/create_int32` | 314.38 ns | 326.83 ns | 0.96x |
| `property_value/create_inspectable`¹ | 184.93 ns | 135.24 ns | **1.37x** |
| `uri_methods/create_uri`¹ | 1,717.00 ns | 703.59 ns | **2.44x** |
| `uri_methods/equals`¹ | 479.09 ns | 417.72 ns | **1.15x** |
| `geopoint/create` | 1,658.70 ns | 600.41 ns | **2.76x** |
| `win32_call_plan/get_current_process_id` | 197.16 ns | 27.61 ns | **7.14x** |

> ¹ Harness evolved in P4b (`#320`): `38885356` used P0 `core_micro.rs` (`10b79277`) with untyped `table.object()` URI signatures (`CreateUri`, `CreateWithRelativeUri`, `Equals`, `CombineUri`) and unverified `WinRTValue::Object` input for `property_value/create_inspectable`, whereas `7064a869` registers `table.interface(uri_iid)` and passes `WinRTValue::query_interface(..., &IInspectable::IID)`. These rows compare the end-to-end pre-P4b unverified path against the P4b QI-verified path rather than identical harness inputs.

---

### 2. Generated JavaScript & Flat Win32 (`bindings/js`)

#### Generated WinRT JS (`benchmarks/js/bench_generated.mjs`, 10,000 iters, 500 warmup, 5 cold startup runs)

| Benchmark | CJS `main` | CJS Perf Wave | CJS Speedup | ESM `main` | ESM Perf Wave | ESM Speedup |
|-----------|-----------:|--------------:|------------:|-----------:|--------------:|------------:|
| `uri.port` | 3,311.5 ns | 762.4 ns | **4.34x** | 3,003.4 ns | 716.4 ns | **4.19x** |
| `uri.host` | 3,923.8 ns | 823.7 ns | **4.76x** | 3,585.8 ns | 771.7 ns | **4.65x** |
| `uri.suspicious` | 3,614.9 ns | 662.6 ns | **5.46x** | 3,332.4 ns | 652.0 ns | **5.11x** |
| `uri.queryParsed (no scope)` | 9,759.3 ns | 3,010.2 ns | **3.24x** | 9,474.8 ns | 2,907.7 ns | **3.26x** |
| `uri.absoluteCanonicalUri` | 7,801.5 ns | 1,179.1 ns | **6.62x** | 8,173.7 ns | 1,083.6 ns | **7.54x** |
| `uri.equals(uri2)` | 15,562.1 ns | 5,106.5 ns | **3.05x** | 15,130.1 ns | 5,310.2 ns | **2.85x** |
| `uri.combineUri("/sub")` | 21,458.7 ns | 8,867.8 ns | **2.42x** | 20,744.7 ns | 8,604.9 ns | **2.41x** |
| `Uri.createUri (no scope)` | 19,895.0 ns | 7,062.5 ns | **2.82x** | 19,241.1 ns | 7,586.3 ns | **2.54x** |
| `PropertyValue.createInt32` | 11,129.2 ns | 4,766.0 ns | **2.34x** | 11,128.6 ns | 4,672.1 ns | **2.38x** |
| `PropertyValue.createDouble` | 10,882.6 ns | 6,629.2 ns | **1.64x** | 10,800.4 ns | 4,212.9 ns | **2.56x** |
| `PropertyValue.createString` | 13,521.6 ns | 6,810.9 ns | **1.99x** | 13,526.2 ns | 5,214.9 ns | **2.59x** |
| `Geopoint.create` | 20,738.7 ns | 12,038.6 ns | **1.72x** | 20,692.8 ns | 10,388.8 ns | **1.99x** |
| `Buffer.create(64) + length` | 17,488.7 ns | 3,997.1 ns | **4.38x** | 17,265.1 ns | 3,715.2 ns | **4.65x** |
| `uri.port (active scope)` | 3,676.0 ns | 709.1 ns | **5.18x** | 3,798.5 ns | 694.6 ns | **5.47x** |
| `uri.queryParsed (active scope)` | 10,394.2 ns | 4,650.4 ns | **2.24x** | 10,182.5 ns | 4,158.9 ns | **2.45x** |
| `Uri.createUri (active scope)` | 22,474.5 ns | 8,512.4 ns | **2.64x** | 21,779.5 ns | 7,591.1 ns | **2.87x** |
| `withProjectedLifetimeScope(Uri.createUri)` | 29,706.8 ns | 16,929.8 ns | **1.75x** | 29,104.4 ns | 16,822.8 ns | **1.73x** |

| Cold Startup (fresh Node subprocesses, median of 5) | `main` (`38885356`) | Perf Wave (`7064a869`) | Speedup |
|-----------------------------------------------------|--------------------:|-----------------------:|--------:|
| `cold_require_runtime` (CJS run) | 26.39 ms | 25.90 ms | 1.02x |
| `cold_load_uri_cjs` | 30.82 ms | 30.72 ms | 1.00x |
| `cold_require_runtime` (ESM run) | 25.51 ms | 29.88 ms | 0.85x |
| `cold_load_uri_esm` | 49.48 ms | 49.60 ms | 1.00x |

#### Flat Win32 JS (standalone script, 10,000 iters, 500 warmup)

Measured with a standalone Node.js `--release` timing script (not emitted by `benchmarks/js/bench_generated.mjs`) against generated `Windows.Win32.System.Threading.Apis` / `Windows.Win32.System.SystemInformation.Apis` and direct `DynWin32Function.bind` (`kernel32.dll!GetCurrentProcessId`), verifying exact `process.pid` / non-zero tick values before timing:

| Benchmark | `main` (`38885356`) | Perf Wave (`7064a869`) | Speedup |
|-----------|--------------------:|-----------------------:|--------:|
| `getCurrentProcessId()` (generated) | 4,771.5 ns | 267.1 ns | **17.86x** |
| `GetCurrentProcessId` (`plan.invoke([])` + `DynWin32.toNumber`) | 4,097.2 ns | 3,647.7 ns | **1.12x** |
| `GetCurrentProcessId` (`plan.invokeU32([])`, added in P2) | — | 536.8 ns | — |
| `getTickCount64()` (generated) | 5,020.2 ns | 4,228.8 ns | **1.19x** |

---

### 3. Generated Python WinRT (`bindings/py` — `benchmarks/py/bench_generated.py`)

Measured with 10,000 timed iterations, 500 warmup, and 5 cold subprocess runs per import probe.

#### Implicit MTA

| Benchmark | `main` (`38885356`) | Perf Wave (`7064a869`) | Speedup |
|-----------|--------------------:|-----------------------:|--------:|
| `uri.port` | 1,406.2 ns | 258.9 ns | **5.43x** |
| `uri.host` | 1,314.0 ns | 317.9 ns | **4.13x** |
| `uri.suspicious` | 971.7 ns | 247.1 ns | **3.93x** |
| `uri.query_parsed` | 4,482.9 ns | 1,884.2 ns | **2.38x** |
| `uri.absolute_canonical_uri` | 2,109.2 ns | 361.7 ns | **5.83x** |
| `uri.equals(uri2)` | 5,864.7 ns | 4,434.5 ns | **1.32x** |
| `Uri.create_uri` | 18,146.2 ns | 6,778.9 ns | **2.68x** |
| `uri.combine_uri('/sub')` | 14,722.6 ns | 6,881.8 ns | **2.14x** |
| `PropertyValue.create_int32` | 6,327.9 ns | 2,287.3 ns | **2.77x** |
| `PropertyValue.create_double` | 6,463.6 ns | 2,265.2 ns | **2.85x** |
| `PropertyValue.create_string` | 7,771.9 ns | 2,353.1 ns | **3.30x** |
| `Geopoint.create` | 16,227.3 ns | 3,667.9 ns | **4.42x** |
| `Buffer.create(64) + length` | 12,968.2 ns | 2,489.5 ns | **5.21x** |

#### Managed `RoApartment()` + `projected_lifetime_scope()`

| Benchmark | `main` (`38885356`) | Perf Wave (`7064a869`) | Speedup |
|-----------|--------------------:|-----------------------:|--------:|
| `uri.port` | 1,024.1 ns | 246.9 ns | **4.15x** |
| `uri.host` | 1,251.4 ns | 286.4 ns | **4.37x** |
| `uri.query_parsed` | 20,263.1 ns | 3,543.0 ns | **5.72x** |
| `Uri.create_uri` | 34,919.4 ns | 7,391.1 ns | **4.72x** |
| `projected_lifetime_scope(Uri.create_uri)` | 59,153.2 ns | 14,142.8 ns | **4.18x** |

#### Cold Startup (fresh Python 3.13 subprocesses, median of 5)

| Startup Probe | `main` (`38885356`) | Perf Wave (`7064a869`) | Speedup | Notes |
|---------------|--------------------:|-----------------------:|--------:|-------|
| `cold_import_dynwinrt` | 241.11 ms | 145.79 ms | **1.65x** | `asyncio` loaded eagerly: `True` → `False` |
| `cold_import_uri` | 261.20 ms | 156.57 ms | **1.67x** | `from bench_pkg.windows.foundation import Uri` |
| `cold_import_xaml_FrameworkElement` | 320.94 ms | 188.11 ms | **1.71x** | Standalone script (not in `bench_generated.py`): `from xaml_pkg.windows.ui.xaml import FrameworkElement` on `--namespace Windows.UI.Xaml --lang py`, median of 5 fresh subprocesses (run 1 uncached `.pyc`: 514.07 ms → 306.77 ms, 1.68x) |

---

### 4. Generated Python Classic COM (`bindings/py` + `dynwinrt-codegen --lang py`, standalone script)

Measured with a standalone Python `--release` timing script (not emitted by `benchmarks/py/bench_generated.py`) inside `ComApartment(COINIT_APARTMENTTHREADED)` with 10,000 timed iterations after 500 warmup iterations against live stock-Windows COM objects (`CreateStreamOnHGlobal`, `CLSID_ShellLink`, `PSCreateMemoryPropertyStore`, `TaskbarList`, `CoGetMalloc`), asserting exact return values before each timing loop.

| Interface & Method | `main` (`38885356`) | Perf Wave (`7064a869`) | Speedup |
|--------------------|--------------------:|-----------------------:|--------:|
| `IStream.revert()` | 970.7 ns | 472.2 ns | **2.06x** |
| `IStream.commit(0)` | 1,980.2 ns | 751.5 ns | **2.64x** |
| `IStream.set_size(64)` | 2,033.5 ns | 854.9 ns | **2.38x** |
| `IStream.seek(0, STREAM_SEEK_SET)` | 5,187.6 ns | 1,188.0 ns | **4.37x** |
| `IShellLinkW.set_hotkey(0x0241)` | 1,997.3 ns | 740.2 ns | **2.70x** |
| `IShellLinkW.set_show_cmd(SW_SHOWMAXIMIZED)` | 1,996.8 ns | 740.5 ns | **2.70x** |
| `IShellLinkW.get_hotkey()` | 1,946.7 ns | 806.1 ns | **2.41x** |
| `IPropertyStore.get_count()` | 1,963.0 ns | 781.3 ns | **2.51x** |
| `IPropertyStore.commit()` | 965.4 ns | 478.3 ns | **2.02x** |
| `ITaskbarList3.hr_init()` | 997.1 ns | 508.4 ns | **1.96x** |
| `IMalloc.heap_minimize()` | 1,421.2 ns | 533.0 ns | **2.67x** |

---

### 5. Codegen CLI (`benchmarks/codegen/bench_codegen.ps1`) & Output Size

Measured with 3 timed runs and 1 warmup run per target using `--release` `dynwinrt-codegen.exe` (`Windows.winmd` 10.0.26100.0 + `Windows.Win32.winmd` 71.0.14-preview).

| Target | `main` Median | Perf Wave Median | Speedup | Files | Output Size (`main` → Perf Wave) |
|--------|--------------:|-----------------:|--------:|------:|---------------------------------:|
| `uri_js` | 123.05 ms | 108.31 ms | **1.14x** | 24 → 24 | 135,427 B → 139,775 B |
| `uri_js_esm` | 113.87 ms | 106.74 ms | **1.07x** | 22 → 22 | 129,381 B → 133,814 B |
| `uri_py` | 219.48 ms | 169.21 ms | **1.30x** | 46 → 46 | 126,936 B → 148,425 B |
| `windows_foundation_js` | 205.37 ms | 181.58 ms | **1.13x** | 70 → 70 | 354,254 B → 346,487 B |
| `windows_foundation_py` | 358.60 ms | 313.67 ms | **1.14x** | 138 → 138 | 317,887 B → 363,150 B |
| `windows_ui_xaml_js` | 4,729.36 ms | 4,635.47 ms | 1.02x | 2,326 → 2,326 | **20,392,899 B → 14,547,008 B (−28.7%)** |
| `windows_ui_xaml_py` | 8,235.88 ms | 8,475.06 ms | 0.97x | 4,896 → 4,896 | 15,987,894 B → 17,932,262 B |
| `com_istream_js` | 197.46 ms | 197.31 ms | 1.00x | 11 → 11 | 17,574 B → 17,555 B |
| `com_census` | 6,182.68 ms | 1,816.40 ms | **3.40x** | — | — |

#### `windows_ui_xaml_js` Bundle Size Breakdown (standalone extension sum)

`bench_codegen.ps1` reports total files and total bytes; the `.js` vs `.d.ts` split below was computed directly across the generated `--namespace Windows.UI.Xaml --lang js` output directory.

| File Category | Files | `main` (`38885356`) | Perf Wave (`7064a869`) | Change |
|---------------|------:|--------------------:|-----------------------:|-------:|
| Total output | 2,326 | 20,392,899 B (19.45 MiB) | 14,547,008 B (13.87 MiB) | **−28.7%** (−5,845,891 B) |
| `.js` files | 1,162 | 15,430,781 B (14.72 MiB) | 9,584,890 B (9.14 MiB) | **−37.9%** (−5,845,891 B) |
| `.d.ts` files | 1,160 | 3,380,722 B (3.22 MiB) | 3,380,722 B (3.22 MiB) | 0.0% |
| Other (manifests/indexes) | 4 | 1,581,396 B (1.51 MiB) | 1,581,396 B (1.51 MiB) | 0.0% |

### Reproducing the Perf Wave Benchmarks

The commands below directly reproduce the **Perf Wave (`7064a869`)** numbers emitted by the four checked-in benchmark harnesses (Core Rust `core_micro`, Generated JS WinRT CJS/ESM + `cold_require_runtime`/`cold_load_uri_*`, Generated Python WinRT + `cold_import_dynwinrt`/`cold_import_uri`, and Codegen CLI wall-clock/total-size targets):

```powershell
# 1. Build --release binaries (LTO + codegen-units=1)
cargo build -p dynwinrt-codegen --release
Push-Location bindings\js; npm install; npm run build; Pop-Location
Push-Location bindings\py; maturin build --release; Pop-Location
# Install the built wheel from target\wheels\*.whl into your Python 3.11+ venv

# 2. Core Rust microbenchmarks
cargo bench -p dynwinrt --bench core_micro

# 3. Generated JS WinRT benchmarks (CJS + ESM)
node benchmarks\js\bench_generated.mjs --module-format cjs --iterations 10000 --warmup 500 --startup-runs 5
node benchmarks\js\bench_generated.mjs --module-format esm --iterations 10000 --warmup 500 --startup-runs 5

# 4. Generated Python WinRT benchmarks
python benchmarks\py\bench_generated.py --iterations 10000 --warmup 500 --startup-runs 5

# 5. Codegen CLI benchmarks (requires Windows.Win32.winmd for Classic COM targets)
.\benchmarks\codegen\bench_codegen.ps1 -Runs 3 -Warmup 1
```

**Notes on reproducing the historical `origin/main` (`38885356`) baseline and standalone measurements:**

- **Historical `38885356` baseline:** `origin/main` (`38885356`) predates the P0 (`#307`) benchmark harnesses. Reproducing its baseline requires checking out `38885356` in a separate worktree, building its `--release` `dynwinrt-codegen`, JS addon, and Python wheel, overlaying P0's `crates/dynwinrt/benches/core_micro.rs` (`10b79277`) plus its `[[bench]]` stanza in `crates/dynwinrt/Cargo.toml` for `cargo bench -p dynwinrt --bench core_micro`, and pointing the checked-in `benchmarks/` scripts (`--codegen`, `--runtime`, `-Codegen`, and an isolated Python venv) at `38885356`'s built artifacts.
- **Standalone script measurements (not emitted by the four commands above):**
  - **Flat Win32 JS (`getCurrentProcessId`, `getTickCount64`, `plan.invoke`/`plan.invokeU32`):** standalone Node.js script generating `Windows.Win32.System.Threading.Apis` and `Windows.Win32.System.SystemInformation.Apis` from `Windows.Win32.winmd` and timing 10,000 iterations after 500 warmup iterations against each revision's `--release` JS addon.
  - **Generated Python Classic COM (11-method table across `IStream`, `IShellLinkW`, `IPropertyStore`, `ITaskbarList3`, `IMalloc`):** standalone Python script generating those interfaces from `Windows.Win32.winmd` (`--lang py`) and timing 10,000 iterations after 500 warmup iterations inside `ComApartment(COINIT_APARTMENTTHREADED)` against each revision's `--release` wheel.
  - **Cold `Windows.UI.Xaml.FrameworkElement` Python import (`cold_import_xaml_FrameworkElement`):** standalone Python script generating `--namespace Windows.UI.Xaml --lang py` and taking the median across 5 fresh Python 3.13 subprocesses executing `from xaml_pkg.windows.ui.xaml import FrameworkElement`.
  - **`windows_ui_xaml_js` `.js` vs `.d.ts` byte breakdown:** file-extension byte sums computed over the `--namespace Windows.UI.Xaml --lang js` generated output directory.

---

## Archived Snapshot: Native N-API Breakdown (August 2026)

> **Archived recorded benchmark snapshot (August 2026).** Retained for
> historical reference on raw N-API vs napi-rs overhead decomposition prior to
> the December 2026 Perf Wave.

Benchmark for direct napi calls (no Electron IPC). Measures the actual overhead of dynwinrt's dynamic dispatch compared to static C++/WinRT projections.

Environment: AMD Ryzen 9 7940HX, Windows 11, Node.js v22. All Rust builds: release + LTO + codegen-units=1.

---

### Recorded Performance (napi-rs standard path)

JS → **napi-rs** → **dynwinrt** (Rust + libffi) → COM vtable.

#### By parameter count

| Params | API | Static | Dynamic | Ratio | Overhead |
|--------|-----|--------|---------|-------|----------|
| 0 in → 1 out | `Uri.get_Host()` | 80 ns | 1.09 µs | 13.6x | +1.01 µs |
| 1 in → 1 out | `Uri.CombineUri(hstring)` | 1.31 µs | 3.38 µs | 2.6x | +2.07 µs |
| 2 in → 1 out | `Uri.CreateWithRelativeUri(hstring, hstring)` | 1.38 µs | 5.13 µs | 3.7x | +3.75 µs |

#### By input type

| Input type | API | Static | Dynamic | Ratio | Overhead |
|------------|-----|--------|---------|-------|----------|
| i32 | `PropertyValue.CreateInt32(42)` | 370 ns | 1.95 µs | 5.3x | +1.58 µs |
| f64 | `PropertyValue.CreateDouble(3.14)` | 370 ns | 3.09 µs | 8.4x | +2.72 µs |
| bool | `PropertyValue.CreateBoolean(true)` | 334 ns | 3.00 µs | 9.0x | +2.67 µs |
| hstring | `PropertyValue.CreateString("hello")` | 393 ns | 4.17 µs | 10.6x | +3.78 µs |
| struct (3×f64) | `Geopoint.Create(BasicGeoposition)` | 410 ns | 6.70 µs | 16.3x | +6.29 µs |

#### By return type

| Return type | API | Static | Dynamic | Ratio | Overhead |
|-------------|-----|--------|---------|-------|----------|
| i32 | `Uri.get_Port()` | 48 ns | 1.55 µs | 32x | +1.50 µs |
| bool | `Uri.get_Suspicious()` | 47 ns | 1.78 µs | 38x | +1.73 µs |
| hstring | `Uri.get_Host()` | 233 ns | 1.24 µs | 5.3x | +1.01 µs |

High ratios on i32/bool are because C++/WinRT getters are extremely fast (~48 ns). **Absolute overhead is consistent (~1-1.7 µs)** across all return types — this is acceptable for most application scenarios.

#### Batch workload

| Workload | Static | Dynamic | Ratio | Overhead |
|----------|--------|---------|-------|----------|
| 200× create Uri + read Host | 395 µs | 2.10 ms | 5.3x | +1.71 ms |

---

### Where the Overhead Comes From

The standard `invoke()` path crosses the napi boundary multiple times per call. This is the dominant cost:

| Layer | Per-call | Source |
|-------|----------|--------|
| COM vtable dispatch | <1 ns | Function pointer indirection |
| dynwinrt Rust core | ~10 ns | RwLock read + vtable ptr extraction |
| Raw N-API boundary | ~30-70 ns | `napi_get_value_external` + `napi_create_string_utf16` |
| **napi-rs macro layer** | **+75-170 ns** | Type checking, class unwrap, UTF-8 string roundtrip |
| DynWinRtValue wrapping | +100-200 ns | External creation, Vec allocation |
| Extra napi call (`.toString()`) | +500-1000 ns | Second napi boundary crossing for result extraction |

The **napi-rs macro layer** and **extra napi calls** are the main bottleneck — not dynwinrt's dynamic dispatch itself.

#### Complete call path breakdown (get_Port → i32)

```
38 ns   C++ static (node-addon-api + C++/WinRT)
48 ns   Rust raw N-API + dynwinrt          = 38 + 10 ns dynwinrt dispatch
124 ns  napi-rs fast path (getI32)         = 48 + 76 ns napi-rs macro overhead
1180 ns Standard (invoke + toNumber)       = 124 + 1056 ns (Vec + WinRTValue + 2nd napi call)
```

---

### Performance Optimization Validation

We built optimized fast-path APIs and raw napi-sys bindings to validate that the overhead is in the napi-rs layer, not in dynwinrt itself.

#### 4-Way Comparison

Four JS → native → WinRT paths benchmarked side by side (50,000 iterations):

| Path | Stack |
|------|-------|
| C++ static | JS → node-addon-api → C++/WinRT → COM vtable |
| Rust raw N-API | JS → napi-sys (raw) → windows crate → COM vtable |
| Rust napi-rs | JS → napi-rs (macro) → windows crate → COM vtable |
| Dynamic (standard) | JS → napi-rs → dynwinrt (Rust + libffi) → COM vtable |

##### Getter (0 in → 1 out)

| API | C++ static | Rust raw | Rust napi-rs | Dynamic |
|-----|-----------|----------|-------------|---------|
| `get_Host()` → hstring | 78 ns | 68 ns | 208 ns | 1.17 µs |
| `get_Port()` → i32 | 37 ns | 46 ns | 66 ns | 1.07 µs |
| `get_Suspicious()` → bool | 35 ns | 44 ns | 66 ns | 1.35 µs |
| `get_QueryParsed()` → object | 201 ns | 433 ns | 1.02 µs | 1.25 µs |

##### Factory (1 in → 1 out object)

| API | C++ static | Rust raw | Rust napi-rs | Dynamic |
|-----|-----------|----------|-------------|---------|
| `Uri.CreateUri(hstring)` | 1.03 µs | 711 ns | 2.26 µs | 3.56 µs |
| `PV.CreateInt32(i32)` | 767 ns | 893 ns | 2.03 µs | 3.30 µs |
| `PV.CreateDouble(f64)` | 607 ns | 947 ns | 1.52 µs | 3.98 µs |
| `PV.CreateBoolean(bool)` | 792 ns | 1.12 µs | 1.24 µs | 3.25 µs |
| `PV.CreateString(hstring)` | 567 ns | 1.25 µs | 2.74 µs | 2.93 µs |
| `Geopoint.Create(struct 3×f64)` | 356 ns | 772 ns | 2.84 µs | 4.32 µs |

#### Fast Path Optimization Results

Specialized methods that combine invoke + result extraction into a single napi call:

| Operation | Standard | Fast path (napi-rs) | Raw napi-sys + dynwinrt | C++ static |
|-----------|----------|--------------------|-----------------------|-----------|
| `get_Host()` → string | 1.52 µs | 341 ns | **76 ns** | 68 ns |
| `get_Port()` → i32 | 1.41 µs | 140 ns | **72 ns** | 40 ns |
| `CreateUri(hstring)` → obj | 4.13 µs | 2.19 µs | - | 1.03 µs |
| `PV.CreateInt32(i32)` → obj | 3.06 µs | 1.73 µs | - | 767 ns |

#### Speedup summary

| Optimization | get_Host | get_Port |
|-------------|---------|---------|
| Standard → napi-rs fast path | **4.5x** | **10.1x** |
| Standard → raw napi-sys + dynwinrt | **20.0x** | **19.6x** |
| Raw napi-sys + dynwinrt vs C++ static | **1.1x** | **1.8x** |

---

### Theoretical Performance Limits

#### Recorded production path: napi-rs macros (~1-3 µs overhead)

Our production path uses napi-rs macros for ergonomic Rust ↔ JS bindings. The napi-rs layer adds 75-170 ns per call for type checking and string roundtrips, plus each `DynWinRtValue` argument or result extraction is an extra napi boundary crossing (~500-1000 ns each).

#### Optimized: napi-rs fast path (~100-250 ns overhead)

By combining invoke + result extraction into a single napi call (e.g., `getString()`, `getI32()`), we eliminate extra napi round-trips and Vec allocations. This is **5-10x faster** than the standard path and represents the practical performance ceiling for napi-rs based bindings.

#### Optimal: raw napi-sys + dynwinrt (~10-30 ns overhead)

Bypassing napi-rs entirely and calling napi-sys directly, dynwinrt's dynamic dispatch achieves **near C++/WinRT parity**:

```
                    get_Port → i32 (per-call latency)

C++ static            ██ 37 ns
Rust raw static       ██ 46 ns
Raw napi + dynwinrt   ███ 72 ns          ← dynamic dispatch, near C++ parity
napi-rs fast path     █████ 140 ns
napi-rs standard      ██████████████████████████████████████████████████████████ 1410 ns
```

The ~35 ns gap between raw napi + dynwinrt (72 ns) and C++ static (37 ns) is dynwinrt's RwLock read + libffi dispatch for method lookup — the dynamic dispatch itself (libffi vtable call) adds negligible cost.

**Conclusion**: dynwinrt's core engine is not the bottleneck. The overhead comes from the napi-rs binding layer. With raw N-API bindings, dynamic WinRT invocation matches C++ static projection performance.

---

### How to Run (August 2026 4-Way Native Breakdown)

```bash
# 4-way benchmark (C++ / Rust raw / Rust napi-rs / Dynamic)
cd bindings/js && npm run build
cd benchmarks/js/static-cpp && npm install && npm run build
cargo build -p static-bench-rust --release
cp target/release/static_bench_rust.dll benchmarks/js/static-rust/static_bench_rust.node
cd bindings/js && npx tsx ../../benchmarks/js/bench_3way.ts

# Rust core engine (no JS overhead)
cargo bench -p dynwinrt --bench bench
```
