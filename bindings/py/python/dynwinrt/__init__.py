# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import typing as _typing

from . import dynwinrt as dynwinrt
from .dynwinrt import *
from ._contract import (
    RUNTIME_ABI_VERSION as RUNTIME_ABI_VERSION,
    RUNTIME_CAPABILITIES as RUNTIME_CAPABILITIES,
    _require_runtime_contract as _require_runtime_contract,
)
from ._winappsdk import (
    WinAppSDKInitializeOptions as WinAppSDKInitializeOptions,
    find_winappsdk_bootstrap_dll as find_winappsdk_bootstrap_dll,
    init_winappsdk as init_winappsdk,
)

if _typing.TYPE_CHECKING:
    from . import values as values
    from ._events import AsyncEventScope as AsyncEventScope
else:

    def __getattr__(name: str) -> object:
        if name == "values":
            from importlib import import_module

            return import_module(".values", __name__)
        if name == "AsyncEventScope":
            from ._events import AsyncEventScope

            globals()["AsyncEventScope"] = AsyncEventScope
            return AsyncEventScope
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


class DynErrorInfo(_typing.NamedTuple):
    """Immutable, language-independent diagnostics for a failed operation."""

    code: str
    surface: _typing.Literal["winrt", "com", "win32", "unknown"]
    hresult: int | None
    hresult_hex: str | None
    win32_error: int | None
    stage: str | None
    remediation: str | None
    retryable: bool


def inspect_error(exc: BaseException) -> DynErrorInfo:
    """Classify a native or Python exception without interpreting its message."""
    return DynErrorInfo(*dynwinrt._inspect_error(exc))


class _ThreadDiagnostics(_typing.NamedTuple):
    managed_apartment_depth: int
    active_projected_scopes: int
    apartment_tracked_objects: int
    cached_activation_factories: int


class _WinRTDiagnostics(_typing.NamedTuple):
    values: int
    arrays: int
    structs: int
    delegates: int
    async_operations: int
    async_pending_waits: int
    memory_buffer_pins: int
    event_tokens: int


class _ComDiagnostics(_typing.NamedTuple):
    values: int
    references: int
    variants: int
    safe_arrays: int
    allocations: int
    sinks: int
    pending_completions: int


class _Win32Diagnostics(_typing.NamedTuple):
    resources: int
    pending_io: int
    message_windows: int
    callbacks: int
    allocations: int


class RuntimeDiagnostics(_typing.NamedTuple):
    """Immutable current-thread state and runtime-wide live owner counts."""

    thread: _ThreadDiagnostics
    winrt: _WinRTDiagnostics
    com: _ComDiagnostics
    win32: _Win32Diagnostics


def get_runtime_diagnostics() -> RuntimeDiagnostics:
    """Read independent counters without initializing an apartment or draining owners."""
    thread, winrt, com, win32 = dynwinrt._get_runtime_diagnostics()
    return RuntimeDiagnostics(
        _ThreadDiagnostics(*thread),
        _WinRTDiagnostics(*winrt),
        _ComDiagnostics(*com),
        _Win32Diagnostics(*win32),
    )


__doc__ = dynwinrt.__doc__
__all__ = [
    *dynwinrt.__all__,
    "AsyncEventScope",
    "DynErrorInfo",
    "inspect_error",
    "RuntimeDiagnostics",
    "get_runtime_diagnostics",
    "RUNTIME_ABI_VERSION",
    "RUNTIME_CAPABILITIES",
    "WinAppSDKInitializeOptions",
    "find_winappsdk_bootstrap_dll",
]


def __dir__() -> list[str]:
    return sorted(set(globals()) | set(__all__) | {"values"})
