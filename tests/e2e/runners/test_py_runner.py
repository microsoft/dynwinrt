# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from collections import namedtuple
from contextlib import nullcontext
from dataclasses import dataclass
import json
import sys
from types import SimpleNamespace

import pytest

import py_runner
from py_runner import projected_values_equal
from runtime_diagnostics import watch_diagnostics


@pytest.mark.parametrize("exit_code", [0, None])
def test_successful_exit_cannot_hide_simultaneous_native_leaks(exit_code):
    counts = namedtuple("Counts", "references pending_completions")
    handles = namedtuple("Handles", "resources")
    com = counts(2, 1)
    win32 = handles(0)
    with pytest.raises(AssertionError) as error:
        with watch_diagnostics(("win32", "com"), lambda: SimpleNamespace(win32=win32, com=com)):
            win32 = handles(1)
            com = counts(4, 0)
            sys.exit(exit_code)
    assert "win32.resources: 0 -> 1 (delta +1)" in str(error.value)
    assert "com.references: 2 -> 4 (delta +2)" in str(error.value)
    assert "com.pending_completions: 1 -> 0 (delta -1)" in str(error.value)


def test_spec_failure_is_reported_even_when_teardown_fails(tmp_path, monkeypatch, capsys):
    specs = tmp_path / "specs.json"
    output = tmp_path / "results.json"
    specs.write_text(json.dumps({"specs": [{"namespace": "Example", "class": "Missing"}]}))
    (tmp_path / ".dynwinrt-generator.json").write_text(json.dumps({"layout": {"import_name": "fixture"}}))
    monkeypatch.setattr(sys, "argv", [
        "py_runner.py", "--generated", str(tmp_path), "--specs", str(specs), "--output", str(output),
    ])
    monkeypatch.setattr(sys, "path", sys.path.copy())
    snapshots = iter(SimpleNamespace(
        thread=SimpleNamespace(active_projected_scopes=depth),
        winrt=SimpleNamespace(memory_buffer_pins=0, async_pending_waits=0, delegates=0),
    ) for depth in (0, 1))
    monkeypatch.setitem(sys.modules, "dynwinrt", SimpleNamespace(
        RoApartment=nullcontext, get_runtime_diagnostics=snapshots.__next__,
    ))
    with pytest.raises(AssertionError, match=r"thread\.active_projected_scopes: 0 -> 1"):
        py_runner.main()
    assert "FAIL Example.Missing" in capsys.readouterr().out
    assert json.loads(output.read_text())["failed"] == 1


def test_winrt_teardown_ignores_gc_owned_values_but_checks_scopes():
    counts = namedtuple("Counts", "memory_buffer_pins async_pending_waits delegates values")
    winrt = counts(0, 0, 0, 2)

    def snapshot():
        return SimpleNamespace(thread=SimpleNamespace(active_projected_scopes=depth), winrt=winrt)

    depth = 0
    with watch_diagnostics("winrt", snapshot):
        winrt = winrt._replace(values=3)
    with pytest.raises(AssertionError, match=r"thread\.active_projected_scopes: 0 -> 1"):
        with watch_diagnostics("winrt", snapshot):
            depth = 1


@dataclass
class ProjectedValue:
    name: str
    value: int


def test_projected_values_equal_compares_all_shared_semantic_attributes():
    left = ProjectedValue(name='shared', value=1)
    right = ProjectedValue(name='shared', value=2)

    assert not projected_values_equal(left, right)


def test_projected_values_equal_retains_scalar_fallback():
    assert projected_values_equal('shared', 'shared')
    assert not projected_values_equal('left', 'right')
