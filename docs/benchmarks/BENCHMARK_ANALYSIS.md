# Runtime performance

For CLI time, generated files and package sizes, see [Codegen benchmarks](CODEGEN_BENCHMARKS.md).

## Runtime optimizations (December 2026)

**Before** is `main` at `38885356`; **After** is the optimized build at `7064a869`.
These are recorded snapshots, not predictions for current builds.

| Environment | Details |
|---|---|
| Host | Xeon Platinum 8370C, Windows 11 x64 build 26300 |
| Release | Rust 1.99.1, opt-level 3, LTO, one codegen unit |
| Runtimes and SDKs | Node.js 26.13.0, CPython 3.13.17, Windows SDK 10.0.26100.0, Win32Metadata 71.0.14-preview |

The recorded Node.js and Python loops checked live results, warmed up 500 times and timed 10,000 calls. Startup is the median of five fresh processes.

### Node.js · WinRT

CommonJS getters sped up **3.24x–6.62x**. ESM showed the same trend (3.26x–7.54x); loading `Uri` barely changed in either format.

| Getter | Before | After | Speedup |
|---|---:|---:|---:|
| `uri.port` | 3,311.5 ns | 762.4 ns | **4.34x** |
| `uri.host` | 3,923.8 ns | 823.7 ns | **4.76x** |
| `uri.suspicious` | 3,614.9 ns | 662.6 ns | **5.46x** |
| `uri.queryParsed (no scope)` | 9,759.3 ns | 3,010.2 ns | **3.24x** |
| `uri.absoluteCanonicalUri` | 7,801.5 ns | 1,179.1 ns | **6.62x** |

| Method | Before | After | Speedup |
|---|---:|---:|---:|
| `uri.equals(uri2)` | 15,562.1 ns | 5,106.5 ns | **3.05x** |
| `uri.combineUri("/sub")` | 21,458.7 ns | 8,867.8 ns | **2.42x** |

| Factory | Before | After | Speedup |
|---|---:|---:|---:|
| `Uri.createUri (no scope)` | 19,895.0 ns | 7,062.5 ns | **2.82x** |
| `PropertyValue.createInt32` | 11,129.2 ns | 4,766.0 ns | **2.34x** |
| `PropertyValue.createDouble` | 10,882.6 ns | 6,629.2 ns | **1.64x** |
| `PropertyValue.createString` | 13,521.6 ns | 6,810.9 ns | **1.99x** |
| `Geopoint.create` | 20,738.7 ns | 12,038.6 ns | **1.72x** |
| `Buffer.create(64) + length` | 17,488.7 ns | 3,997.1 ns | **4.38x** |

| Lifetime scope | Before | After | Speedup |
|---|---:|---:|---:|
| `uri.port (active scope)` | 3,676.0 ns | 709.1 ns | **5.18x** |
| `uri.queryParsed (active scope)` | 10,394.2 ns | 4,650.4 ns | **2.24x** |
| `Uri.createUri (active scope)` | 22,474.5 ns | 8,512.4 ns | **2.64x** |
| `withProjectedLifetimeScope(Uri.createUri)` | 29,706.8 ns | 16,929.8 ns | **1.75x** |

| Startup | Before | After | Speedup |
|---|---:|---:|---:|
| `cold_require_runtime` (CJS run) | 26.39 ms | 25.90 ms | 1.02x |
| `cold_load_uri_cjs` | 30.82 ms | 30.72 ms | 1.00x |
| `cold_require_runtime` (ESM run) | 25.51 ms | 29.88 ms | 0.85x |
| `cold_load_uri_esm` | 49.48 ms | 49.60 ms | 1.00x |

### Node.js · Flat Win32

The generated PID call improved **17.86x**. The generic plan includes `DynWin32.toNumber`; only the optimized build provides `invokeU32`.

| Call | Before | After | Speedup |
|---|---:|---:|---:|
| Generated `getCurrentProcessId()` | 4,771.5 ns | 267.1 ns | **17.86x** |
| PID via `plan.invoke([])` | 4,097.2 ns | 3,647.7 ns | **1.12x** |
| PID via `plan.invokeU32([])` | — | 536.8 ns | — |
| Generated `getTickCount64()` | 5,020.2 ns | 4,228.8 ns | **1.19x** |

### Python · WinRT

