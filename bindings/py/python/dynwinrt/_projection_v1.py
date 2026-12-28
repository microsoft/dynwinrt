# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Private support for generated WinRT packages. Bind once in each _runtime module."""

from __future__ import annotations

import inspect as _implementation_inspect
import sys
import warnings as _warnings
from contextvars import ContextVar
from enum import Enum as _Enum, IntEnum
from functools import lru_cache, wraps as _functools_wraps
from importlib import import_module
from math import isfinite as _math_isfinite
from threading import Lock as _threading_lock
from threading import Lock as _ImplementationLock
from types import ModuleType
from collections.abc import (
    Callable as Callable,
    Collection,
    Iterable as Iterable,
    Iterator as Iterator,
    Mapping as Mapping,
    MutableMapping as MutableMapping,
    MutableSequence as MutableSequence,
    Sequence as Sequence,
)
from datetime import datetime as datetime, timedelta as timedelta
from typing import (
    Any,
    TYPE_CHECKING as TYPE_CHECKING,
    Protocol,
    Self as Self,
    SupportsIndex,
    SupportsInt,
    TypeGuard,
    TypeVar as TypeVar,
    cast,
    overload as overload,
)
from uuid import UUID as UUID
from weakref import ref
import dynwinrt as _dynwinrt_pkg
from dynwinrt import (
    DynWinRTType as DynWinRTType,
    DynWinRTMethodSig as DynWinRTMethodSig,
    DynWinRTMethodHandle,
    DynWinRTValue as DynWinRTValue,
    DynWinRTArray as DynWinRTArray,
    DynWinRTStruct as DynWinRTStruct,
    DynWinRtDelegate as DynWinRtDelegate,
    DynWinRTDelegateMethod,
    DynWinRTOverrideInterface as DynWinRTOverrideInterface,
    WinGUID as WinGUID,
    DynWinRTInterfacePlan as DynWinRTInterfacePlan,
    DynWinRTImplementationMethod as DynWinRTImplementationMethod,
    DynWinRTImplementation,
    DynWinRTImplementationDescriptor,
    DynWinRTImplementationHandle,
)

_property = property
_weakref_ref = ref

if TYPE_CHECKING:
    from dynwinrt import DynWinRTFactoryMethodHandle

    if sys.version_info >= (3, 13):
        from warnings import deprecated
    else:
        from typing_extensions import deprecated
    _dynwinrt_deprecated = deprecated
elif sys.version_info >= (3, 13):
    from warnings import deprecated as _dynwinrt_deprecated
else:

    class _dynwinrt_deprecated:
        def __init__(
            self,
            message: str,
            /,
            *,
            category: type[Warning] | None = DeprecationWarning,
            stacklevel: int = 1,
        ) -> None:
            if not isinstance(message, str):
                raise TypeError(
                    f"Expected an object of type str for 'message', not {type(message).__name__!r}"
                )
            self.message = message
            self.category = category
            self.stacklevel = stacklevel

        def __call__(self, arg: Callable[..., object], /) -> Callable[..., object]:
            msg = self.message
            category = self.category
            stacklevel = self.stacklevel
            if category is None:
                arg.__deprecated__ = msg
                return arg
            if isinstance(arg, type):
                original_new = arg.__new__

                @_functools_wraps(original_new)
                def __new__(
                    cls: type[object], /, *args: object, **kwargs: object
                ) -> object:
                    if cls is arg:
                        _warnings.warn(
                            msg, category=category, stacklevel=stacklevel + 1
                        )
                    if original_new is not object.__new__:
                        return original_new(cls, *args, **kwargs)
                    if cls.__init__ is object.__init__ and (args or kwargs):
                        raise TypeError(f"{cls.__name__}() takes no arguments")
                    return original_new(cls)

                arg.__new__ = staticmethod(__new__)
                if "__init_subclass__" in arg.__dict__:
                    original_init_subclass = arg.__init_subclass__
                    if hasattr(original_init_subclass, "__func__"):
                        original_init_subclass = original_init_subclass.__func__

                    @_functools_wraps(original_init_subclass)
                    def __init_subclass__(*args: object, **kwargs: object) -> None:
                        _warnings.warn(
                            msg, category=category, stacklevel=stacklevel + 1
                        )
                        return original_init_subclass(*args, **kwargs)
                else:

                    def __init_subclass__(
                        cls: type[object], *args: object, **kwargs: object
                    ) -> None:
                        _warnings.warn(
                            msg, category=category, stacklevel=stacklevel + 1
                        )
                        return super(arg, cls).__init_subclass__(*args, **kwargs)

                arg.__init_subclass__ = classmethod(__init_subclass__)
                arg.__deprecated__ = __new__.__deprecated__ = msg
                __init_subclass__.__deprecated__ = msg
                return arg
            if callable(arg):

                @_functools_wraps(arg)
                def wrapper(*args: object, **kwargs: object) -> object:
                    _warnings.warn(msg, category=category, stacklevel=stacklevel + 1)
                    return arg(*args, **kwargs)

                arg.__deprecated__ = wrapper.__deprecated__ = msg
                return wrapper
            raise TypeError(
                "@deprecated decorator with non-None category must be applied to "
                f"a class or callable, not {arg!r}"
            )


_dynwinrt_runtime_to_winrt_object: Callable[[object], DynWinRTValue] = getattr(
    _dynwinrt_pkg, "to_winrt_object"
)
_dynwinrt_unbox_object = _dynwinrt_pkg.unbox_object
_native = import_module("dynwinrt.dynwinrt")

_T = TypeVar("_T")
_Callback = Callable[..., object]
_Outputs = list[DynWinRTValue]
_Invoke = Callable[[_Callback, _Outputs, str], _Outputs]
_MethodSpec = tuple[int, str, str, int, Callable[[], DynWinRTMethodSig], _Invoke]
_Spec = tuple[str, str, Sequence[_MethodSpec], Callable[[], Sequence[WinGUID]], bool]
_OverrideSpec = tuple[str, str, Sequence[_MethodSpec], bool]
_PlanBox = list[DynWinRTInterfacePlan | None]
_Table = dict[str, tuple[str, str]]
_Unsubscribe = Callable[[], None]
_Project = Callable[..., Sequence[object]]


class _Wrapper(Protocol):
    _dynwinrt_full_name: str

    def _from_native(self, obj: DynWinRTValue) -> object: ...


class _CreateHandle(Protocol):
    def __call__(
        self,
        interface: type[_T],
        handlers: object,
        additional: tuple[DynWinRTImplementationDescriptor, ...],
        interfaces: Sequence[tuple[type[object], object]],
    ) -> DynWinRTImplementationHandle[_T]: ...


_create_handle: _CreateHandle = getattr(DynWinRTImplementationHandle, "_create")


class _Delegate(Protocol):
    _obj: DynWinRTValue

    def __call__(self, *args: object) -> object: ...


class _FromNative(Protocol):
    def __call__(
        self,
        wrapper_type: type[_T],
        native: DynWinRTValue,
        initializer_name: str,
        *,
        release_redundant: bool = True,
    ) -> _T: ...


class _Exact(Protocol):
    def __call__(
        self,
        cls: type[_T],
        obj: DynWinRTValue,
        /,
        *,
        closable: bool = False,
        full_name: str | None = None,
        collection_iid: WinGUID | None = None,
    ) -> _T: ...


class _Track(Protocol):
    def __call__(self, value: _T, type_name: str | None = None) -> _T: ...


_T_co = TypeVar("_T_co", covariant=True)


class _Projector(Protocol[_T_co]):
    def from_value(self, obj: DynWinRTValue) -> _T_co: ...


