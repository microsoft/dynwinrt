# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Run once per isolated interpreter. Time complete WinRT calls, including release."""

import argparse
import json
import subprocess
import sys
from importlib.metadata import version
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

from bench_generated import resolve_codegen


def generate(codegen, namespaces, output):
    proc = subprocess.run(
        [*codegen, "generate", "--lang", "py", "--namespace", namespaces, "--output", output],
        capture_output=True,
    )
    if proc.returncode:
        sys.stderr.buffer.write(proc.stderr)
        proc.check_returncode()


def cold_import(statement, cwd, runs):
    code = (
        "from time import perf_counter_ns as clock; start = clock(); "
        f"{statement}; print(clock() - start)"
    )
    samples = [
        int(subprocess.check_output([sys.executable, "-c", code], cwd=cwd))
        for _ in range(runs + 1)
    ]
    return median(samples[1:]) / 1e6


def compare(args, directory):
    is_dynwinrt = args.backend == "dynwinrt"
    if is_dynwinrt:
        codegen, _ = resolve_codegen(args.codegen)
        generate(
            codegen,
            "Windows.Foundation,Windows.Devices.Geolocation,Windows.Storage.Streams",
            directory / "bench_pkg",
        )
        root = directory / "bench_pkg" / "src"
        sys.path.insert(0, str(root))
        from dynwinrt import release_projected, unbox_object
        from bench_pkg.windows.foundation import PropertyValue, Uri
        from bench_pkg.windows.devices.geolocation import BasicGeoposition, Geopoint
        from bench_pkg.windows.storage.streams import Buffer

        runtime, package = "dynwinrt", "bench_pkg"
        versions = {"dynwinrt": version("dynwinrt")}
        make_uri, make_point, make_buffer = Uri.create_uri, Geopoint.create, Buffer.create
    else:
        from winrt.windows.foundation import IPropertyValue, PropertyValue, Uri
        from winrt.windows.devices.geolocation import BasicGeoposition, Geopoint
        from winrt.windows.storage.streams import Buffer

        root = directory
        runtime, package = "winrt.system", "winrt"
        versions = {p: version(p) for p in ("winrt-runtime", "winrt-Windows.Foundation")}
        make_uri, make_point, make_buffer = Uri, Geopoint, Buffer

    url = "https://example.com:8080/path?q=1#frag"
    uri, other = make_uri(url), make_uri(url)

    def unbox(value, getter):
        if is_dynwinrt:
            return unbox_object(value)
        return getattr(value.as_(IPropertyValue), getter)()

    def point():
        return make_point(BasicGeoposition(latitude=47.643, longitude=-122.131, altitude=100.0))

    def make_and_set_buffer():
        buf = make_buffer(64)
        buf.length = 16
        return buf

    def measure(fn, check, owned=False):
        def call():
            value = fn()
            if owned and is_dynwinrt:
                release_projected(value)
            del value

        samples = []
        for _ in range(args.rounds):
            for _ in range(args.warmup):
                call()
            value = fn()
            if not check(value):
                raise AssertionError(f"Unexpected WinRT result: {value!r}")
            if owned and is_dynwinrt:
                release_projected(value)
            del value
            start = perf_counter_ns()
            for _ in range(args.iterations):
                call()
            samples.append((perf_counter_ns() - start) / args.iterations)
        return round(median(samples), 1)

    results = {
        "port": measure(lambda: uri.port, lambda x: x == 8080),
        "host": measure(lambda: uri.host, lambda x: x == "example.com"),
        "suspicious": measure(lambda: uri.suspicious, lambda x: x is False),
        "query_parsed": measure(lambda: uri.query_parsed,
                                lambda x: x.get_first_value_by_name("q") == "1", True),
        "equals": measure(lambda: uri.equals(other), lambda x: x is True),
        "combine_uri": measure(lambda: uri.combine_uri("/sub"),
                               lambda x: x.absolute_uri == "https://example.com:8080/sub", True),
        "Uri": measure(lambda: make_uri(url), lambda x: x.absolute_uri == url, True),
        "int32": measure(lambda: PropertyValue.create_int32(42),
                         lambda x: unbox(x, "get_int32") == 42, True),
        "double": measure(lambda: PropertyValue.create_double(3.14),
                          lambda x: unbox(x, "get_double") == 3.14, True),
        "string": measure(lambda: PropertyValue.create_string("hello"),
                          lambda x: unbox(x, "get_string") == "hello", True),
        "Geopoint": measure(point, lambda x: x.position.latitude == 47.643, True),
        "Buffer": measure(make_and_set_buffer, lambda x: x.length == 16, True),
    }
    if is_dynwinrt:
        release_projected(other)
        release_projected(uri)
        sys.path.remove(str(root))
    imports = {
        "runtime": cold_import(f"import {runtime}", root, args.startup_runs),
        "Uri": cold_import(f"from {package}.windows.foundation import Uri", root, args.startup_runs),
    }
    if args.xaml:
        xaml = directory / "xaml_pkg"
        generate(codegen, "Windows.UI.Xaml", xaml)
        imports["FrameworkElement"] = cold_import(
            "from xaml_pkg.windows.ui.xaml import FrameworkElement", xaml / "src", args.startup_runs
        )
    return {
        "versions": versions,
        "median_ns": results,
        "warm_pyc_import_ms": imports,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("backend", choices=["dynwinrt", "pywinrt"])
    parser.add_argument("--codegen", help="Path to dynwinrt-codegen executable (or DYNWINRT_CODEGEN)")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--iterations", type=int, default=10_000)
    parser.add_argument("--warmup", type=int, default=500)
    parser.add_argument("--startup-runs", type=int, default=5)
    parser.add_argument("--xaml", action="store_true", help="Also probe dynwinrt FrameworkElement")
    args = parser.parse_args()
    if args.xaml and args.backend != "dynwinrt":
        parser.error("--xaml requires dynwinrt")
    if min(args.rounds, args.iterations, args.startup_runs) < 1 or args.warmup < 0:
        parser.error("Counts must be positive (warmup may be zero)")
    if sys.dont_write_bytecode or sys.pycache_prefix:
        parser.error("Use the default bytecode cache for warm import probes")
    with TemporaryDirectory() as temp:
        print(json.dumps(compare(args, Path(temp)), indent=2))