With an implicit MTA, `uri.port` improved **5.43x** and `Buffer` construction plus a length assignment improved **5.21x**.

| Getter | Before | After | Speedup |
|---|---:|---:|---:|
| `uri.port` | 1,406.2 ns | 258.9 ns | **5.43x** |
| `uri.host` | 1,314.0 ns | 317.9 ns | **4.13x** |
| `uri.suspicious` | 971.7 ns | 247.1 ns | **3.93x** |
| `uri.query_parsed` | 4,482.9 ns | 1,884.2 ns | **2.38x** |
| `uri.absolute_canonical_uri` | 2,109.2 ns | 361.7 ns | **5.83x** |

| Method | Before | After | Speedup |
|---|---:|---:|---:|
| `uri.equals(uri2)` | 5,864.7 ns | 4,434.5 ns | **1.32x** |
| `uri.combine_uri('/sub')` | 14,722.6 ns | 6,881.8 ns | **2.14x** |

| Factory | Before | After | Speedup |
|---|---:|---:|---:|
| `Uri.create_uri` | 18,146.2 ns | 6,778.9 ns | **2.68x** |
| `PropertyValue.create_int32` | 6,327.9 ns | 2,287.3 ns | **2.77x** |
| `PropertyValue.create_double` | 6,463.6 ns | 2,265.2 ns | **2.85x** |
| `PropertyValue.create_string` | 7,771.9 ns | 2,353.1 ns | **3.30x** |
| `Geopoint.create` | 16,227.3 ns | 3,667.9 ns | **4.42x** |
| `Buffer.create(64) + length` | 12,968.2 ns | 2,489.5 ns | **5.21x** |

#### Managed: `RoApartment()` + `projected_lifetime_scope()`

| Operation | Before | After | Speedup |
|---|---:|---:|---:|
| `uri.port` | 1,024.1 ns | 246.9 ns | **4.15x** |
| `uri.host` | 1,251.4 ns | 286.4 ns | **4.37x** |
| `uri.query_parsed` | 20,263.1 ns | 3,543.0 ns | **5.72x** |
| `Uri.create_uri` | 34,919.4 ns | 7,391.1 ns | **4.72x** |
| `projected_lifetime_scope(Uri.create_uri)` | 59,153.2 ns | 14,142.8 ns | **4.18x** |

| Startup | Before | After | Speedup |
|---|---:|---:|---:|
| Import `dynwinrt` | 241.11 ms | 145.79 ms | **1.65x** |
| Import `Uri` | 261.20 ms | 156.57 ms | **1.67x** |
| Import XAML `FrameworkElement` | 320.94 ms | 188.11 ms | **1.71x** |

### Python · Classic COM

Stock Windows objects in a single-threaded apartment. `IStream.seek` saw the largest gain (**4.37x**).

| Method | Before | After | Speedup |
|---|---:|---:|---:|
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

### Core Rust

Criterion point estimates. Caching the `IVector<String>` IID cut lookup time from **1,907.20 ns to 19.27 ns**.

| Benchmark | Before | After | Speedup |
|---|---:|---:|---:|
| Bind `Port` | 183.63 ns | 48.52 ns | **3.78x** |
| Bind `CombineUri` | 207.76 ns | 48.35 ns | **4.30x** |
| Get `Port` | 7.55 ns | 5.03 ns | **1.50x** |
| Get `Suspicious` | 7.88 ns | 6.55 ns | **1.20x** |
| Get `Host` | 22.22 ns | 20.50 ns | **1.08x** |
| Get `QueryParsed` | 33.66 ns | 33.80 ns | 1.00x |
| Compute `IVector<String>` IID | 1,907.20 ns | 19.27 ns | **98.98x** |
| Allocate, set and drop `BasicGeoposition` | 340.45 ns | 40.05 ns | **8.50x** |
| Box string | 1,295.30 ns | 348.72 ns | **3.71x** |
| Box Int32 | 314.38 ns | 326.83 ns | 0.96x |
| Box inspectable | 184.93 ns | 135.24 ns | **1.37x** |
| Create URI | 1,717.00 ns | 703.59 ns | **2.44x** |
| Compare URIs | 479.09 ns | 417.72 ns | **1.15x** |
| Create geopoint | 1,658.70 ns | 600.41 ns | **2.76x** |
| Win32 PID call plan | 197.16 ns | 27.61 ns | **7.14x** |

