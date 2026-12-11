# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from typing import TYPE_CHECKING as _TYPE_CHECKING

from . import dynwinrt as dynwinrt
from .dynwinrt import *
from . import values as values
from ._contract import (
    RUNTIME_ABI_VERSION as RUNTIME_ABI_VERSION,
    RUNTIME_CAPABILITIES as RUNTIME_CAPABILITIES,
    _require_runtime_contract as _require_runtime_contract,
)
from ._winappsdk import (
    WinAppSDKInitializeOptions as WinAppSDKInitializeOptions,
    init_winappsdk as init_winappsdk,
)

if _TYPE_CHECKING:
    from ._events import AsyncEventScope as AsyncEventScope

__doc__ = dynwinrt.__doc__
__all__ = [
    *dynwinrt.__all__,
    "AsyncEventScope",
    "RUNTIME_ABI_VERSION",
    "RUNTIME_CAPABILITIES",
    "WinAppSDKInitializeOptions",
]


def __getattr__(name: str) -> object:
    if name == "AsyncEventScope":
        from ._events import AsyncEventScope

        globals()["AsyncEventScope"] = AsyncEventScope
        return AsyncEventScope
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


def __dir__() -> list[str]:
    return sorted(set(globals()) | set(__all__))