_Wrap = Callable[..., DynWinRTValue]
_Map = Callable[[object, _Wrap, _Wrap, DynWinRTType, DynWinRTType], DynWinRTValue]
_Vector = Callable[[object, _Wrap, DynWinRTType], DynWinRTValue]


class _Array(Protocol):
    def __call__(
        self,
        value: object,
        wrap: _Wrap,
        element_type: DynWinRTType,
        bytes_like: bool = False,
    ) -> DynWinRTValue: ...


class _WrapCallback(Protocol):
    def __call__(self, callback: Callable[..., _T]) -> Callable[..., _T]: ...


_dynwinrt_array: _Array = _native._dynwinrt_array
_dynwinrt_bind_overload: Callable[
    [Sequence[str], tuple[object, ...], Mapping[str, object]], tuple[object, ...] | None
] = _native._dynwinrt_bind_overload
_dynwinrt_datetime_to_ticks: Callable[[datetime], int] = (
    _native._dynwinrt_datetime_to_ticks
)
_dynwinrt_guid: Callable[[WinGUID | UUID], WinGUID] = _native._dynwinrt_guid
_dynwinrt_map: _Map = _native._dynwinrt_map
_dynwinrt_map_view: Callable[
    [object, _Wrap, _Wrap, DynWinRTType, DynWinRTType, WinGUID], DynWinRTValue
] = _native._dynwinrt_map_view
_dynwinrt_new_map: _Map = _native._dynwinrt_new_map
_dynwinrt_new_vector: _Vector = _native._dynwinrt_new_vector
_dynwinrt_ticks_to_datetime: Callable[[int], datetime] = (
    _native._dynwinrt_ticks_to_datetime
)
_dynwinrt_ticks_to_timedelta: Callable[[int], timedelta] = (
    _native._dynwinrt_ticks_to_timedelta
)
_dynwinrt_timedelta_to_ticks: Callable[[timedelta], int] = (
    _native._dynwinrt_timedelta_to_ticks
)
_dynwinrt_cache_projected: Callable[[object], object] = (
    _native._dynwinrt_cache_projected
)
_dynwinrt_projected_from_native: _FromNative = _native._dynwinrt_projected_from_native
_dynwinrt_track_projected: _Track = _native._dynwinrt_track_projected
_dynwinrt_uuid: Callable[[WinGUID], UUID] = _native._dynwinrt_uuid
_dynwinrt_vector: _Vector = _native._dynwinrt_vector
_dynwinrt_vector_view: Callable[
    [object, _Wrap, DynWinRTType, WinGUID], DynWinRTValue
] = _native._dynwinrt_vector_view
_dynwinrt_wrap_delegate_callback: _WrapCallback = (
    _native._dynwinrt_wrap_delegate_callback
)
_active_projected_lifetime_scope: ContextVar[object] = (
    _native._active_projected_lifetime_scope
)
_dynwinrt_projected_from_native_exact: _Exact | None = getattr(
    _native,
    "_dynwinrt_projected_from_native_exact",
    None,
)


def _dynwinrt_exact_wrap_fallback(
    cls: type[_T],
    obj: DynWinRTValue,
    *,
    closable: bool = False,
    full_name: str | None = None,
) -> _T:
    return cast(_T, getattr(cls, "_from_native_exact")(obj))


_dynwinrt_exact_wrap = (
    _dynwinrt_projected_from_native_exact
    if _dynwinrt_projected_from_native_exact is not None
    else _dynwinrt_exact_wrap_fallback
)


class _Factory(Protocol):
    def __call__(self, class_name: str, iid: WinGUID) -> DynWinRTValue: ...


_factory_impl: _Factory | None = getattr(
    DynWinRTValue, "_cached_activation_factory", None
)
if _factory_impl is None:

    def _dynwinrt_cached_factory(class_name: str, iid: WinGUID) -> DynWinRTValue:
        _base = DynWinRTValue.activation_factory(class_name)
        try:
            return _base.cast(iid)
        finally:
            _base.release()


else:
    _dynwinrt_cached_factory = _factory_impl

_FULL_METHOD_HANDLE_TYPE: type[DynWinRTMethodHandle] | None = None
_FB_GET = {
    "get_string": "to_string",
    "get_i32": "to_number",
    "get_u32": "to_u32",
    "get_i64": "to_i64",
    "get_u64": "to_u64",
    "get_f32": "to_f64",
    "get_f64": "to_f64",
    "get_bool": "to_bool",
    "get_obj": None,
}
_FB_ON_IID = (
    "get_string_on_iid",
    "get_i32_on_iid",
    "get_u32_on_iid",
    "get_bool_on_iid",
    "get_f64_on_iid",
    "get_obj_on_iid",
)
_FB_SET = {
    "set_hstring": "from_hstring",
    "set_bool": "from_bool",
    "set_i32": "from_i32",
    "set_u32": "from_u32",
    "set_i64": "from_i64",
    "set_u64": "from_u64",
    "set_f32": "from_f32",
    "set_f64": "from_f64",
    "set_obj": None,
}
_FB_INV = {
    "invoke_hstring": ("from_hstring", None),
    "invoke_hstring_to_str": ("from_hstring", "to_string"),
    "invoke_i32": ("from_i32", None),
    "invoke_u32": ("from_u32", None),
    "invoke_f64": ("from_f64", None),
    "invoke_bool": ("from_bool", None),
    "invoke_obj": (None, None),
    "invoke_obj_to_bool": (None, "to_bool"),
}
_REQUIRED_METHOD_HANDLE_ATTRS = (
    *_FB_GET,
    *_FB_ON_IID,
    *_FB_SET,
    *_FB_INV,
    "invoke_2_hstring",
)


def _dynwinrt_string(value: DynWinRTValue) -> str:
    # Older runtimes only expose the lossy diagnostic conversion.
    return cast(str, getattr(value, "_to_string_exact", value.to_string)())


def _dynwinrt_release_fallback(value: object) -> None:
    rel = getattr(value, "release", None)
    if callable(rel):
        try:
            rel()
        except Exception:
            pass


class _DynWinRTMethodHandleFallback:
    __slots__ = ("_m",)

    def __init__(self, method: DynWinRTMethodHandle) -> None:
        self._m = method

    def __getattr__(self, name: str) -> _Callback:
        fn = getattr(self._m, name, None)
        if callable(fn):
            return cast(_Callback, fn)
        if name in _FB_GET:
            conv = _FB_GET[name]

            def _get(
                obj: DynWinRTValue,
                _m: DynWinRTMethodHandle = self._m,
                _c: str | None = conv,
            ) -> object:
                r = _m.invoke(obj, [])
                if _c is None:
                    return r
                try:
                    return (
                        _dynwinrt_string(r) if _c == "to_string" else getattr(r, _c)()
                    )
                finally:
                    _dynwinrt_release_fallback(r)

            return _get
        if name in _FB_ON_IID:
            base = getattr(self, name[:-7])

            def _on_iid(
                obj: DynWinRTValue, iid: WinGUID, _b: _Callback = base
            ) -> object:
                qi = obj.cast(iid)
                try:
                    return _b(qi)
                finally:
                    _dynwinrt_release_fallback(qi)

            return _on_iid
        if name in _FB_SET:
            wrap = _FB_SET[name]

            def _set(
                obj: DynWinRTValue,
                value: object,
                _m: DynWinRTMethodHandle = self._m,
                _w: str | None = wrap,
            ) -> None:
                v = value if _w is None else getattr(DynWinRTValue, _w)(value)
                try:
                    _m.invoke(obj, [cast(DynWinRTValue, v)])
                finally:
                    if _w is not None:
                        _dynwinrt_release_fallback(v)

            return _set
        if name in _FB_INV:
            wrap, conv = _FB_INV[name]

            def _inv(
                obj: DynWinRTValue,
                arg: object,
                _m: DynWinRTMethodHandle = self._m,
                _w: str | None = wrap,
                _c: str | None = conv,
            ) -> object:
                v = arg if _w is None else getattr(DynWinRTValue, _w)(arg)
                try:
                    r = _m.invoke(obj, [cast(DynWinRTValue, v)])
                finally:
                    if _w is not None:
                        _dynwinrt_release_fallback(v)
                if _c is None:
                    return r
                try:
                    return (
                        _dynwinrt_string(r) if _c == "to_string" else getattr(r, _c)()
                    )
                finally:
                    _dynwinrt_release_fallback(r)

            return _inv
        if name == "invoke_2_hstring":

            def _inv2(
                obj: DynWinRTValue,
                arg1: str,
                arg2: str,
                _m: DynWinRTMethodHandle = self._m,
            ) -> DynWinRTValue:
                v1 = DynWinRTValue.from_hstring(arg1)
                v2 = None
                try:
                    v2 = DynWinRTValue.from_hstring(arg2)
                    return _m.invoke(obj, [v1, v2])
                finally:
                    if v2 is not None:
                        _dynwinrt_release_fallback(v2)
                    _dynwinrt_release_fallback(v1)

            return _inv2
        raise AttributeError(name)


