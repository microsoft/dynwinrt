# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Generated-code Python benchmark harness for dynwinrt.

Generates real WinRT Python bindings (Uri, PropertyValue, Geopoint, Buffer) into
an auto-cleaned temporary directory, verifies exact WinRT return values before
every timing loop, compares implicit MTA vs RoApartment + projected_lifetime_scope,
measures fresh-process imports after a .pyc warmup, and outputs both a clean
table and structured JSON.

Environment variables:
    DYNWINRT_CODEGEN        Explicit path to dynwinrt-codegen executable.
    DYNWINRT_WINDOWS_WINMD  Explicit path to Windows.winmd (validated fail-fast).
    DYNWINRT_TEST_PYTHON    Explicit Python interpreter to run benchmarks and
                            cold-import subprocesses under (validated fail-fast;
                            re-execs under the configured interpreter when it
                            differs from the launching interpreter).

Usage:
    python benchmarks/py/bench_generated.py [options]
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
from functools import partial
import importlib
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any, Callable


REPO_ROOT = Path(__file__).resolve().parents[2]
TEST_URL = "https://example.com:8080/path?q=1#frag"
OTHER_URL = "https://other.example.com/"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Benchmark real generated Python WinRT bindings for dynwinrt."
    )
    parser.add_argument(
        "--iterations",
        type=int,
        default=10000,
        help="Timed iterations per round (default: 10000)",
    )
    parser.add_argument(
        "--rounds",
        type=int,
        default=5,
        help="Timed rounds per benchmark (default: 5)",
    )
    parser.add_argument(
        "--warmup",
        type=int,
        default=500,
        help="Warmup iterations per benchmark (default: 500)",
    )
    parser.add_argument(
        "--startup-runs",
        type=int,
        default=3,
        help="Fresh subprocess runs after .pyc warmup (default: 3, 0 to skip)",
    )
    parser.add_argument(
        "--codegen",
        type=str,
        default=None,
        help="Path to dynwinrt-codegen executable (or DYNWINRT_CODEGEN)",
    )
    parser.add_argument(
        "--winmd",
        type=str,
        default=None,
        help="Path to Windows.winmd (or DYNWINRT_WINDOWS_WINMD)",
    )
    parser.add_argument(
        "--json",
        dest="json_path",
        type=str,
        default=None,
        help="Write structured JSON report to this path",
    )
    parser.add_argument(
        "--json-only",
        action="store_true",
        help="Print only JSON to stdout (suppress human-readable table)",
    )
    parser.add_argument(
        "--keep-generated",
        action="store_true",
        help="Keep temporary generated directory after exit",
    )
    args = parser.parse_args()
    if args.iterations < 1:
        parser.error("--iterations must be >= 1")
    if args.rounds < 1:
        parser.error("--rounds must be >= 1")
    if args.warmup < 0:
        parser.error("--warmup must be >= 0")
    if args.startup_runs < 0:
        parser.error("--startup-runs must be >= 0")
    return args


def resolve_windows_winmd(explicit_path: str | None) -> Path | None:
    if explicit_path is not None:
        source = "--winmd"
        raw = explicit_path
    elif "DYNWINRT_WINDOWS_WINMD" in os.environ:
        source = "DYNWINRT_WINDOWS_WINMD"
        raw = os.environ["DYNWINRT_WINDOWS_WINMD"]
    else:
        return None

    if not raw.strip():
        raise FileNotFoundError(f"Configured {source} is empty.")
    resolved = Path(raw).resolve()
    if not resolved.is_file():
        raise FileNotFoundError(
            f"Configured {source} does not exist or is not a file: {resolved}"
        )
    return resolved


