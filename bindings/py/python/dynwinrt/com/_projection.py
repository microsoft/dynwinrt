# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Safe COM interface projection registry (`project_as`)."""

from __future__ import annotations

from importlib import import_module as _import_module
import threading
from typing import Any, TypeVar, cast
from uuid import UUID
import weakref

from dynwinrt import DynWinRTValue, WinGUID

_native_com: Any = _import_module("dynwinrt.dynwinrt")._com
_DynComValue: type[Any] = _native_com.DynComValue

_T = TypeVar("_T")

_LOCK = threading.RLock()
# Keyed by id(cls) with strict `ref() is cls` checks so custom metaclass
# __eq__ / __hash__ implementations cannot spoof a registered COM type.
_PROJECTIONS: dict[int, tuple[weakref.ref[type[Any]], WinGUID]] = {}


def register_projection(interface_cls: type[Any], iid: WinGUID | UUID | str) -> None:
    """Register a generated Classic COM interface class with its exact IID."""
    if not isinstance(interface_cls, type):
        raise TypeError("A COM projection requires a class type and an exact IID")
    parsed_iid: WinGUID = _native_com.parse_guid_value(iid)
    key = id(interface_cls)

    def _cleanup(
        dead_ref: weakref.ref[type[Any]],
        entry_key: int = key,
    ) -> None:
        with _LOCK:
            entry = _PROJECTIONS.get(entry_key)
            if entry is not None and entry[0] is dead_ref:
                del _PROJECTIONS[entry_key]

    try:
        ref: weakref.ref[type[Any]] = weakref.ref(interface_cls, _cleanup)
    except TypeError as exc:
        raise TypeError(
            "COM projection class must support weak references"
        ) from exc

    with _LOCK:
        existing = _PROJECTIONS.get(key)
        if existing is not None and existing[0]() is interface_cls:
            raise TypeError("The COM projection is already registered")
        _PROJECTIONS[key] = (ref, parsed_iid)


def projection_iid(interface_cls: type[Any]) -> WinGUID:
    """Return the registered IID for a generated Classic COM interface class."""
    if not isinstance(interface_cls, type):
        raise TypeError("Expected a registered generated safe COM interface type")
    with _LOCK:
        entry = _PROJECTIONS.get(id(interface_cls))
        if entry is None or entry[0]() is not interface_cls:
            raise TypeError("Expected a registered generated safe COM interface type")
        return entry[1]


def project_as(value: object, interface_cls: type[_T]) -> _T:
    """QueryInterface a managed COM/WinRT object to a registered COM interface wrapper.

    Accepts a `DynComValue`, `DynWinRTValue`, or generated WinRT/COM wrapper
    exposing `_obj`. Raw integer pointers are rejected. The source value remains
    unchanged and the returned wrapper owns an independent `+1` reference bound
    to the current COM apartment.
    """
    iid = projection_iid(interface_cls)

    com_source: Any
    if isinstance(value, _DynComValue):
        com_source = value
        owned_temp = False
    elif isinstance(value, DynWinRTValue):
        com_source = _DynComValue.from_winrt_value(value)
        owned_temp = True
    else:
        inner = getattr(value, "_obj", None)
        if isinstance(inner, _DynComValue):
            com_source = inner
            owned_temp = False
        elif isinstance(inner, DynWinRTValue):
            com_source = _DynComValue.from_winrt_value(inner)
            owned_temp = True
        else:
            raise TypeError(
                "project_as requires a managed DynComValue, DynWinRTValue, or generated wrapper"
            )

    try:
        casted: Any = com_source.cast(iid)
    finally:
        if owned_temp:
            com_source.release()

    try:
        factory = getattr(interface_cls, "_from_com_native", None)
        if callable(factory):
            return cast(_T, factory(casted))
        wrapper = object.__new__(interface_cls)
        setattr(wrapper, "_obj", casted)
        return wrapper
    except BaseException:
        casted.release()
        raise