_Handle = DynWinRTMethodHandle | _DynWinRTMethodHandleFallback
_Slots = list[_Handle | None] | dict[int, _Handle]
_GetSlot = Callable[[int], _Handle]


def _dynwinrt_bind_method(method: DynWinRTMethodHandle) -> _Handle:
    global _FULL_METHOD_HANDLE_TYPE
    mt = type(method)
    if mt is _FULL_METHOD_HANDLE_TYPE:
        return method
    if all(callable(getattr(method, _a, None)) for _a in _REQUIRED_METHOD_HANDLE_ATTRS):
        _FULL_METHOD_HANDLE_TYPE = mt
        return method
    return _DynWinRTMethodHandleFallback(method)


def _dynwinrt_make_factory_slot_getter(
    slots: list[DynWinRTFactoryMethodHandle | None] | dict[int, DynWinRTFactoryMethodHandle],
    getter: Callable[[], DynWinRTType],
    class_name: str,
    iid: WinGUID,
) -> Callable[[int], DynWinRTFactoryMethodHandle]:
    def get_slot(slot: int) -> DynWinRTFactoryMethodHandle:
        handle = slots[slot] if isinstance(slots, list) else slots.get(slot)
        if handle is None:
            handle = getter().method(slot).bind_factory(class_name, iid)
            slots[slot] = handle
        return handle

    return get_slot


def _dynwinrt_make_slot_getter(
    slots: _Slots, getter: Callable[[], DynWinRTType]
) -> _GetSlot:
    if isinstance(slots, list):

        def _m(slot: int) -> _Handle:
            _h = slots[slot]
            if _h is None:
                _h = _dynwinrt_bind_method(getter().method(slot))
                slots[slot] = _h
            return _h

        return _m

    def _m_dict(slot: int) -> _Handle:
        _h = slots.get(slot)
        if _h is None:
            _h = _dynwinrt_bind_method(getter().method(slot))
            slots[slot] = _h
        return _h

    return _m_dict


_dynwinrt_sys = sys


class _dynwinrt_lazy_reg:
    __slots__ = ("_getter",)

    def __init__(self, getter: Callable[[], DynWinRTType]) -> None:
        self._getter = getter

    def __get__(
        self, instance: object, owner: type[object] | None = None
    ) -> DynWinRTType:
        return self._getter()


_IID_IActivationFactory = WinGUID.parse("00000035-0000-0000-c000-000000000046")
_IActivationFactory: DynWinRTType | None = None
_IActivationFactory_slot6: _Handle | None = None
_IActivationFactory_lock = _threading_lock()


def _dynwinrt_activation_factory() -> DynWinRTType:
    global _IActivationFactory
    cached = _IActivationFactory
    if cached is None:
        with _IActivationFactory_lock:
            cached = _IActivationFactory
            if cached is None:
                cached = DynWinRTType.register_interface(
                    "IActivationFactory",
                    _IID_IActivationFactory,
                ).add_method(
                    "ActivateInstance",
                    DynWinRTMethodSig().add_out(DynWinRTType.object()),
                )
                _IActivationFactory = cached
    return cached


def _dynwinrt_activate_instance(class_name: str) -> DynWinRTValue:
    global _IActivationFactory_slot6
    _m = _IActivationFactory_slot6
    if _m is None:
        _m = _dynwinrt_bind_method(_dynwinrt_activation_factory().method(6))
        _IActivationFactory_slot6 = _m
    _factory = _dynwinrt_cached_factory(class_name, _IID_IActivationFactory)
    try:
        return cast(DynWinRTMethodHandle, _m).get_obj(_factory)
    finally:
        _factory.release()


def _dynwinrt_ctor_error(
    name: str, expected: str, args: tuple[object, ...], kwargs: Mapping[str, object]
) -> TypeError:
    _type_name = type.__dict__["__name__"].__get__
    _received = ", ".join(
        [_type_name(type(arg)) for arg in args]
        + ["=".join((key, _type_name(type(value)))) for key, value in kwargs.items()]
    )
    return TypeError(
        f"No matching constructor for {name}({_received}). Expected one of: {expected}"
    )


def _dynwinrt_box_reference(
    value: object, value_type: DynWinRTType, wrap: Callable[..., DynWinRTValue]
) -> DynWinRTValue:
    raw = getattr(value, "_obj", value)
    if isinstance(raw, DynWinRTValue):
        return raw
    if raw is None:
        return DynWinRTValue.null_value()
    return DynWinRTValue.box_reference(wrap(raw), value_type)


def _dynwinrt_unbox_reference(value: object) -> object:
    raw = getattr(value, "_obj", None)
    if isinstance(raw, DynWinRTValue):
        # A released wrapper is not a null reference: reading its value raises.
        # Runtimes without is_released() keep treating it as None.
        is_released = getattr(raw, "is_released", None)
        if raw.is_null() and not (is_released is not None and is_released()):
            return None
        return getattr(value, "value")
    return value


def _dynwinrt_struct_replace(
    instance: _T, fields: Sequence[str], changes: Mapping[str, object]
) -> _T:
    for name in changes:
        if name not in fields:
            raise TypeError(
                f"{type(instance).__name__}.__replace__() got an unexpected keyword argument {name!r}"
            )
    return cast(Callable[..., _T], type(instance))(
        *(
            changes[name] if name in changes else getattr(instance, name)
            for name in fields
        )
    )


def _dynwinrt_collection_item(
    value: _T | None, wrap: Callable[[_T], object], allow_none: bool, role: str
) -> DynWinRTValue:
    if value is None:
        if allow_none:
            return DynWinRTValue.null_value()
        raise TypeError(f"{role} cannot be None")
    # Generated wrappers unwrap projected inputs with getattr(item, "_obj", item).
    return cast(DynWinRTValue, wrap(value))


def _dynwinrt_create_delegate(
    iid: WinGUID, parameter_types: Sequence[DynWinRTType], callback: _Callback
) -> DynWinRtDelegate:
    return DynWinRtDelegate.create(
        iid,
        parameter_types,
        _dynwinrt_wrap_delegate_callback(callback),
    )


def _is_callback(value: object) -> TypeGuard[_Callback]:
    return callable(value)


def _dynwinrt_check_delegate_callable(
    callback: object, *, needs_signature: bool = False, require_sync: bool = False
) -> None:
    if needs_signature and not callable(
        getattr(DynWinRtDelegate, "create_with_signature", None)
    ):
        raise RuntimeError(
            "This delegate requires DynWinRtDelegate.create_with_signature; install a matching dynwinrt runtime."
        )
    if not _is_callback(callback):
        raise TypeError("WinRT delegate callback must be callable")
    if require_sync and _implementation_async_callable(callback):
        raise TypeError(
            "WinRT delegate callbacks with outputs must be synchronous callables"
        )


