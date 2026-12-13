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

DynComRaw = _native_com.DynComRaw
DynComRawCleanup = _native_com.DynComRawCleanup
DynComRawMemory = _native_com.DynComRawMemory
DynComRawPointer = _native_com.DynComRawPointer
DynComRawOwnedComPointer = _native_com.DynComRawOwnedComPointer
DynComRawStructLayout = _native_com.DynComRawStructLayout
DynComRawUnionLayout = _native_com.DynComRawUnionLayout

adopt_owned_handle = _native_com.adopt_owned_handle
adopt_owned_com_pointer = _native_com.adopt_owned_com_pointer
borrow_com_pointer = _native_com.borrow_com_pointer

__all__ = [
    "DynComRaw",
    "DynComRawCleanup",
    "DynComRawMemory",
    "DynComRawPointer",
    "DynComRawOwnedComPointer",
    "DynComRawStructLayout",
    "DynComRawUnionLayout",
    "adopt_owned_handle",
    "adopt_owned_com_pointer",
    "borrow_com_pointer",
]
