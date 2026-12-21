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


__doc__ = dynwinrt.__doc__
__all__ = [
    *dynwinrt.__all__,
    "AsyncEventScope",
    "DynErrorInfo",
    "inspect_error",
    "RUNTIME_ABI_VERSION",
    "RUNTIME_CAPABILITIES",
    "WinAppSDKInitializeOptions",
    "find_winappsdk_bootstrap_dll",
]


def __dir__() -> list[str]:
    return sorted(set(globals()) | set(__all__) | {"values"})