def _dynwinrt_delegate_create(
    callback: object,
    iid: WinGUID,
    build_owner: Callable[[_Callback], DynWinRtDelegate],
    *,
    needs_signature: bool = False,
    require_sync: bool = False,
) -> DynWinRTValue:
    if isinstance(callback, DynWinRtDelegate):
        value = callback.to_value()
        try:
            return value.cast(iid)
        finally:
            value.release()
    raw = getattr(callback, "_obj", callback)
    if isinstance(raw, DynWinRTValue):
        if raw.is_released():
            raise RuntimeError("WinRT delegate value has been released")
        if raw.is_null():
            return DynWinRTValue.null_value()
        return raw.cast(iid)
    _dynwinrt_check_delegate_callable(
        callback, needs_signature=needs_signature, require_sync=require_sync
    )
    owner = build_owner(cast(_Callback, callback))
    try:
        return owner.to_value()
    finally:
        owner.release()


def _dynwinrt_delegate_create_with_signature(
    callback: object,
    iid: WinGUID,
    signature: DynWinRTMethodSig,
    project_inputs: _Project,
    project_outputs: Callable[[tuple[DynWinRTValue, ...], object], _Outputs],
    label: str,
    *,
    needs_signature: bool = False,
) -> DynWinRTValue:
    def build_owner(fn: _Callback) -> DynWinRtDelegate:
        def dispatch(*args: DynWinRTValue) -> _Outputs:
            token = _active_projected_lifetime_scope.set(None)
            try:
                projected = project_inputs(*args)
            finally:
                _active_projected_lifetime_scope.reset(token)
            result = _implementation_sync(fn(*projected), label)
            return project_outputs(args, result)

        return DynWinRtDelegate.create_with_signature(
            iid, signature, _dynwinrt_wrap_delegate_callback(dispatch)
        )

    return _dynwinrt_delegate_create(
        callback, iid, build_owner, needs_signature=needs_signature, require_sync=True
    )


_dynwinrt_delegate_method_lock = _threading_lock()


def _dynwinrt_delegate_from_value(
    value: DynWinRTValue,
    iid: WinGUID,
    signature: DynWinRTMethodSig,
    method_cache: list[DynWinRTDelegateMethod | None],
    arity: int,
    pack_inputs: Callable[[tuple[object, ...]], Sequence[DynWinRTValue]],
    unpack_result: Callable[[_Outputs], object],
) -> _Delegate | None:
    if value.is_released():
        raise RuntimeError("WinRT delegate value has been released")
    if value.is_null():
        return None
    native = value.cast(iid)
    try:
        method = method_cache[0]
        if method is None:
            with _dynwinrt_delegate_method_lock:
                method = method_cache[0]
                if method is None:
                    method = DynWinRTDelegateMethod.create(iid, signature)
                    method_cache[0] = method

        def callback(*args: object) -> object:
            if len(args) != arity:
                raise TypeError("delegate argument count mismatch")
            result = method.invoke(native, pack_inputs(args))
            return unpack_result(result)

        setattr(callback, "_obj", native)
        return _dynwinrt_track_projected(cast(_Delegate, callback))
    except BaseException:
        native.release()
        raise


def _dynwinrt_delegate(
    value: object,
    iid: WinGUID | None,
    parameter_types: Sequence[DynWinRTType] | None,
    project: _Project | None = None,
    *,
    needs_signature: bool = False,
) -> DynWinRTValue:
    if isinstance(value, DynWinRtDelegate):
        return value.to_value()
    raw = getattr(value, "_obj", value)
    if isinstance(raw, DynWinRTValue):
        return raw
    if not _is_callback(value):
        raise TypeError("delegate value must be callable or a DynWinRTValue")
    if iid is None or parameter_types is None:
        raise TypeError(
            "Event delegate metadata is incomplete; provide the defining WinMD reference"
        )
    _dynwinrt_check_delegate_callable(value, needs_signature=needs_signature)
    if project is not None:
        value = _dynwinrt_project_callback(value, project)
    return _dynwinrt_create_delegate(iid, parameter_types, value).to_value()


def _dynwinrt_project_callback(callback: _Callback, project: _Project) -> _Callback:
    # Projected arguments belong to the callback, not to a lifetime scope that
    # was active when it subscribed.
    def invoke(*args: DynWinRTValue) -> object:
        token = _active_projected_lifetime_scope.set(None)
        try:
            arguments = project(*args)
        finally:
            _active_projected_lifetime_scope.reset(token)
        return callback(*arguments)

    return invoke


def _dynwinrt_subscribe_event(
    on_fn: Callable[[_T], int], off_fn: Callable[[int], object], callback: _T
) -> _Unsubscribe:
    _token = on_fn(callback)
    _lock = _threading_lock()
    _active = [True]

    def _unsubscribe() -> None:
        with _lock:
            if not _active[0]:
                return
            _active[0] = False
        try:
            off_fn(_token)
        except Exception:
            with _lock:
                _active[0] = True
            raise

    return _unsubscribe


def _dynwinrt_once_event(
    subscribe_fn: Callable[[_Callback], _Unsubscribe],
    callback: _Callback,
    event_name: str,
) -> _Unsubscribe:
    if not callable(callback) or isinstance(
        getattr(callback, "_obj", callback), DynWinRTValue
    ):
        raise TypeError(
            f"once_{event_name} requires a Python callable; "
            f"use on_{event_name} or subscribe_{event_name} for native delegates"
        )
    _lock = _threading_lock()
    _active = True
    _unsubscribe: _Unsubscribe | None = None

    def _once(*args: object, **kwargs: object) -> object:
        nonlocal _active
        with _lock:
            if not _active:
                return None
            _active = False
            _unsub = _unsubscribe
        if _unsub is not None:
            _unsub()
        return callback(*args, **kwargs)

    unsubscribe = subscribe_fn(_once)
    with _lock:
        _unsubscribe = unsubscribe
        _fired = not _active
    if _fired:
        _unsubscribe()
    return _unsubscribe


def _dynwinrt_can_cast(value: object, iid: WinGUID) -> bool:
    raw = getattr(value, "_obj", value)
    if not isinstance(raw, DynWinRTValue):
        return False
    try_query = getattr(raw, "_try_query_interface", None)
    if not callable(try_query):
        raise RuntimeError(
            "Generated Python bindings require a matching dynwinrt runtime; "
            "install the matching runtime and regenerate all Python bindings."
        )
    return bool(try_query(iid))


def _dynwinrt_legacy_call(
    impl: Callable[..., _T],
    parameter_names: Sequence[str],
    args: tuple[object, ...],
    kwargs: Mapping[str, object],
    public_name: str,
) -> _T:
    bound = _dynwinrt_bind_overload(parameter_names, args, kwargs)
    if bound is None:
        raise TypeError(f"No matching overload for {public_name}")
    return impl(*bound)


def _dynwinrt_legacy_int_guard(
    value: object, minimum: int | None = None, maximum: int | None = None
) -> bool:
    try:
        converted = int(cast(SupportsInt | SupportsIndex | str | bytes, value))
    except (TypeError, ValueError, OverflowError):
        return False
    return (minimum is None or minimum <= converted) and (
        maximum is None or converted <= maximum
    )


def _dynwinrt_as_interface(
    native: DynWinRTValue, interface_class: _Projector[_T]
) -> _T:
    if (
        isinstance(interface_class, type)
        and (
            getattr(interface_class, "_dynwinrt_runtime_class_type", False)
            or getattr(interface_class, "_dynwinrt_projectable_class_type", False)
        )
        and not hasattr(interface_class, "from_value")
    ):
        name = interface_class.__name__
        raise TypeError(
            f"as_interface() requires a generated interface class, but {name} is a "
            f"runtime class. Use dynwinrt.project_as(obj, {name}) to cast to a runtime class."
        )
    return interface_class.from_value(native)


