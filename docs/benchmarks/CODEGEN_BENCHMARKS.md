# Code generation: time and size

December 2026, revision `a2fc1742`. For call latency and import times, see [Runtime performance](BENCHMARK_ANALYSIS.md).

**Host:** Xeon Platinum 8370C, Windows 11 x64 build 26300, Rust 1.99.1. Release builds use opt-level 3, LTO and one codegen unit.

Each cell shows **wall time / files / total size** (decimal KB and MB). Each run starts a new CLI process with a fresh output directory. Counting files and deleting output are outside the timer.

## Windows SDK

Windows 10 SDK `10.0.26100.0`. Each target includes dependencies. After one warmup, we took the median of three runs, or one timed run for each XAML target.

| `Windows.*` | CJS | ESM | Python | `--no-pyi` |
|---|---:|---:|---:|---:|
| Foundation:Uri | 155 ms / 24 / 73.3 KB | 156 ms / 22 / 69.9 KB | 246 ms / 46 / 112.8 KB | 214 ms / 25 / 88.6 KB |
| Foundation | 238 ms / 70 / 275.6 KB | 228 ms / 68 / 256.0 KB | 397 ms / 138 / 325.7 KB | 291 ms / 71 / 243.4 KB |
| Globalization | 331 ms / 150 / 623.8 KB | 440 ms / 148 / 569.5 KB | 597 ms / 314 / 722.3 KB | 400 ms / 159 / 537.1 KB |
| Data.Xml.Dom | 667 ms / 360 / 1.78 MB | 671 ms / 358 / 1.62 MB | 1.27 s / 768 / 2.07 MB | 835 ms / 386 / 1.51 MB |
| Media.Ocr | 247 ms / 86 / 377.3 KB | 239 ms / 84 / 347.4 KB | 491 ms / 224 / 440.1 KB | 345 ms / 114 / 331.8 KB |
| Storage | 697 ms / 404 / 1.93 MB | 664 ms / 402 / 1.75 MB | 1.46 s / 850 / 2.08 MB | 852 ms / 427 / 1.51 MB |
| UI.Xaml | 4.76 s / 2,326 / 14.03 MB | 4.64 s / 2,324 / 12.64 MB | 9.19 s / 4,896 / 17.91 MB | 4.66 s / 2,450 / 12.91 MB |
| UI.Xaml.Controls | 14.10 s / 5,512 / 48.82 MB | 13.86 s / 5,510 / 44.83 MB | 23.98 s / 11,396 / 77.22 MB | 12.87 s / 5,700 / 56.03 MB |

## Windows App SDK

One batch per row and format, with one warmup and one timed run. **Non-UI** means all public metadata except the WinUI package, not an exclusion of every `Microsoft.UI` type.

| Batch (namespaces) | CJS | ESM | Python | `--no-pyi` |
|---|---:|---:|---:|---:|
| Non-UI (49) | 7.63 s / 3,140 / 20.08 MB | 7.07 s / 3,138 / 18.09 MB | 14.02 s / 6,570 / 23.74 MB | 6.90 s / 3,287 / 17.23 MB |
| WinUI (24) | 25.10 s / 7,796 / 76.80 MB | 22.58 s / 7,794 / 71.30 MB | 38.35 s / 15,990 / 130.26 MB | 21.54 s / 7,997 / 95.58 MB |
| Full (73) | 26.26 s / 8,978 / 83.64 MB | 25.93 s / 8,976 / 77.52 MB | 43.64 s / 18,398 / 137.54 MB | 24.29 s / 9,201 / 100.98 MB |

| Microsoft.WindowsAppSDK 1.8.260416003 | Version | Input WinMDs |
|---|---|---:|
| Foundation | 1.8.260415000 | 20 |
| InteractiveExperiences | 1.8.260415001 (`10.0.18362.0`) | 3 |
| AI | 1.8.70 | 7 |
| ML | 1.8.2192 | 1 |
| Widgets | 1.8.251231004 | 1 |
| WinUI | 1.8.260415005 | 2 |

WinUI uses the other 32 files as references. Both UI batches reference `Microsoft.Web.WebView2` 1.0.3179.45. Counts are public namespace entrypoints from the CLI receipt; file totals include transitive dependencies.

## Classic COM and flat Win32

`Microsoft.Windows.SDK.Win32Metadata` 71.0.14-preview. The CLI rejects native `--module-format esm`; these targets have no native ESM timing. Each supported format uses one warmup and three timed runs.