The baseline used the `core_micro` harness from `10b79277`. The optimized build used typed URI signatures and a QueryInterface-verified inspectable, so the URI and inspectable rows compare different call paths.

## Factory calls, object release and struct marshaling (December 25, 2026)

We rebuilt each revision with its own release generator and bindings. The benchmark scripts were unchanged across revisions. We measured all three revisions on the same host in a separate run from the earlier comparison.

| Environment | Details |
|---|---|
| Host | Intel Xeon Platinum 8370C @ 2.80 GHz, 8 cores / 16 logical processors, Windows 11 Enterprise x64 build 26300 |
| Release | Rust 1.99.1, opt-level 3, LTO, one codegen unit, Windows SDK 10.0.26100.0 |
| Runtimes | Node.js 26.15.1 x64, CPython 3.13.17 x64 |
| PyWinRT | Static: runtime and projections 3.2.1. Dynamic: runtime 4.2.1, projections `4!10.0.28000.3231` |
| Baseline | `eee1f1c7` |
| Factory and release optimizations | `b38082e1` (also includes the subsequent JS apartment fix and documentation changes) |
| With struct marshaling | `3199b7d8` (includes both JS and Python struct changes) |

### Python vs PyWinRT (December 2026)

We ran each projection in a separate CPython 3.13 environment on the same host. Each round checks live results after 500 warmups. Times are medians of five rounds of 10,000 calls.

All five columns include release of owned results inside the timed loop (`release_projected` for dynwinrt, dropping the last reference for PyWinRT). Each `Geopoint` call constructs a fresh `BasicGeoposition`. The position read checks the result outside the timer.

| API (ns/call) | PyWinRT v3 (static) | PyWinRT v4 (dynamic) | Baseline | Factory and release optimizations | With struct marshaling |
|---|---:|---:|---:|---:|---:|
| `uri.port` | 197.1 | 222.0 | 287.2 | 299.6 | 309.8 |
| `uri.host` | 241.6 | 260.4 | 340.7 | 354.9 | 367.8 |
| `uri.suspicious` | 186.9 | 209.2 | 279.1 | 298.4 | 309.7 |
| `uri.query_parsed` | 326.5 | 344.6 | 3,704.5 | 2,373.8 | 2,419.1 |
| `uri.equals(uri2)` | 3,946.0 | 3,929.0 | 4,197.1 | 4,258.8 | 4,343.0 |
| `uri.combine_uri('/sub')` | 5,122.9 | 5,229.4 | 8,296.8 | 7,336.4 | 7,443.5 |
| `Uri.create_uri(url)` | 3,938.2 | 4,560.4 | 7,260.0 | 5,663.5 | 5,783.7 |
| `PropertyValue.create_int32(42)` | 568.9 | 824.5 | 3,084.3 | 1,781.2 | 1,816.0 |
| `PropertyValue.create_double(3.14)` | 591.2 | 813.5 | 3,033.7 | 1,821.1 | 1,797.4 |
| `PropertyValue.create_string('hello')` | 724.1 | 911.3 | 3,138.9 | 1,852.5 | 1,881.5 |
| `Geopoint(BasicGeoposition(...))` | 917.4 | 1,104.2 | 5,200.0 | 3,853.3 | 3,255.4 |
| `Buffer(64)` + `length = 16` | 611.5 | 1,077.6 | 3,579.8 | 2,190.3 | 2,230.8 |