def _dynwinrt_invoke_iid(
    obj: DynWinRTValue,
    iid: WinGUID,
    method: DynWinRTMethodHandle,
    args: Sequence[DynWinRTValue],
    *,
    invoke_all: bool = False,
) -> DynWinRTValue | _Outputs:
    qi = obj.cast(iid)
    try:
        return method.invoke_all(qi, args) if invoke_all else method.invoke(qi, args)
    finally:
        qi.release()


def _dynwinrt_release_temporary_source(
    source: DynWinRTValue, projected: object
) -> None:
    if source.is_released():
        return
    for attr in ("_obj", "_collection_obj", "_observable_obj"):
        if getattr(projected, attr, None) is source:
            return
    source.release()


_VALUES_MOD: ModuleType | None = None
_VALUES_MOD_LOCK = _threading_lock()


def _dynwinrt_values_mod() -> ModuleType:
    global _VALUES_MOD
    cached = _VALUES_MOD
    if cached is None:
        with _VALUES_MOD_LOCK:
            cached = _VALUES_MOD
            if cached is None:
                cached = import_module("dynwinrt.values")
                _VALUES_MOD = cached
    return cached


def _dynwinrt_can_box_object(value: object) -> bool:
    if value is None or isinstance(value, DynWinRTValue):
        return True
    if isinstance(getattr(value, "_obj", None), DynWinRTValue):
        return True
    if isinstance(value, bool):
        return True
    if isinstance(value, str):
        return not isinstance(value, _Enum)
    if isinstance(
        value, (UUID, WinGUID, datetime, timedelta, bytes, bytearray, memoryview)
    ):
        return True
    if isinstance(value, (int, float)):
        return isinstance(value, _dynwinrt_values_mod().WinRTScalar)
    if isinstance(value, (list, tuple)):
        return isinstance(value, _dynwinrt_values_mod().WinRTArray)
    return isinstance(value, _dynwinrt_values_mod()._WinRTGeometry)


def _dynwinrt_box_object_input(
    value: object, temps: list[DynWinRTValue]
) -> DynWinRTValue:
    if value is None:
        return DynWinRTValue.null_value()
    if isinstance(value, DynWinRTValue):
        return value
    raw = getattr(value, "_obj", None)
    if isinstance(raw, DynWinRTValue):
        return raw
    if isinstance(value, bool):
        boxed = _dynwinrt_runtime_to_winrt_object(value)
        temps.append(boxed)
        return boxed
    if isinstance(value, str):
        if isinstance(value, _Enum):
            raise TypeError(
                f"Cannot auto-box enum {value!r} as WinRT Object; pass str(value) or to_winrt_object()"
            )
        boxed = _dynwinrt_runtime_to_winrt_object(value)
        temps.append(boxed)
        return boxed
    if isinstance(value, (int, float)):
        if not isinstance(value, _dynwinrt_values_mod().WinRTScalar):
            raise TypeError(
                f"Cannot auto-box ambiguous bare {type(value).__name__} as WinRT Object; "
                "use an explicit dynwinrt.values tag (e.g. Int32, UInt32, Single, Double) or to_winrt_object()"
            )
        boxed = _dynwinrt_runtime_to_winrt_object(value)
        temps.append(boxed)
        return boxed
    if isinstance(value, (list, tuple)):
        if not isinstance(value, _dynwinrt_values_mod().WinRTArray):
            raise TypeError(
                f"Cannot auto-box ambiguous bare {type(value).__name__} as WinRT Object; "
                "use a dynwinrt.values typed array (e.g. StringArray, Int32Array) or to_winrt_object()"
            )
        boxed = _dynwinrt_runtime_to_winrt_object(value)
        temps.append(boxed)
        return boxed
    if isinstance(
        value,
        (
            UUID,
            WinGUID,
            datetime,
            timedelta,
            bytes,
            bytearray,
            memoryview,
            _dynwinrt_values_mod()._WinRTGeometry,
        ),
    ):
        boxed = _dynwinrt_runtime_to_winrt_object(value)
        temps.append(boxed)
        return boxed
    raise TypeError(
        f"Cannot convert {type(value).__name__} to WinRT Object; expected None, "
        "DynWinRTValue, a projected WinRT object, str, bool, UUID, WinGUID, "
        "timezone-aware datetime, timedelta, bytes-like, or a dynwinrt.values "
        "tag, geometry, or typed array"
    )


def _dynwinrt_release_temps(temps: Sequence[DynWinRTValue]) -> None:
    for temp in reversed(temps):
        if not temp.is_released():
            temp.release()


class _DynWinRTObject(Protocol):
    @property
    def _obj(self) -> DynWinRTValue: ...


class _WinRTBoxableValue(Protocol):
    @property
    def property_type(self) -> IntEnum: ...


if TYPE_CHECKING or (isinstance(DynWinRTValue, type) and isinstance(WinGUID, type)):
    _DynWinRTObjectReturn = DynWinRTValue | _DynWinRTObject | None
    _DynWinRTObjectInput = (
        DynWinRTValue
        | _DynWinRTObject
        | str
        | bool
        | UUID
        | WinGUID
        | datetime
        | timedelta
        | bytes
        | bytearray
        | memoryview
        | _WinRTBoxableValue
        | None
    )
else:
    _DynWinRTObjectReturn = object
    _DynWinRTObjectInput = object

_MapKeyT = TypeVar("_MapKeyT")
_MapKeyT_co = TypeVar("_MapKeyT_co", covariant=True)
_MapValueT_co = TypeVar("_MapValueT_co", covariant=True)


class _SupportsKeysAndGetItem(Protocol[_MapKeyT, _MapValueT_co]):
    def keys(self) -> Iterable[_MapKeyT]: ...
    def __getitem__(self, key: _MapKeyT, /) -> _MapValueT_co: ...


class _DynWinRTMapping(Protocol[_MapKeyT_co, _MapValueT_co]):
    def __len__(self) -> int: ...
    def __iter__(self) -> Iterator[_MapKeyT_co]: ...
    def items(self) -> Iterable[tuple[_MapKeyT_co, _MapValueT_co]]: ...


_ImplementationSequence = Sequence
_implementation_plan_lock = _ImplementationLock()

_IMPL_INT_BOUNDS = {
    "i8": (-128, 127),
    "u8": (0, 255),
    "i16": (-32768, 32767),
    "u16": (0, 65535),
    "i32": (-2147483648, 2147483647),
    "u32": (0, 4294967295),
    "i64": (-9223372036854775808, 9223372036854775807),
    "u64": (0, 18446744073709551615),
}


def _implementation_check(value: _T, valid: bool, label: str) -> _T:
    if not valid:
        raise TypeError(f"{label}: invalid implementation result")
    return value


def _implementation_scalar(value: _T, kind: str, label: str) -> _T:
    bounds = _IMPL_INT_BOUNDS.get(kind)
    if bounds is not None:
        valid = (
            isinstance(value, int)
            and not isinstance(value, bool)
            and bounds[0] <= value <= bounds[1]
        )
    elif kind == "bool":
        valid = isinstance(value, bool)
    elif kind == "str":
        valid = isinstance(value, str)
    elif kind == "char16":
        valid = isinstance(value, str) and len(value) == 1 and ord(value) <= 65535
    elif kind == "guid":
        valid = isinstance(value, UUID)
    elif kind == "f32":
        valid = (
            isinstance(value, (int, float))
            and not isinstance(value, bool)
            and (not _math_isfinite(value) or abs(value) <= 3.4028234663852886e38)
        )
    elif kind == "f64":
        valid = isinstance(value, (int, float)) and not isinstance(value, bool)
    else:
        valid = False
    if not valid:
        raise TypeError(f"{label}: invalid implementation result")
    return value