| Native target | CJS | Python | `--no-pyi` |
|---|---:|---:|---:|
| IStream | 270 ms / 11 / 10.3 KB | 325 ms / 21 / 53.4 KB | 306 ms / 12 / 44.4 KB |
| IShellLinkW | 301 ms / 15 / 42.8 KB | 351 ms / 33 / 112.7 KB | 330 ms / 18 / 86.3 KB |
| UI Automation | 410 ms / 36 / 403.7 KB | 706 ms / 54 / 524.3 KB | 451 ms / 29 / 447.1 KB |
| WMI | 305 ms / 19 / 48.2 KB | 338 ms / 29 / 95.6 KB | 324 ms / 16 / 75.6 KB |
| SystemInformation | 428 ms / 36 / 225.2 KB | 406 ms / 17 / 321.3 KB | 388 ms / 10 / 229.0 KB |
| WindowsAndMessaging | 555 ms / 86 / 913.1 KB | 443 ms / 17 / 1.05 MB | 436 ms / 10 / 711.9 KB |
| Gdi | 545 ms / 72 / 783.3 KB | 456 ms / 17 / 895.8 KB | 443 ms / 10 / 634.0 KB |

UI Automation selects `IUIAutomation`, `IUIAutomationElement` and `IUIAutomationCacheRequest`. WMI selects `WbemLocator`, `IWbemServices` and `WbemContext`. Each flat Win32 row selects `Apis`.

## Where the bytes go

The split compares CJS with default Python. Totals above also include package metadata, indexes and, for CJS, `.mjs` facades.

| Target | `.js` | `.d.ts` | `.py` | `.pyi` |
|---|---:|---:|---:|---:|
| Foundation:Uri | 48.6 KB | 16.7 KB | 85.0 KB | 23.1 KB |
| UI.Xaml | 9.06 MB | 3.38 MB | 12.30 MB | 4.85 MB |
| Full Windows App SDK | 48.85 MB | 27.99 MB | 95.01 MB | 39.40 MB |

For the full Windows App SDK, `--no-pyi` reduced total Python output by **26.6%** and generation time from **43.64 s to 24.29 s**.

## Output size history

| Target | Earlier release build | `a2fc1742` | Reduction |
|---|---:|---:|---:|
| `Uri` CJS | 141,001 B | 73,311 B | 48.0% |
| `Uri` Python with stubs | 156,259 B | 112,782 B | 27.8% |
| `Windows.UI.Xaml` CJS | 20,392,899 B | 14,025,764 B | 31.2% |