The Python binding moved `release_projected` to Rust ([#424](https://github.com/microsoft/dynwinrt/pull/424)) and fused factory lookup and dispatch in `DynWinRTFactoryMethodHandle` ([#425](https://github.com/microsoft/dynwinrt/pull/425)). From `eee1f1c7` to `b38082e1`, the three `PropertyValue` calls took **40–42% less time** and `query_parsed` took **36% less**. The latter returns an object but calls no factory. Scalar getters did not improve.

Generated Python factories now pass field tuples directly to native dispatch ([#433](https://github.com/microsoft/dynwinrt/pull/433)). `Geopoint` time fell another **15.5%**. The largest remaining gap was `query_parsed`: **7.41x** the v3 time and **7.02x** the v4 time.

| Import (ms) | PyWinRT v3 | PyWinRT v4 | Baseline | Factory and release optimizations | With struct marshaling |
|---|---:|---:|---:|---:|---:|
| Runtime | 174.97 | 181.53 | 97.13 | 96.48 | 96.06 |
| `Uri` | 176.71 | 178.61 | 125.43 | 126.28 | 123.89 |

Live imports use warm `.pyc` files and five fresh processes per probe. Each timer starts inside Python and measures only the import (`winrt.system` or `dynwinrt` for the runtime). `Uri` includes its dependencies.

### Node.js · Generated WinRT factories

Generated JS passes `BasicGeoposition` fields as an array in the native invocation ([#432](https://github.com/microsoft/dynwinrt/pull/432)). `Geopoint.create` took **42.8% less time in CommonJS** and **42.5% less in ESM**. The other factories did not show a comparable change.

| Factory (ns/call) | CJS `b38082e1` | CJS `3199b7d8` | ESM `b38082e1` | ESM `3199b7d8` |
|---|---:|---:|---:|---:|
| `Uri.createUri (no scope)` | 11,799.60 | 11,891.04 | 11,894.42 | 11,681.09 |
| `PropertyValue.createInt32` | 9,480.01 | 9,702.95 | 9,508.54 | 9,718.22 |
| `PropertyValue.createDouble` | 8,845.84 | 9,041.57 | 9,119.31 | 9,093.14 |
| `PropertyValue.createString` | 9,344.80 | 9,411.12 | 9,308.09 | 9,212.94 |
| `Geopoint.create` | 16,221.07 | 9,282.91 | 16,164.64 | 9,299.17 |
| `Buffer.create(64) + length` | 8,474.39 | 8,339.01 | 8,382.23 | 8,465.42 |

Each case warms up 500 times before the first of five 10,000-call rounds. Unlike the Python comparison, JS reuses the position and releases batches of 500 results outside the timer. The harness verifies `position` separately, so neither table measures unpacking speed.

## How to reproduce

From the repository root, follow the [release build steps](CODEGEN_BENCHMARKS.md#release-artifacts). For the December 25 tables, repeat the two Node.js `bench_generated.mjs` commands and the Python `bench_vs_pywinrt.py` comparison in separate checkouts of the indicated revisions. Install each checkout’s wheel in its own clean venv. The other commands exercise the earlier runtime benchmarks.

```powershell
$cache = if ($env:NUGET_PACKAGES) { $env:NUGET_PACKAGES } else { Join-Path $env:USERPROFILE '.nuget\packages' }
$env:DYNWINRT_WIN32_WINMD = Join-Path $cache 'microsoft.windows.sdk.win32metadata\71.0.14-preview\Windows.Win32.winmd'
cargo bench -p dynwinrt --bench core_micro
node benchmarks\js\bench_generated.mjs --module-format cjs --rounds 5 --startup-runs 5
node benchmarks\js\bench_generated.mjs --module-format esm --rounds 5 --startup-runs 5
node benchmarks\js\bench_win32.mjs
python benchmarks\py\bench_win32.py
python benchmarks\py\bench_generated.py --rounds 5 --startup-runs 5
python benchmarks\py\bench_com.py
python benchmarks\py\bench_vs_pywinrt.py dynwinrt --rounds 5
```

Append `--xaml` to the dynwinrt comparison to also run the earlier `FrameworkElement` import probe.

For PyWinRT, run the following in **two separate clean venvs**, selecting one version pair per environment. The comparison script generates Foundation, Devices.Geolocation and Storage.Streams only for dynwinrt.

```powershell
$runtime = '3.2.1'; $projection = '3.2.1'
# For v4 instead: $runtime = '4.2.1'; $projection = '4!10.0.28000.3231'
$packages = 'Foundation','Foundation.Collections','Devices.Geolocation','Storage.Streams' |
    ForEach-Object { "winrt-Windows.$_==$projection" }
python -m pip install "winrt-runtime==$runtime" $packages
python benchmarks\py\bench_vs_pywinrt.py pywinrt --rounds 5
```

---

## Archived Snapshot: Native N-API Breakdown (August 2026)

> **Archived recorded benchmark snapshot (August 2026).** Retained for
> historical reference on raw N-API vs napi-rs overhead decomposition prior to
> the December 2026 runtime optimizations.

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
