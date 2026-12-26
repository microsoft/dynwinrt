# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Check deterministic owner counts after a runner's outermost cleanup."""

from contextlib import contextmanager
from pathlib import Path
import runpy
import sys


@contextmanager
def watch_diagnostics(domains, snapshot):
    before = snapshot()
    if domains == "winrt":
        sections = {
            "thread": ("active_projected_scopes",),
            "winrt": ("memory_buffer_pins", "async_pending_waits", "delegates"),
        }
    else:
        if isinstance(domains, str):
            domains = (domains,)
        sections = {domain: getattr(before, domain)._fields for domain in domains}
    try:
        yield
    finally:
        _check_counts(before, snapshot(), sections)


def _check_counts(before, after, sections):
    changes = []
    for section, fields in sections.items():
        for field in fields:
            start = getattr(getattr(before, section), field)
            end = getattr(getattr(after, section), field)
            if start != end:
                changes.append(f"{section}.{field}: {start} -> {end} (delta {end - start:+d})")
    if changes:
        raise AssertionError("Runtime teardown mismatch: " + "; ".join(changes))


if __name__ == "__main__":
    from dynwinrt import get_runtime_diagnostics

    # Keep script globals alive through the check, just like a direct invocation.
    # Both domains are used by scenarios such as Win32's COM factories.
    sys.argv = sys.argv[1:]
    runner = Path(sys.argv[0]).resolve()
    sys.path[0] = str(runner.parent)
    with watch_diagnostics(("win32", "com"), get_runtime_diagnostics):
        namespace = runpy.run_path(str(runner), run_name="__main__")