`Uri` was regenerated at `b810c68a`, before the support shims ([#376](https://github.com/microsoft/dynwinrt/pull/376), [#377](https://github.com/microsoft/dynwinrt/pull/377)). The XAML baseline is the recorded `38885356` build. These are net changes, not savings attributed to a single PR.

The generator also moved shared [COM helpers](https://github.com/microsoft/dynwinrt/pull/399) and [Win32 plans](https://github.com/microsoft/dynwinrt/pull/400) out of individual wrappers. Runtime binaries are counted separately below.

### December 2026 performance snapshot

`38885356` → `7064a869`, one warmup and three timed runs. XAML CJS shrank **28.7%**, while Python with stubs grew. The COM census checks contracts without emitting bindings.

| Target | Median (ms) | Speedup | Files | Output (bytes) |
|---|---:|---:|---:|---:|
| `Uri` CJS | 123.05 → 108.31 | 1.14x | 24 | 135,427 → 139,775 |
| `Uri` ESM | 113.87 → 106.74 | 1.07x | 22 | 129,381 → 133,814 |
| `Uri` Python | 219.48 → 169.21 | 1.30x | 46 | 126,936 → 148,425 |
| Foundation CJS | 205.37 → 181.58 | 1.13x | 70 | 354,254 → 346,487 |
| Foundation Python | 358.60 → 313.67 | 1.14x | 138 | 317,887 → 363,150 |
| XAML CJS | 4,729.36 → 4,635.47 | 1.02x | 2,326 | 20,392,899 → 14,547,008 |
| XAML Python | 8,235.88 → 8,475.06 | 0.97x | 4,896 | 15,987,894 → 17,932,262 |
| `IStream` CJS | 197.46 → 197.31 | 1.00x | 11 | 17,574 → 17,555 |
| COM census | 6,182.68 → 1,816.40 | 3.40x | — | — |

## Release artifacts

| Windows x64 artifact | On disk | Packed |
|---|---:|---:|
| `dynwinrt.win32-x64-msvc.node` | 8,649,216 B | `@microsoft/dynwinrt` 3,310,444 B |
| `dynwinrt.cp313-win_amd64.pyd` | 8,981,504 B | CPython 3.13 wheel 3,556,227 B |
| `dynwinrt-codegen.exe` | 21,045,760 B | — |

The npm tarball includes the x64 addon. Packed sizes include the package’s other files, not just the compressed native binary. Tools: Node.js 26.15.1, npm 11.21.3 and maturin 1.16.0.

Build from the repository root with Node.js, npm, and an active CPython 3.13 x64 venv with maturin. Use a clean wheel directory.

```powershell
cargo build -p dynwinrt-codegen --release
Push-Location bindings\js
npm ci
npm run build
(npm pack --dry-run --json | ConvertFrom-Json).size
Pop-Location
Push-Location bindings\py
maturin build --release
Pop-Location
$wheel = Get-Item target\wheels\*.whl
python -m pip install $wheel.FullName
Get-Item target\release\dynwinrt-codegen.exe, bindings\js\dist\*.node, $wheel.FullName,
    "$env:VIRTUAL_ENV\Lib\site-packages\dynwinrt\*.pyd" | Select-Object Name, Length
```

## Generation time milestones

These are recorded PR measurements against each change’s own baseline, not cumulative speedups.

| Change | Workload | Before → after | Speedup |
|---|---|---:|---:|
| [#276](https://github.com/microsoft/dynwinrt/pull/276) Shared `MetadataSession`, O(1) XML lookup, parallel rendering | WinUI 2.3.0 dry run, JS / Python | 31.27 → 1.46 s / 29.61 → 1.19 s | 21.4x / 24.9x |
| [#276](https://github.com/microsoft/dynwinrt/pull/276) Full write | WinUI 2.3.0, Python | 211.83 → 22.73 s | 9.3x |
| [#284](https://github.com/microsoft/dynwinrt/pull/284) Delta `OutputTransaction` | 28 sequential JS namespaces | 237.49 → 27.83 s | 8.53x |
| [#284](https://github.com/microsoft/dynwinrt/pull/284) Batch `--namespace` / `--spec` | Same 28 namespaces, one process | 237.49 → 4.67 / 4.91 s | 50.83x / 48.39x |
| [#309](https://github.com/microsoft/dynwinrt/pull/309) P8 lazy Win32 SHA-256 and XML docs | JS `IStream` | 259.1 → 160.0 ms | 1.62x |
| [#309](https://github.com/microsoft/dynwinrt/pull/309) P8 | Win32 COM census | 6,491.8 → 4,195.9 ms | 1.55x |

## How to reproduce

Run in PowerShell 7.3+ from the repository root with the SDK installed and the packages above restored. Set `$cache` to your NuGet package directory.

```powershell
$cache = if ($env:NUGET_PACKAGES) { $env:NUGET_PACKAGES } else { Join-Path $env:USERPROFILE '.nuget\packages' }
.\benchmarks\codegen\bench_codegen.ps1 -Targets namespaces,win32 -NuGetRoot $cache -Runs 3 -XamlRuns 1 -Warmup 1 -JsonPath "$env:TEMP\windows.json"
.\benchmarks\codegen\bench_codegen.ps1 -Targets winappsdk -NuGetRoot $cache -Runs 1 -Warmup 1 -JsonPath "$env:TEMP\appsdk.json"
```

Use `-MatrixTarget 'Foundation:Uri'` with `-Targets namespaces` for a quick run. JSON includes samples, file counts, `total_bytes`, `bytes_by_extension` and `namespace_count`.

Use `-Targets all` for the workloads in the December 2026 performance snapshot. For the pre-shim `Uri` totals, run this with each release executable (`b810c68a` and `a2fc1742`). Keep the leaf name `generated` because Python embeds the package name.

```powershell
$exe = '.\target\release\dynwinrt-codegen.exe'
foreach ($lang in 'js','py') {
    $dir = [IO.Directory]::CreateTempSubdirectory()
    try {
        & $exe generate --namespace Windows.Foundation --class-name Uri --lang $lang --output "$dir\generated"
        if ($LASTEXITCODE) { throw 'Generation failed' }
        Get-ChildItem "$dir\generated" -File -Recurse -Force | Measure-Object Length -Sum
    } finally { Remove-Item -LiteralPath $dir.FullName -Recurse -Force }
}
```
