# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Strictly unsafe Classic COM ownership adoption and raw-memory primitives.

``dynwinrt.com.unsafe`` holds only operations whose safety relies on caller-
verified native invariants (such as adopting raw Win32 handle integers and
future raw-memory / ``*Unsafe`` runtime primitives). Safe generated COM
bindings and ``dynwinrt.com`` never import this package; low-level dynamic COM
ABI plumbing lives in ``dynwinrt.com.abi``.
"""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any as _Any

_native_com: _Any = _import_module("dynwinrt.dynwinrt")._com

adopt_owned_handle = _native_com.adopt_owned_handle

__all__ = [
    "adopt_owned_handle",
]