def _implementation_void(result: object, label: str) -> _Outputs:
    if result is not None:
        raise TypeError(f"{label}: void handler must return None")
    return []


def _implementation_field(value: object, name: str, label: str) -> object:
    if not isinstance(value, dict) or name not in value:
        raise TypeError(f"{label}: expected a result dict containing {name}")
    return value[name]


def _implementation_array(
    value: object, label: str, bytes_allowed: bool = False, capacity: int | None = None
) -> bytes | list[object]:
    if bytes_allowed and isinstance(value, (bytes, bytearray)):
        items: bytes | list[object] = bytes(value)
    elif isinstance(value, _ImplementationSequence) and not isinstance(
        value, (str, bytes, bytearray, memoryview)
    ):
        items = list(value)
    else:
        raise TypeError(f"{label}: expected a sequence")
    if capacity is not None and len(items) != capacity:
        raise ValueError(f"{label}: FillArray result must match capacity {capacity}")
    return items


def _implementation_reference(value: object, iid: WinGUID, label: str) -> DynWinRTValue:
    if value is None:
        return DynWinRTValue.null_value()
    raw = getattr(value, "_obj", value)
    if not isinstance(raw, DynWinRTValue):
        raise TypeError(f"{label}: expected a managed WinRT value or None")
    # Return a null or released value itself: native marshaling rejects only
    # the released one, which a fresh null_value() would have hidden.
    return raw if raw.is_null() else raw.cast(iid)


def _implementation_sync(value: _T, label: str) -> _T:
    if _implementation_inspect.isawaitable(value) or _implementation_inspect.isasyncgen(
        value
    ):
        if _implementation_inspect.iscoroutine(value):
            value.close()
        raise TypeError(
            f"{label}: implementation callbacks must return synchronously, not a coroutine or awaitable"
        )
    return value


def _implementation_async_callable(callback: object) -> bool:
    return any(
        _implementation_inspect.iscoroutinefunction(fn)
        or _implementation_inspect.isasyncgenfunction(fn)
        for fn in (callback, getattr(callback, "__call__", None))
    )


def _implementation_handler(
    handlers: object, name: str, count: int, label: str
) -> _Callback:
    try:
        member = _implementation_inspect.getattr_static(handlers, name)
    except AttributeError:
        raise TypeError(f"{label}: missing synchronous handler {name}") from None
    if isinstance(member, property):
        raise TypeError(
            f"{label}: property accessors are not callback handlers: {name}"
        )
    callback = getattr(handlers, name)
    if not callable(callback):
        raise TypeError(f"{label}: missing synchronous handler {name}")
    if _implementation_async_callable(callback):
        raise TypeError(f"{label}.{name}: async handlers are not supported")
    try:
        signature = _implementation_inspect.signature(callback)
    except ValueError:
        pass
    else:
        try:
            signature.bind(*([None] * count))
        except TypeError as error:
            raise TypeError(
                f"{label}.{name}: invalid handler signature: {error}"
            ) from None
    return cast(_Callback, callback)


def _implementation_make_descriptor(
    spec: _Spec, plan_box: _PlanBox, handlers: object
) -> DynWinRTImplementationDescriptor:
    name, iid_str, method_specs, req_iids, needs_delegate = spec
    bound = {}
    for slot, abi_name, handler_name, arity, _sig_fn, invoke_fn in method_specs:
        bound[slot] = (
            arity,
            _implementation_handler(handlers, handler_name, arity, name),
            invoke_fn,
            f"{name}.{handler_name}",
        )
    if needs_delegate and not callable(getattr(DynWinRTValue, "invoke_delegate", None)):
        raise TypeError(
            "this interface requires WinRT delegate invocation support in the runtime"
        )
    plan = plan_box[0]
    if plan is None:
        with _implementation_plan_lock:
            plan = plan_box[0]
            if plan is None:
                plan = DynWinRTInterfacePlan.create(
                    name,
                    DynWinRTType.interface(WinGUID.parse(iid_str)),
                    [
                        DynWinRTImplementationMethod(abi_name, slot, sig_fn())
                        for slot, abi_name, _, _, sig_fn, _ in method_specs
                    ],
                    req_iids(),
                )
                plan_box[0] = plan

    def dispatch(vtable_index: int, args: _Outputs) -> _Outputs:
        if not isinstance(args, list):
            raise TypeError("implementation arguments must be a list")
        entry = bound.get(vtable_index)
        if entry is None:
            raise ValueError("unknown implementation vtable slot")
        arity, handler, invoke_fn, label = entry
        if len(args) != arity:
            raise TypeError("implementation argument count mismatch")
        return invoke_fn(handler, args, label)

    return DynWinRTImplementationDescriptor(plan, dispatch)


def _override_make_interface(
    spec: _OverrideSpec,
    plan_box: _PlanBox,
    target: object,
    overridden_names: Collection[str],
) -> DynWinRTOverrideInterface | None:
    name, iid_str, method_specs, needs_delegate = spec
    bound = {}
    overridden_slots = []
    for slot, abi_name, method_name, arity, _sig_fn, invoke_fn in method_specs:
        if method_name in overridden_names:
            bound[slot] = (
                arity,
                _implementation_handler(target, method_name, arity, name),
                invoke_fn,
                f"{name}.{method_name}",
            )
            overridden_slots.append(slot)
    if not overridden_slots:
        return None
    if needs_delegate and not callable(getattr(DynWinRTValue, "invoke_delegate", None)):
        raise TypeError(
            "this override interface requires WinRT delegate invocation support in the runtime"
        )
    plan = plan_box[0]
    if plan is None:
        with _implementation_plan_lock:
            plan = plan_box[0]
            if plan is None:
                plan = DynWinRTInterfacePlan.create(
                    name,
                    DynWinRTType.interface(WinGUID.parse(iid_str)),
                    [
                        DynWinRTImplementationMethod(abi_name, slot, sig_fn())
                        for slot, abi_name, _, _, sig_fn, _ in method_specs
                    ],
                    [],
                )
                plan_box[0] = plan

    def dispatch(vtable_index: int, args: _Outputs) -> _Outputs:
        if not isinstance(args, list):
            raise TypeError("override arguments must be a list")
        entry = bound.get(vtable_index)
        if entry is None:
            raise ValueError("unknown override vtable slot")
        arity, handler, invoke_fn, label = entry
        if len(args) != arity:
            raise TypeError("override argument count mismatch")
        return invoke_fn(handler, args, label)

    return DynWinRTOverrideInterface.from_plan(plan, overridden_slots, dispatch)


