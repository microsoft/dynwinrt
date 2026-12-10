# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Safe COM interface projection registry (`project_as`)."""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any, TypeVar, cast
from uuid import UUID
from weakref import WeakKeyDictionary

from dynwinrt import DynWinRTValue, WinGUID

_native_com: Any = _import_module("dynwinrt.dynwinrt")._com
_DynComValue: type[Any] = _native_com.DynComValue

_T = TypeVar("_T")

_PROJECTIONS: WeakKeyDictionary[type[Any], WinGUID] = WeakKeyDictionary()


def register_projection(interface_cls: type[Any], iid: WinGUID | UUID | str) -> None:
    """Register a generated Classic COM interface class with its exact IID."""
    if not isinstance(interface_cls, type):
        raise TypeError("A COM projection requires a class type and an exact IID")
    parsed_iid: WinGUID = _native_com.parse_guid_value(iid)
    try:
        already_registered = interface_cls in _PROJECTIONS
    except TypeError as exc:
        raise TypeError(
            "COM projection class must support weak references"
        ) from exc
    if already_registered:
        raise TypeError("The COM projection is already registered")
    _PROJECTIONS[interface_cls] = parsed_iid


def projection_iid(interface_cls: type[Any]) -> WinGUID:
    """Return the registered IID for a generated Classic COM interface class."""
    if not isinstance(interface_cls, type):
        raise TypeError("Expected a registered generated safe COM interface type")
    try:
        iid = _PROJECTIONS.get(interface_cls)
    except TypeError:
        iid = None
    if iid is None:
        raise TypeError("Expected a registered generated safe COM interface type")
    return iid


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