def resolve_test_python() -> Path | None:
    if "DYNWINRT_TEST_PYTHON" not in os.environ:
        return None

    raw = os.environ["DYNWINRT_TEST_PYTHON"]
    if not raw.strip():
        raise FileNotFoundError("Configured DYNWINRT_TEST_PYTHON is empty.")

    has_sep = os.path.sep in raw or (os.path.altsep is not None and os.path.altsep in raw)
    if has_sep:
        candidate = Path(raw)
        if not candidate.is_file():
            raise FileNotFoundError(
                f"Configured DYNWINRT_TEST_PYTHON does not exist or is not a file: {candidate}"
            )
        return Path(os.path.abspath(str(candidate)))

    local_candidate = Path(raw)
    if local_candidate.is_file():
        return Path(os.path.abspath(str(local_candidate)))

    resolved_on_path = shutil.which(raw)
    if resolved_on_path is None:
        raise FileNotFoundError(
            f"Configured DYNWINRT_TEST_PYTHON does not exist or was not found on PATH: {raw}"
        )
    return Path(os.path.abspath(resolved_on_path))


def resolve_cargo_target_root() -> Path:
    configured = os.environ.get("CARGO_TARGET_DIR")
    if configured and configured.strip():
        p = Path(configured)
        return p if p.is_absolute() else (REPO_ROOT / p).resolve()
    return REPO_ROOT / "target"


def resolve_codegen(explicit_path: str | None) -> tuple[list[str], str]:
    if explicit_path is not None:
        source = "--codegen"
        raw: str | None = explicit_path
    elif "DYNWINRT_CODEGEN" in os.environ:
        source = "DYNWINRT_CODEGEN"
        raw = os.environ["DYNWINRT_CODEGEN"]
    else:
        source = ""
        raw = None

    if raw is not None:
        if not raw.strip():
            raise FileNotFoundError(f"Configured {source} is empty.")
        resolved = Path(raw).resolve()
        if not resolved.is_file():
            raise FileNotFoundError(
                f"Configured {source} executable not found: {resolved}"
            )
        return [str(resolved)], str(resolved)

    target_root = resolve_cargo_target_root()
    for rel in (
        Path("release") / "dynwinrt-codegen.exe",
        Path("debug") / "dynwinrt-codegen.exe",
    ):
        candidate = target_root / rel
        if candidate.is_file():
            return [str(candidate)], str(candidate)

    return (
        ["cargo", "run", "-p", "dynwinrt-codegen", "--release", "--quiet", "--"],
        "cargo run -p dynwinrt-codegen --release",
    )


def run_codegen(
    codegen_cmd: list[str], output_dir: Path, windows_winmd: Path | None
) -> float:
    spec_path = output_dir.parent / "bench_spec.json"
    spec = {
        "version": 1,
        "namespaces": [],
        "classes": [
            "Windows.Foundation.Uri",
            "Windows.Foundation.PropertyValue",
            "Windows.Devices.Geolocation.Geopoint",
            "Windows.Storage.Streams.Buffer",
        ],
    }
    spec_path.write_text(json.dumps(spec, indent=2), encoding="utf-8")

    cmd = [*codegen_cmd, "generate"]
    if windows_winmd is not None:
        cmd.extend(["--winmd", str(windows_winmd)])
    cmd.extend(
        [
            "--spec",
            str(spec_path),
            "--lang",
            "py",
            "--output",
            str(output_dir),
        ]
    )
    t0 = time.perf_counter_ns()
    proc = subprocess.run(
        cmd,
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        check=False,
    )
    elapsed_ms = (time.perf_counter_ns() - t0) / 1e6
    if proc.returncode != 0:
        raise RuntimeError(
            f"dynwinrt-codegen failed (exit {proc.returncode}):\n{proc.stderr or proc.stdout}"
        )
    return elapsed_ms


def benchmark(
    timer: Callable[..., int],
    rounds: int,
    name: str,
    category: str,
    iterations: int,
    warmup: int,
    *args: Any,
) -> dict[str, Any]:
    samples = [timer(iterations, warmup if i == 0 else 0, *args) for i in range(rounds)]
    total_ns = statistics.median(samples)
    ns_per_op = total_ns / iterations
    us_per_op = ns_per_op / 1000.0
    ops_per_sec = int(round(1e9 / ns_per_op)) if ns_per_op > 0 else 0
    return {
        "name": name,
        "category": category,
        "iterations": iterations,
        "rounds": rounds,
        "median_ns_per_op": round(ns_per_op, 2),
        "min_ns_per_op": round(min(samples) / iterations, 2),
        "max_ns_per_op": round(max(samples) / iterations, 2),
        "ns_per_op": round(ns_per_op, 2),
        "us_per_op": round(us_per_op, 3),
        "ops_per_sec": ops_per_sec,
        "total_ms": round(total_ns / 1e6, 3),
    }