class _Package:
    def __init__(self, package_name: str) -> None:
        @lru_cache(maxsize=None)
        def symbol(module: str, name: str) -> Any:
            return getattr(import_module(f".{module}", package_name), name)

        table: _Table | None = None
        lock = _threading_lock()

        def classes() -> _Table:
            nonlocal table
            if table is None:
                # Never hold a Python lock across imports: circular imports may
                # re-enter this resolver or depend on another importing thread.
                try:
                    module = import_module("._runtime_classes", package_name)
                except ModuleNotFoundError as error:
                    from importlib.util import find_spec

                    table_name = f"{package_name}._runtime_classes"
                    if error.name != table_name or find_spec(table_name) is not None:
                        raise
                    loaded: _Table = {}
                else:
                    loaded = module.RUNTIME_CLASSES
                with lock:
                    if table is None:
                        table = loaded
            return table

        self.symbol = symbol
        self.classes = classes

        # Define the hierarchy per package, not as subclasses of shared bases:
        # both MRO and isinstance must agree with the embedded runtime.
        class _ProjectedBase:
            _dynwinrt_full_name = ""
            _dynwinrt_default_iid: "WinGUID | None" = None
            _dynwinrt_collection_iid: "WinGUID | None" = None
            _dynwinrt_closable = False

            def __new__(cls, *args: object, **kwargs: object) -> Self:
                if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):
                    return _dynwinrt_projected_from_native(cls, args[0], "_set_native")
                return super().__new__(cls)

            def _set_native(self, obj: DynWinRTValue) -> None:
                iid = self._dynwinrt_default_iid
                self._obj = obj.cast(iid) if iid is not None else obj
                ciid = self._dynwinrt_collection_iid
                if ciid is not None:
                    self._collection_obj = obj.cast(ciid)
                if self._dynwinrt_closable:
                    self._closed = False
                self._dynwinrt_native_ready = True
                _dynwinrt_track_projected(self, self._dynwinrt_full_name)
                _dynwinrt_cache_projected(self)

            def _set_native_exact(self, obj: DynWinRTValue) -> None:
                self._obj = obj
                ciid = self._dynwinrt_collection_iid
                if ciid is not None:
                    col = obj.cast(ciid)
                    try:
                        self._collection_obj = col
                        if self._dynwinrt_closable:
                            self._closed = False
                        self._dynwinrt_native_ready = True
                        _dynwinrt_track_projected(self, self._dynwinrt_full_name)
                    except BaseException:
                        col.release()
                        raise
                    return
                if self._dynwinrt_closable:
                    self._closed = False
                self._dynwinrt_native_ready = True
                _dynwinrt_track_projected(self, self._dynwinrt_full_name)

            def __init__(self, *args: object, **kwargs: object) -> None:
                if getattr(self, "_dynwinrt_native_ready", False):
                    return
                if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):
                    self._set_native(args[0])
                    return
                raise TypeError(f"{type(self).__name__} cannot be constructed directly")

            @classmethod
            def _from_native(cls, obj: DynWinRTValue) -> Self:
                return _dynwinrt_projected_from_native(cls, obj, "_set_native")

            @classmethod
            def _from_native_exact(cls, obj: DynWinRTValue) -> Self:
                if (
                    _dynwinrt_projected_from_native_exact is not None
                    and cls._set_native is _ProjectedBase._set_native
                ):
                    if cls._dynwinrt_collection_iid is not None:
                        return _dynwinrt_projected_from_native_exact(
                            cls, obj, closable=cls._dynwinrt_closable,
                            full_name=cls._dynwinrt_full_name,
                            collection_iid=cls._dynwinrt_collection_iid,
                        )
                    return _dynwinrt_projected_from_native_exact(
                        cls,
                        obj,
                        closable=cls._dynwinrt_closable,
                        full_name=cls._dynwinrt_full_name,
                    )
                if cls._set_native is _ProjectedBase._set_native:
                    return _dynwinrt_projected_from_native(
                        cls, obj, "_set_native_exact"
                    )
                return _dynwinrt_projected_from_native(cls, obj, "_set_native")

        class _RuntimeClassBase(_ProjectedBase):
            def as_interface(self, interface_class: _Projector[_T]) -> _T:
                return _dynwinrt_as_interface(self._obj, interface_class)

        class _InterfaceBase:
            _dynwinrt_interface_type = True
            _dynwinrt_interface_iid: "WinGUID | None" = None
            _dynwinrt_full_name = ""
            _dynwinrt_closable = False

            def __new__(cls, *args: object, **kwargs: object) -> Self:
                if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):
                    return _dynwinrt_projected_from_native(
                        cls, args[0], "_set_native", release_redundant=False
                    )
                return super().__new__(cls)

            def _set_native(
                self,
                obj: DynWinRTValue,
                *,
                cache: bool = True,
                _iid: WinGUID | None = None,
                _extra_native: Iterable[tuple[str, DynWinRTValue]] | None = None,
            ) -> None:
                iid = self._dynwinrt_interface_iid if _iid is None else _iid
                if iid is None:
                    raise TypeError("Cannot construct an interface without an IID")
                native = obj.cast(iid)
                try:
                    self._obj = native
                    if _extra_native is not None:
                        for attr, extra in _extra_native:
                            setattr(self, attr, extra)
                    if self._dynwinrt_closable:
                        self._closed = False
                    self._dynwinrt_native_ready = True
                    _dynwinrt_track_projected(self, self._dynwinrt_full_name)
                    if cache:
                        _dynwinrt_cache_projected(self)
                except BaseException:
                    native.release()
                    raise

            def __init__(self, obj: DynWinRTValue) -> None:
                if getattr(self, "_dynwinrt_native_ready", False):
                    return
                self._set_native(obj)

            @classmethod
            def _from_native(cls, obj: DynWinRTValue) -> Self:
                return _dynwinrt_projected_from_native(
                    cls, obj, "_set_native", release_redundant=False
                )

            @classmethod
            def from_value(cls, obj: DynWinRTValue) -> Self:
                iid = cls._dynwinrt_interface_iid
                if iid is None:
                    raise TypeError("Cannot construct an interface without an IID")
                return cls._from_native(obj.cast(iid))

            def as_interface(self, interface_class: _Projector[_T]) -> _T:
                return _dynwinrt_as_interface(self._obj, interface_class)

        class _UnsupportedInterfaceBase(_InterfaceBase):
            _dynwinrt_impl_error = ""

            @classmethod
            def implementation(
                cls, handlers: object
            ) -> DynWinRTImplementationDescriptor:
                raise TypeError(cls._dynwinrt_impl_error)

            @classmethod
            def implement(
                cls, handlers: object, *additional: DynWinRTImplementationDescriptor
            ) -> DynWinRTImplementationHandle[Self]:
                raise TypeError(cls._dynwinrt_impl_error)

        class _ImplementableInterfaceBase(_InterfaceBase):
            _dynwinrt_impl_spec: _Spec
            _dynwinrt_impl_plan: _PlanBox

            @classmethod
            def implementation(
                cls, handlers: object
            ) -> DynWinRTImplementationDescriptor:
                return _implementation_make_descriptor(
                    cls._dynwinrt_impl_spec, cls._dynwinrt_impl_plan, handlers
                )

            @classmethod
            def implement(
                cls,
                handlers: object,
                *additional: DynWinRTImplementationDescriptor,
                interfaces: Sequence[tuple[type[object], object]] = (),
            ) -> DynWinRTImplementationHandle[Self]:
                return _create_handle(cls, handlers, additional, interfaces)

            @classmethod
            def from_implementation(
                cls,
                owner: DynWinRTImplementation | DynWinRTImplementationHandle[object],
            ) -> Self:
                """Query an independently owned view, tracked by the current lifetime scope."""
                if not isinstance(
                    owner, (DynWinRTImplementation, DynWinRTImplementationHandle)
                ):
                    raise TypeError(
                        "from_implementation requires a DynWinRTImplementation controller or handle"
                    )
                value = owner.to_value()
                try:
                    native = value.cast(cast(WinGUID, cls._dynwinrt_interface_iid))
                    try:
                        view = object.__new__(cls)
                        cls._set_native(view, native, cache=False)
                        return view
                    except BaseException:
                        native.release()
                        raise
                finally:
                    value.release()

        for base in (
            _ProjectedBase,
            _RuntimeClassBase,
            _InterfaceBase,
            _UnsupportedInterfaceBase,
            _ImplementableInterfaceBase,
        ):
            base.__module__ = f"{package_name}._runtime"
            base.__qualname__ = base.__name__
        self._ProjectedBase = _ProjectedBase
        self._RuntimeClassBase = _RuntimeClassBase
        self._InterfaceBase = _InterfaceBase
        self._UnsupportedInterfaceBase = _UnsupportedInterfaceBase
        self._ImplementableInterfaceBase = _ImplementableInterfaceBase

    def make_shared_slot_getter(
        self, slots: _Slots | None, module: str, name: str
    ) -> _GetSlot:
        _f: _GetSlot | None = None

        def _m(slot: int) -> _Handle:
            nonlocal _f
            if _f is None:
                _f = cast(
                    _GetSlot,
                    getattr(self.symbol(module, name), "_dynwinrt_interface_method"),
                )
            _h = _f(slot)
            if slots is not None:
                slots[slot] = _h
            return _h

        return _m

    def make_lazy_getattr(
        self,
        mod_name: str,
        attrs: Mapping[str, tuple[str, str]] | None = None,
        regs: Mapping[str, Callable[[], object]] | None = None,
    ) -> Callable[[str], object]:
        def __getattr__(name: str) -> object:
            if attrs is not None:
                target = attrs.get(name)
                if target is not None:
                    value = self.symbol(target[0], target[1])
                    mod = _dynwinrt_sys.modules.get(mod_name)
                    if mod is not None:
                        mod.__dict__[name] = value
                    return value
            if regs is not None:
                getter = regs.get(name)
                if getter is not None:
                    value = getter()
                    mod = _dynwinrt_sys.modules.get(mod_name)
                    ns = (
                        mod.__dict__
                        if mod is not None
                        else getattr(getter, "__globals__", None)
                    )
                    if ns is not None:
                        ns[name] = value
                    return value
            raise AttributeError(f"module {mod_name!r} has no attribute {name!r}")

        return __getattr__

    def wrap_values(
        self,
        module: str,
        name: str,
        values: Iterable[DynWinRTValue],
        *,
        exact: bool = False,
    ) -> list[Any]:
        wrapper = self.symbol(module, name)
        wrap = cast(
            Callable[[DynWinRTValue], object],
            getattr(
                wrapper, "_from_native_exact" if exact else "_from_native", wrapper
            ),
        )
        return [None if value.is_null() else wrap(value) for value in values]

    def enum(self, module: str, name: str, value: int) -> IntEnum | int:
        enum_type = cast(type[IntEnum], self.symbol(module, name))
        raw_new = getattr(enum_type.__new__, "__wrapped__", enum_type.__new__)
        try:
            return cast(IntEnum, raw_new(enum_type, value))
        except ValueError:
            return value

    def delegate_from_native(
        self, module: str, name: str, value: DynWinRTValue
    ) -> _Delegate | None:
        if value.is_released():
            raise RuntimeError("WinRT delegate value has been released")
        if value.is_null():
            return None
        try:
            return cast(
                Callable[[DynWinRTValue], _Delegate], self.symbol(module, name)
            )(value)
        finally:
            value.release()

    def wrap_delegates(
        self,
        module: str,
        name: str,
        values: Sequence[DynWinRTValue],
        limit: int | None = None,
    ) -> list[_Delegate | None]:
        count = len(values) if limit is None else min(len(values), max(0, limit))
        results = []
        for index, value in enumerate(values[:count]):
            try:
                results.append(self.delegate_from_native(module, name, value))
            except BaseException:
                for remaining in values[index + 1 :]:
                    if not remaining.is_released():
                        try:
                            remaining.release()
                        except Exception:
                            pass
                for item in results:
                    if item is not None and not item._obj.is_released():
                        try:
                            item._obj.release()
                        except Exception:
                            pass
                raise
        for remaining in values[count:]:
            if not remaining.is_released():
                try:
                    remaining.release()
                except Exception:
                    pass
        return results

    def project_object(self, value: DynWinRTValue) -> object:
        if value.is_null():
            return None
        get_name = getattr(value, "get_runtime_class_name", None)
        if get_name is None:
            return value
        class_name = get_name()
        if not class_name:
            return value
        entry = self.classes().get(class_name)
        if entry is None:
            return value
        module, name = entry
        wrapper_type = cast(_Wrapper, self.symbol(module, name))
        try:
            projected = wrapper_type._from_native(value)
        except (OSError, TypeError):
            return value
        _dynwinrt_release_temporary_source(value, projected)
        return projected

    def project_class(
        self, value: DynWinRTValue, default_module: str, default_name: str
    ) -> object:
        if value.is_null():
            return None
        base_type = cast(_Wrapper, self.symbol(default_module, default_name))
        get_name = getattr(value, "get_runtime_class_name", None)
        if get_name is not None:
            class_name = get_name()
            if class_name and class_name != base_type._dynwinrt_full_name:
                entry = self.classes().get(class_name)
                if entry is not None:
                    sub_module, sub_name = entry
                    sub_type = cast(_Wrapper, self.symbol(sub_module, sub_name))
                    if base_type._dynwinrt_full_name in getattr(
                        sub_type, "_dynwinrt_ancestors", ()
                    ):
                        try:
                            projected = sub_type._from_native(value)
                        except (OSError, TypeError):
                            pass
                        else:
                            _dynwinrt_release_temporary_source(value, projected)
                            return projected
        projected = base_type._from_native(value)
        _dynwinrt_release_temporary_source(value, projected)
        return projected

    def wrap_unsealed_values(
        self, module: str, name: str, values: Iterable[DynWinRTValue]
    ) -> list[object]:
        return [self.project_class(value, module, name) for value in values]


