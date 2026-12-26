# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from collections import namedtuple
from dataclasses import dataclass
from types import SimpleNamespace

import pytest

from py_runner import projected_values_equal
from runtime_diagnostics import watch_diagnostics


def test_teardown_reports_all_changed_counters_relative_to_the_baseline():
    counts = namedtuple("Counts", "references pending_completions")
    com = counts(2, 1)
    with pytest.raises(AssertionError) as error:
        with watch_diagnostics("com", lambda: SimpleNamespace(com=com)):
            com = counts(4, 0)
    assert "com.references: 2 -> 4 (delta +2)" in str(error.value)
    assert "com.pending_completions: 1 -> 0 (delta -1)" in str(error.value)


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