def time_tight(iterations: int, warmup: int, fn: Callable[[], Any]) -> int:
    for _ in range(warmup):
        fn()
    t0 = time.perf_counter_ns()
    for _ in range(iterations):
        fn()
    return time.perf_counter_ns() - t0


def time_chunked(
    iterations: int,
    warmup: int,
    fn: Callable[[], Any],
    release_fn: Callable[[Any], None],
    batch_size: int = 500,
) -> int:
    warm_remaining = warmup
    while warm_remaining > 0:
        count = min(warm_remaining, batch_size)
        warm = [fn() for _ in range(count)]
        for item in warm:
            release_fn(item)
        warm_remaining -= count

    total_ns = 0
    remaining = iterations
    while remaining > 0:
        count = min(remaining, batch_size)
        batch: list[Any] = [None] * count
        t0 = time.perf_counter_ns()
        for i in range(count):
            batch[i] = fn()
        total_ns += time.perf_counter_ns() - t0
        for item in batch:
            release_fn(item)
        remaining -= count

    return total_ns


def time_scoped_chunked(
    iterations: int,
    warmup: int,
    scope_factory: Callable[[], Any],
    fn: Callable[[], Any],
    batch_size: int = 500,
) -> int:
    warm_remaining = warmup
    while warm_remaining > 0:
        count = min(warm_remaining, batch_size)
        with scope_factory():
            for _ in range(count):
                fn()
        warm_remaining -= count

    total_ns = 0
    remaining = iterations
    while remaining > 0:
        count = min(remaining, batch_size)
        with scope_factory():
            t0 = time.perf_counter_ns()
            for _ in range(count):
                fn()
            total_ns += time.perf_counter_ns() - t0
        remaining -= count

    return total_ns