def bind_package(package_name: str) -> _Package:
    """Return independent resolvers and wrapper bases for one generated package."""
    return _Package(package_name)


if TYPE_CHECKING:
    # Inline (--no-pyi) projections need nominal bases: a class obtained through
    # a package context attribute is not a valid base type for static checkers.
    class _ProjectedBase:
        _obj: DynWinRTValue
        _dynwinrt_default_iid: WinGUID | None
        _dynwinrt_collection_iid: WinGUID | None

        def __new__(cls, *args: object, **kwargs: object) -> Self: ...
        def _set_native(self, obj: DynWinRTValue) -> None: ...
        @classmethod
        def _from_native(cls, obj: DynWinRTValue) -> Self: ...
        @classmethod
        def _from_native_exact(cls, obj: DynWinRTValue) -> Self: ...

    class _RuntimeClassBase(_ProjectedBase):
        def as_interface(self, interface_class: _Projector[_T]) -> _T: ...

    class _InterfaceBase:
        _obj: DynWinRTValue
        _dynwinrt_interface_iid: WinGUID | None

        def __init__(self, obj: DynWinRTValue) -> None: ...
        @classmethod
        def _from_native(cls, obj: DynWinRTValue) -> Self: ...
        @classmethod
        def from_value(cls, obj: DynWinRTValue) -> Self: ...
        def as_interface(self, interface_class: _Projector[_T]) -> _T: ...

    class _UnsupportedInterfaceBase(_InterfaceBase): ...

    class _ImplementableInterfaceBase(_InterfaceBase):
        @classmethod
        def implementation(cls, handlers: object) -> DynWinRTImplementationDescriptor: ...
        @classmethod
        def implement(
            cls, handlers: object, *additional: DynWinRTImplementationDescriptor,
            interfaces: Sequence[tuple[type[object], object]] = (),
        ) -> DynWinRTImplementationHandle[Self]: ...
        @classmethod
        def from_implementation(
            cls, owner: DynWinRTImplementation | DynWinRTImplementationHandle[object]
        ) -> Self: ...

    # Generated method signatures depend on the slot and metadata at the call site.
    _GeneratedSlots = _Slots | list[None]
    _SlotFactory = Callable[[_GeneratedSlots, Callable[[], DynWinRTType]], Callable[[int], Any]]
    _SharedSlotFactory = Callable[[_GeneratedSlots | None, str, str], Callable[[int], Any]]