def measure_cold_import(
    name: str,
    runs: int,
    snippet: str,
    python_exe: str,
    extra_pythonpath: Path | None = None,
) -> dict[str, Any]:
    env = os.environ.copy()
    env.pop("_DYNWINRT_BENCH_PY_REEXEC", None)
    if extra_pythonpath is not None:
        existing = env.get("PYTHONPATH")
        env["PYTHONPATH"] = (
            f"{extra_pythonpath}{os.pathsep}{existing}" if existing else str(extra_pythonpath)
        )

    samples_ms: list[float] = []
    extra_meta: dict[str, Any] = {}
    # Prime bytecode with the same interpreter and import path as the timed probes.
    for i in range(runs + 1):
        proc = subprocess.run(
            [python_exe, "-c", snippet],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            raise RuntimeError(
                f"Cold startup probe '{name}' failed (exit {proc.returncode}):\n"
                f"{proc.stderr or proc.stdout}"
            )
        payload = json.loads(proc.stdout.strip())
        if i == 0:
            extra_meta["pyc_state"] = "warm" if payload["pyc_cached"] else "uncached"
            continue
        samples_ms.append(round(payload["elapsed_ns"] / 1e6, 3))
        if "asyncio_loaded" in payload:
            extra_meta["asyncio_loaded"] = bool(payload["asyncio_loaded"])

    result: dict[str, Any] = {
        "name": name,
        "runs": runs,
        "median_ms": round(statistics.median(samples_ms), 3),
        "min_ms": min(samples_ms),
        "max_ms": max(samples_ms),
        "samples_ms": samples_ms,
    }
    result.update(extra_meta)
    return result


def format_duration(ns: float) -> str:
    if ns >= 1e6:
        return f"{ns / 1e6:.2f} ms"
    if ns >= 1000.0:
        return f"{ns / 1000.0:.2f} us"
    return f"{ns:.1f} ns"


def print_table(report: dict[str, Any]) -> None:
    print(
        f"\ndynwinrt Python Generated Benchmark "
        f"(Python {report['host']['python_version']}, "
        f"median of {report['config']['rounds']} rounds × {report['config']['iterations']} iters, "
        f"codegen {report['codegen_ms']:.1f} ms)\n"
    )
    rows = report["benchmarks"]
    name_w = max(len("Benchmark"), *(len(r["name"]) for r in rows))
    cat_w = max(len("Category"), *(len(r["category"]) for r in rows))

    header = (
        f"{'Benchmark':<{name_w}} | {'Category':<{cat_w}} | "
        f"{'Time/op':>11} | {'ns/op':>11} | {'ops/sec':>12}"
    )
    print(header)
    print("-" * len(header))
    for r in rows:
        print(
            f"{r['name']:<{name_w}} | {r['category']:<{cat_w}} | "
            f"{format_duration(r['ns_per_op']):>11} | {r['ns_per_op']:>11.1f} | "
            f"{r['ops_per_sec']:>12,}"
        )

    if report["startup"]:
        print("\nCold Startup (fresh Python subprocesses):")
        for s in report["startup"]:
            suffix = f", .pyc={s['pyc_state']}"
            if "asyncio_loaded" in s:
                suffix += f", asyncio_loaded={s['asyncio_loaded']}"
            print(
                f"  {s['name']:<26} median {s['median_ms']:.2f} ms  "
                f"(min {s['min_ms']:.2f} ms, max {s['max_ms']:.2f} ms, n={s['runs']}{suffix})"
            )


def main() -> None:
    args = parse_args()
    windows_winmd = resolve_windows_winmd(args.winmd)
    configured_python = resolve_test_python()
    if configured_python is not None:
        current_exe = os.path.normcase(os.path.abspath(sys.executable))
        target_exe = os.path.normcase(os.path.abspath(str(configured_python)))
        if current_exe != target_exe and os.environ.get("_DYNWINRT_BENCH_PY_REEXEC") != "1":
            child_env = os.environ.copy()
            child_env["_DYNWINRT_BENCH_PY_REEXEC"] = "1"
            proc = subprocess.run(
                [str(configured_python), str(Path(__file__).resolve()), *sys.argv[1:]],
                env=child_env,
                check=False,
            )
            sys.exit(proc.returncode)

    python_exe = str(configured_python) if configured_python is not None else sys.executable

    try:
        import dynwinrt
    except ModuleNotFoundError as exc:
        raise RuntimeError(
            "The 'dynwinrt' Python package is not installed in this interpreter "
            f"({sys.executable}). Build and install it from bindings/py with maturin first."
        ) from exc

    from dynwinrt import RoApartment, projected_lifetime_scope, release_projected, unbox_object

    codegen_cmd, codegen_label = resolve_codegen(args.codegen)
    temp_root = Path(tempfile.mkdtemp(prefix="dynwinrt_bench_py_"))
    output_dir = temp_root / "bench_pkg"

    try:
        codegen_ms = run_codegen(codegen_cmd, output_dir, windows_winmd)
        src_dir = output_dir / "src"
        sys.path.insert(0, str(src_dir))

        wf = importlib.import_module("bench_pkg.windows.foundation")
        geo_mod = importlib.import_module("bench_pkg.windows.devices.geolocation")
        streams_mod = importlib.import_module("bench_pkg.windows.storage.streams")

        Uri = wf.Uri
        PropertyValue = wf.PropertyValue
        BasicGeoposition = geo_mod.BasicGeoposition
        Geopoint = geo_mod.Geopoint
        Buffer = streams_mod.Buffer

        # --- Verify exact WinRT return values before timing ---
        uri = Uri.create_uri(TEST_URL)
        uri2 = Uri.create_uri(TEST_URL)
        uri_other = Uri.create_uri(OTHER_URL)

        try:
            assert uri.port == 8080, f"expected port 8080, got {uri.port!r}"
            assert uri.host == "example.com", f"expected host 'example.com', got {uri.host!r}"
            assert uri.suspicious is False, f"expected suspicious False, got {uri.suspicious!r}"
            assert uri.absolute_canonical_uri == TEST_URL
            assert uri.equals(uri2) is True
            assert uri.equals(uri_other) is False

            qp_check = uri.query_parsed
            try:
                assert qp_check is not None
                assert qp_check.get_first_value_by_name("q") == "1"
            finally:
                release_projected(qp_check)

            combined_check = uri.combine_uri("/sub")
            try:
                assert combined_check is not None
                assert combined_check.absolute_uri == "https://example.com:8080/sub"
            finally:
                release_projected(combined_check)

            pv_i32_check = PropertyValue.create_int32(42)
            try:
                assert unbox_object(pv_i32_check) == 42
            finally:
                release_projected(pv_i32_check)

            pv_f64_check = PropertyValue.create_double(3.14)
            try:
                assert unbox_object(pv_f64_check) == 3.14
            finally:
                release_projected(pv_f64_check)

            pv_str_check = PropertyValue.create_string("hello world")
            try:
                assert unbox_object(pv_str_check) == "hello world"
            finally:
                release_projected(pv_str_check)

            geo_pos = BasicGeoposition(latitude=47.643, longitude=-122.131, altitude=100.0)
            gp_check = Geopoint.create(geo_pos)
            try:
                pos = gp_check.position
                assert pos.latitude == 47.643
                assert pos.longitude == -122.131
                assert pos.altitude == 100.0
            finally:
                release_projected(gp_check)

            buf_check = Buffer.create(64)
            try:
                assert buf_check.capacity == 64
                assert buf_check.length == 0
                buf_check.length = 16
                assert buf_check.length == 16
            finally:
                release_projected(buf_check)

            N = args.iterations
            W = args.warmup
            bench_tight = partial(benchmark, time_tight, args.rounds)
            bench_chunked = partial(benchmark, time_chunked, args.rounds)
            bench_scoped_chunked = partial(benchmark, time_scoped_chunked, args.rounds)
            benchmarks: list[dict[str, Any]] = []

            # --- Mode 1: Implicit MTA (no RoApartment, no projected_lifetime_scope) ---
            benchmarks.append(bench_tight("uri.port (implicit MTA)", "implicit_mta", N, W, lambda: uri.port))
            benchmarks.append(bench_tight("uri.host (implicit MTA)", "implicit_mta", N, W, lambda: uri.host))
            benchmarks.append(
                bench_tight("uri.suspicious (implicit MTA)", "implicit_mta", N, W, lambda: uri.suspicious)
            )
            benchmarks.append(
                bench_chunked(
                    "uri.query_parsed (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    lambda: uri.query_parsed,
                    release_projected,
                )
            )
            benchmarks.append(
                bench_tight(
                    "uri.absolute_canonical_uri (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    lambda: uri.absolute_canonical_uri,
                )
            )
            benchmarks.append(
                bench_tight("uri.equals(uri2) (implicit MTA)", "implicit_mta", N, W, lambda: uri.equals(uri2))
            )
            benchmarks.append(
                bench_chunked(
                    "Uri.create_uri (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    lambda: Uri.create_uri(TEST_URL),
                    release_projected,
                )
            )
            benchmarks.append(
                bench_chunked(
                    "uri.combine_uri('/sub') (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    lambda: uri.combine_uri("/sub"),
                    release_projected,
                )
            )
            benchmarks.append(
                bench_chunked(
                    "PropertyValue.create_int32 (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    lambda: PropertyValue.create_int32(42),
                    release_projected,
                )
            )
            benchmarks.append(
                bench_chunked(
                    "PropertyValue.create_double (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    lambda: PropertyValue.create_double(3.14),
                    release_projected,
                )
            )
            benchmarks.append(
                bench_chunked(
                    "PropertyValue.create_string (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    lambda: PropertyValue.create_string("hello world"),
                    release_projected,
                )
            )
            benchmarks.append(
                bench_chunked(
                    "Geopoint.create (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    lambda: Geopoint.create(geo_pos),
                    release_projected,
                )
            )

            def make_and_set_buffer() -> Any:
                b = Buffer.create(64)
                b.length = 16
                return b

            benchmarks.append(
                bench_chunked(
                    "Buffer.create(64) + length (implicit MTA)",
                    "implicit_mta",
                    N,
                    W,
                    make_and_set_buffer,
                    release_projected,
                )
            )
        finally:
            release_projected(uri)
            release_projected(uri2)
            release_projected(uri_other)

        # --- Mode 2: Managed RoApartment() + projected_lifetime_scope() ---
        with RoApartment():
            with projected_lifetime_scope():
                scoped_uri = Uri.create_uri(TEST_URL)
                assert scoped_uri.port == 8080
                assert scoped_uri.host == "example.com"

                benchmarks.append(
                    bench_tight(
                        "uri.port (RoApartment + scope)",
                        "apartment_scoped",
                        N,
                        W,
                        lambda: scoped_uri.port,
                    )
                )
                benchmarks.append(
                    bench_tight(
                        "uri.host (RoApartment + scope)",
                        "apartment_scoped",
                        N,
                        W,
                        lambda: scoped_uri.host,
                    )
                )
                benchmarks.append(
                    bench_scoped_chunked(
                        "uri.query_parsed (RoApartment + scope)",
                        "apartment_scoped",
                        N,
                        W,
                        projected_lifetime_scope,
                        lambda: scoped_uri.query_parsed,
                    )
                )
                benchmarks.append(
                    bench_scoped_chunked(
                        "Uri.create_uri (RoApartment + scope)",
                        "apartment_scoped",
                        N,
                        W,
                        projected_lifetime_scope,
                        lambda: Uri.create_uri(TEST_URL),
                    )
                )

                def scope_roundtrip() -> None:
                    with projected_lifetime_scope():
                        Uri.create_uri(TEST_URL)

                benchmarks.append(
                    bench_tight(
                        "projected_lifetime_scope(Uri.create_uri)",
                        "scope_roundtrip",
                        N,
                        W,
                        scope_roundtrip,
                    )
                )

        # --- Mode 3: Cold startup subprocess timing ---
        startup: list[dict[str, Any]] = []
        if args.startup_runs > 0:
            startup.append(
                measure_cold_import(
                    "cold_import_dynwinrt",
                    args.startup_runs,
                    (
                        "import json, os, sys, time; "
                        "t0 = time.perf_counter_ns(); "
                        "import dynwinrt; "
                        "dt = time.perf_counter_ns() - t0; "
                        "print(json.dumps({'elapsed_ns': dt, 'asyncio_loaded': 'asyncio' in sys.modules, "
                        "'pyc_cached': os.path.isfile(dynwinrt.__spec__.cached or '')}))"
                    ),
                    python_exe=python_exe,
                )
            )
            startup.append(
                measure_cold_import(
                    "cold_import_uri",
                    args.startup_runs,
                    (
                        "import json, os, sys, time; "
                        "t0 = time.perf_counter_ns(); "
                        "from bench_pkg.windows.foundation import Uri; "
                        "dt = time.perf_counter_ns() - t0; "
                        "assert Uri is not None; "
                        "print(json.dumps({'elapsed_ns': dt, "
                        "'pyc_cached': os.path.isfile(sys.modules[Uri.__module__].__spec__.cached or '')}))"
                    ),
                    python_exe=python_exe,
                    extra_pythonpath=src_dir,
                )
            )

        report = {
            "schema_version": 1,
            "harness": "py_generated",
            "timestamp": datetime.now(timezone.utc).isoformat(),
            "host": {
                "python_version": platform.python_version(),
                "python_executable": sys.executable,
                "platform": platform.platform(),
                "arch": platform.machine(),
                "dynwinrt_file": getattr(dynwinrt, "__file__", None),
            },
            "config": {
                "iterations": args.iterations,
                "rounds": args.rounds,
                "warmup": args.warmup,
                "startup_runs": args.startup_runs,
                "codegen": codegen_label,
                "windows_winmd": str(windows_winmd) if windows_winmd is not None else None,
                "test_python": str(configured_python) if configured_python is not None else None,
            },
            "codegen_ms": round(codegen_ms, 2),
            "benchmarks": benchmarks,
            "startup": startup,
        }

        if args.json_path:
            out_path = Path(args.json_path).resolve()
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

        if args.json_only:
            print(json.dumps(report, indent=2))
        else:
            print_table(report)
            print("\nJSON:")
            print(json.dumps(report, indent=2))
    finally:
        if not args.keep_generated:
            shutil.rmtree(temp_root, ignore_errors=True)
        else:
            print(f"Kept generated directory: {temp_root}", file=sys.stderr)


if __name__ == "__main__":
    main()
