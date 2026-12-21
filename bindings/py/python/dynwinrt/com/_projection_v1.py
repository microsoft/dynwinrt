# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Shared Classic COM helpers. Lazy caches belong to generated module instances."""

from __future__ import annotations

import asyncio
import ctypes
import inspect
import struct
import threading
import uuid
from collections.abc import Mapping, Sequence, Sized
from typing import Any, Callable, Generic, NoReturn, SupportsIndex, TypeAlias, TypedDict, TypeVar, cast

from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt.com import (
    DynComAllocation,
    DynComNativeStruct,
    DynComNativeStructArray,
    DynComNativeUnion,
    DynComOwnedHandle,
    DynComSinkHandle,
    from_winrt,
    project_as,
)
from dynwinrt.com.abi import (
    DynComAsync,
    DynComBorrowedCopyPlan,
    DynComInterface,
    DynComMethodHandle,
    DynComValue,
    create_object_handle,
    create_sink_handle,
    projection_iid,
    register_projection,
)

_T = TypeVar("_T")
_EnumT = TypeVar("_EnumT")

PTR_SIZE: int = ctypes.sizeof(ctypes.c_void_p)
ISIZE_FMT: str = "q" if PTR_SIZE == 8 else "i"
USIZE_FMT: str = "Q" if PTR_SIZE == 8 else "I"

__all__ = [
    "PTR_SIZE",
    "ISIZE_FMT",
    "USIZE_FMT",
    "LazyComInterface",
    "LazyBorrowedCopyPlan",
    "ComSinkResult",
    "ComSinkSpec",
    "ComSinkSpecs",
    "register_com_class",
    "claim_owned_or_cast",
    "try_project_as",
    "supports_interface",
    "unwrap_com_input",
    "unwrap_native_struct",
    "unwrap_native_struct_array",
    "unwrap_native_union",
    "is_strict_index",
    "native_struct_array_len",
    "require_strict_int",
    "normalize_string_buffer_count",
    "normalize_non_negative_count",
    "normalize_enumerator_count",
    "normalize_u32_flags",
    "coerce_enum",
    "take_bstr",
    "take_cotaskmem_wide_string",
    "take_cotaskmem_ansi_string",
    "take_cotaskmem_allocation",
    "take_owned_handle",
    "take_winrt_and_release",
    "wrap_com_list",
    "unpack_scalar_array",
    "unpack_bool_array",
    "unpack_win32_bool_array",
    "unpack_char16_array",
    "unpack_guid_array",
    "unpack_enum_array",
    "unpack_native_struct_list",
    "activate_winrt_interop",
    "raise_dispatch_invoke_error",
    "activate_audio_interface_projected",
]


class LazyComInterface:
    """Thread-safe lazy COM interface registration container."""

    __slots__ = ("_factory", "_iface", "_lock")

    def __init__(self, factory: Callable[[], DynComInterface]) -> None:
        self._factory = factory
        self._iface: DynComInterface | None = None
        self._lock = threading.RLock()

    def get(self) -> DynComInterface:
        iface = self._iface
        if iface is not None:
            return iface
        with self._lock:
            iface = self._iface
            if iface is None:
                iface = self._factory()
                self._iface = iface
            return iface

    def method(self, vtable_index: int) -> DynComMethodHandle:
        return self.get().method(vtable_index)


class LazyBorrowedCopyPlan:
    """Thread-safe lazy borrowed-copy transaction plan container."""

    __slots__ = ("_descriptor", "_plan", "_lock")

    def __init__(self, descriptor: str) -> None:
        self._descriptor = descriptor
        self._plan: DynComBorrowedCopyPlan | None = None
        self._lock = threading.RLock()

    def get(self) -> DynComBorrowedCopyPlan:
        plan = self._plan
        if plan is not None:
            return plan
        with self._lock:
            plan = self._plan
            if plan is None:
                plan = DynComBorrowedCopyPlan.prepare(self._descriptor)
                self._plan = plan
            return plan


class ComSinkResult(TypedDict, Generic[_T]):
    """Explicit HRESULT + output tuple return shape for multi-output COM sink handlers."""

    hresult: SupportsIndex
    values: _T


ComSinkSpec: TypeAlias = tuple[
    int,
    str,
    int,
    int,
    Callable[[tuple[DynComValue, ...]], list[Any]] | None,
    Callable[[Any], Any] | None,
]
ComSinkSpecs: TypeAlias = tuple[ComSinkSpec, ...]


class ComImplementationDescriptor:
    """Validated descriptor for a single generated Classic COM interface implementation."""

    __slots__ = ("interface_type", "iid", "dispatch")

    def __init__(
        self,
        interface_type: DynComInterface,
        iid: str,
        dispatch: Callable[..., Any],
    ) -> None:
        self.interface_type = interface_type
        self.iid = iid
        self.dispatch = dispatch


def register_com_class(iid: WinGUID) -> Callable[[type[_T]], type[_T]]:
    def _decorator(cls: type[_T]) -> type[_T]:
        register_projection(cls, iid)
        return cls

    return _decorator


def claim_owned_or_cast(obj: object, iid: WinGUID) -> DynComValue:
    if isinstance(obj, DynComValue):
        return obj.cast(iid)
    if isinstance(obj, DynWinRTValue):
        temp = from_winrt(obj)
        try:
            return temp.cast(iid)
        finally:
            temp.release()
    inner = getattr(obj, "_obj", None)
    if isinstance(inner, DynComValue):
        return inner.cast(iid)
    if isinstance(inner, DynWinRTValue):
        temp = from_winrt(inner)
        try:
            return temp.cast(iid)
        finally:
            temp.release()
    raise TypeError(
        "COM wrapper requires a managed DynComValue, DynWinRTValue, or generated wrapper"
    )


def try_project_as(obj: DynComValue, interface_cls: type[_T]) -> _T | None:
    iid = projection_iid(interface_cls)
    casted = obj.try_cast(iid)
    if casted is None:
        return None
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


def supports_interface(obj: DynComValue, interface_cls: type[object]) -> bool:
    iid = projection_iid(interface_cls)
    casted = obj.try_cast(iid)
    if casted is None:
        return False
    casted.release()
    return True


def unwrap_com_input(value: object, *, nullable: bool = False) -> DynComValue:
    if value is None:
        if nullable:
            return DynComValue.null_value()
        raise TypeError("Expected a COM interface value, not None")
    if isinstance(value, DynComValue):
        return value
    inner = getattr(value, "_obj", None)
    if isinstance(inner, DynComValue):
        return inner
    raise TypeError(
        f"Expected a DynComValue or generated COM wrapper, not {type(value).__name__}"
    )


def unwrap_native_struct(value: object) -> DynComNativeStruct:
    if isinstance(value, DynComNativeStruct):
        return value
    inner = getattr(value, "_struct", None)
    if isinstance(inner, DynComNativeStruct):
        return inner
    raise TypeError(
        f"Expected a DynComNativeStruct or generated POD wrapper, not {type(value).__name__}"
    )


def unwrap_native_struct_array(value: object) -> DynComNativeStructArray:
    if isinstance(value, DynComNativeStructArray):
        return value
    inner = getattr(value, "_array", None)
    if isinstance(inner, DynComNativeStructArray):
        return inner
    raise TypeError(
        f"Expected a DynComNativeStructArray or generated POD array wrapper, not {type(value).__name__}"
    )


def unwrap_native_union(value: object) -> DynComNativeUnion:
    if isinstance(value, DynComNativeUnion):
        return value
    inner = getattr(value, "_union", None)
    if isinstance(inner, DynComNativeUnion):
        return inner
    raise TypeError(
        f"Expected a DynComNativeUnion or generated POD union wrapper, not {type(value).__name__}"
    )


def is_strict_index(value: object) -> bool:
    if isinstance(value, bool):
        return False
    return isinstance(value, int) or isinstance(value, SupportsIndex)


def native_struct_array_len(value: Sized) -> int:
    return len(value)


def require_strict_int(value: SupportsIndex, name: str) -> int:
    if isinstance(value, bool):
        raise TypeError(f"{name} must be an integer, not bool")
    if not hasattr(value, "__index__"):
        raise TypeError(f"{name} must be an integer, not {type(value).__name__}")
    return int(value.__index__())


def normalize_string_buffer_count(value: SupportsIndex, name: str) -> int:
    n = require_strict_int(value, name)
    if n <= 0:
        raise ValueError(f"{name} must be a positive integer")
    return n


def normalize_non_negative_count(value: SupportsIndex, name: str) -> int:
    n = require_strict_int(value, name)
    if n < 0:
        raise ValueError(f"{name} must be a non-negative integer")
    return n


def normalize_enumerator_count(value: SupportsIndex) -> int:
    n = require_strict_int(value, "count")
    if n <= 0 or n > 0xFFFFFFFF:
        raise ValueError("IEnum::Next count must be an integer from 1 through 4294967295")
    return n


def normalize_u32_flags(value: SupportsIndex) -> int:
    n = require_strict_int(value, "flags")
    if n < -2147483648 or n > 4294967295:
        raise OverflowError("Expected a 32-bit flags value")
    return n & 0xFFFFFFFF


def coerce_enum(enum_cls: type[_EnumT], raw: int) -> _EnumT:
    try:
        return cast(_EnumT, cast(Any, enum_cls)(raw))
    except ValueError:
        return cast(_EnumT, raw)


def take_bstr(value: DynComValue) -> str:
    try:
        return value.to_str()
    finally:
        value.release()


def take_cotaskmem_wide_string(value: DynComValue) -> str:
    try:
        if value.is_null():
            return ""
        return value.read_utf16()
    finally:
        value.release()


def take_cotaskmem_ansi_string(value: DynComValue) -> str:
    try:
        if value.is_null():
            return ""
        return value.read_ansi()
    finally:
        value.release()


def take_cotaskmem_allocation(value: DynComValue) -> DynComAllocation | None:
    if value.is_null():
        value.release()
        return None
    return value.take_allocation()


def take_owned_handle(value: DynComValue) -> DynComOwnedHandle:
    return value.take_owned_handle()


def take_winrt_and_release(value: DynComValue) -> DynWinRTValue:
    try:
        return value.to_winrt_value()
    finally:
        value.release()


def wrap_com_list(interface_cls: type[_T], value: DynComValue) -> list[_T]:
    items = value.take_com_list()
    wrapped: list[_T] = []
    factory = getattr(interface_cls, "_from_com_native", None)
    for index, item in enumerate(items):
        try:
            if callable(factory):
                wrapped.append(cast(_T, factory(item)))
            else:
                obj = object.__new__(interface_cls)
                setattr(obj, "_obj", item)
                wrapped.append(obj)
        except BaseException:
            for remaining in items[index:]:
                try:
                    remaining.release()
                except BaseException:
                    pass
            for built in wrapped:
                rel = getattr(built, "release", None)
                if callable(rel):
                    try:
                        rel()
                    except BaseException:
                        pass
            raise
    return wrapped


def unpack_scalar_array(fmt: str, value: DynComValue) -> list[Any]:
    raw = value.to_bytes()
    item_size = struct.calcsize(f"<{fmt}")
    if len(raw) == 0:
        return []
    count = len(raw) // item_size
    return list(struct.unpack(f"<{count}{fmt}", raw))


def unpack_bool_array(value: DynComValue) -> list[bool]:
    raw = value.to_bytes()
    return [b != 0 for b in raw]


def unpack_win32_bool_array(value: DynComValue) -> list[bool]:
    return [v != 0 for v in unpack_scalar_array("i", value)]


def unpack_char16_array(value: DynComValue) -> list[str]:
    return [chr(code) for code in unpack_scalar_array("H", value)]


def unpack_guid_array(value: DynComValue) -> list[WinGUID]:
    raw = value.to_bytes()
    if len(raw) == 0:
        return []
    count = len(raw) // 16
    return [
        WinGUID.parse(str(uuid.UUID(bytes_le=raw[i * 16 : (i + 1) * 16])))
        for i in range(count)
    ]


def unpack_enum_array(enum_cls: type[_EnumT], fmt: str, value: DynComValue) -> list[_EnumT]:
    return [coerce_enum(enum_cls, int(v)) for v in unpack_scalar_array(fmt, value)]


def unpack_native_struct_list(
    value: DynComValue,
    descriptor: str,
    wrapper_cls: Any = None,
) -> list[Any]:
    with value.to_native_struct_array(descriptor) as arr:
        clones = [arr[i].clone() for i in range(len(arr))]
    if wrapper_cls is not None:
        return [wrapper_cls.from_native(item) for item in clones]
    return clones


def activate_winrt_interop(class_name: str, iid: WinGUID, interface_cls: type[_T]) -> _T:
    _ = iid
    factory = DynWinRTValue.activation_factory(class_name)
    try:
        return project_as(factory, interface_cls)
    finally:
        factory.release()


def raise_dispatch_invoke_error(call: Any) -> NoReturn:
    import dynwinrt

    excep_info = call.take_excep_info()
    hresult = int(call.hresult)
    hr_hex = f"0x{(hresult & 0xFFFFFFFF):08X}"
    description = getattr(excep_info, "description", None)
    suffix = f": {description}" if description else ""
    err = OSError(0, f"IDispatch::Invoke failed with HRESULT {hr_hex}{suffix}", None, hresult)
    setattr(err, "dynwinrt_surface", "com")
    # The v1 projection also runs with older runtime roots without inspect_error.
    inspect_error = getattr(dynwinrt, "inspect_error", None)
    if inspect_error is not None:
        diagnostics = inspect_error(err)
        setattr(err, "dynwinrt_code", diagnostics.code)
        setattr(err, "dynwinrt_remediation", diagnostics.remediation)
        setattr(err, "dynwinrt_retryable", diagnostics.retryable)
    setattr(err, "hresult", hresult)
    if excep_info is not None:
        setattr(err, "excep_info", excep_info)
    if call.arg_err is not None:
        setattr(err, "arg_err", call.arg_err)
    if getattr(call, "finalization_error", None) is not None:
        raise err from RuntimeError(
            f"EXCEPINFO deferred fill failed: {call.finalization_error}"
        )
    raise err


def _is_async_or_generator_callable(callback: Any) -> bool:
    candidates = (callback, getattr(callback, "__call__", None))
    for candidate in candidates:
        if candidate is None:
            continue
        if (
            inspect.iscoroutinefunction(candidate)
            or inspect.isasyncgenfunction(candidate)
            or inspect.isgeneratorfunction(candidate)
        ):
            return True
    return False


def _assert_sync_callback(callback: Any, label: str) -> Callable[..., Any]:
    if not callable(callback):
        raise TypeError(f"{label} must be callable")
    if _is_async_or_generator_callable(callback):
        raise TypeError(f"{label}: async/generator handlers are not supported")
    return cast(Callable[..., Any], callback)


def _reject_awaitable_result(value: Any) -> None:
    if inspect.isawaitable(value) or inspect.isasyncgen(value):
        if inspect.iscoroutine(value):
            value.close()
        raise TypeError("COM implementation handlers must return synchronously")


def _normalize_hresult_int(value: SupportsIndex) -> int:
    n = require_strict_int(value, "hresult")
    if 0x80000000 <= n <= 0xFFFFFFFF:
        return n - 0x100000000
    if n < -0x80000000 or n > 0x7FFFFFFF:
        raise OverflowError("HRESULT must fit in a 32-bit integer")
    return n


def _extract_sink_handler(handlers: object, name: str, class_name: str) -> Callable[..., Any]:
    callback: Any
    if isinstance(handlers, Mapping):
        mapping = cast(Mapping[object, object], handlers)
        if name not in mapping:
            raise TypeError(f"{class_name}: missing synchronous handler `{name}`")
        callback = mapping[name]
    else:
        try:
            member = inspect.getattr_static(handlers, name)
        except AttributeError:
            raise TypeError(f"{class_name}: missing synchronous handler `{name}`") from None
        if isinstance(member, property):
            raise TypeError(
                f"{class_name}: property accessors are not callback handlers: `{name}`"
            )
        callback = getattr(handlers, name)
    return _assert_sync_callback(callback, f"{class_name}.{name}")


def create_com_implementation(
    descriptor_type: type[ComImplementationDescriptor],
    class_name: str,
    iid: str,
    lazy_iface: LazyComInterface,
    specs: Sequence[ComSinkSpec],
    handlers: object,
) -> ComImplementationDescriptor:
    if handlers is None or isinstance(handlers, (bool, int, float, str, bytes, bytearray, memoryview, list, tuple, set)):
        raise TypeError(f"{class_name} implementation handlers must be a handler object or mapping")
    by_slot: dict[
        int,
        tuple[
            Callable[..., Any],
            int,
            int,
            Callable[[tuple[DynComValue, ...]], list[Any]] | None,
            Callable[[Any], Any] | None,
        ],
    ] = {}
    for slot, name, conv, output_count, unwrap_args, wrap_result in specs:
        bound = _extract_sink_handler(handlers, name, class_name)
        by_slot[slot] = (bound, conv, output_count, unwrap_args, wrap_result)

    def _dispatch(vtable_index: int, *args: DynComValue) -> Any:
        entry = by_slot.get(vtable_index)
        if entry is None:
            raise LookupError(f"Unexpected COM sink vtable index {vtable_index}")
        bound, conv, output_count, unwrap_args, wrap_result = entry
        call_args = unwrap_args(args) if unwrap_args is not None else []
        result: Any = bound(*call_args)
        _reject_awaitable_result(result)
        if conv == 0:
            if output_count == 0:
                return 0 if result is None else _normalize_hresult_int(result)
            if output_count == 1:
                assert wrap_result is not None
                if isinstance(result, tuple):
                    pair = cast(tuple[object, ...], result)
                    if len(pair) != 2:
                        raise TypeError("COM sink handler tuple must be (hresult, value)")
                    hr = _normalize_hresult_int(cast(SupportsIndex, pair[0]))
                    if hr < 0:
                        return hr
                    return (hr, wrap_result(pair[1]))
                return (0, wrap_result(result))
            assert wrap_result is not None
            values: Any
            if isinstance(result, Mapping):
                result_map = cast(Mapping[object, object], result)
                if "hresult" in result_map:
                    hr = _normalize_hresult_int(cast(SupportsIndex, result_map["hresult"]))
                    if hr < 0:
                        return hr
                    values = result_map.get("values")
                else:
                    hr = 0
                    values = result_map
            else:
                hr = 0
                values = result
            if not isinstance(values, (tuple, list)):
                raise TypeError(f"COM sink handler must return {output_count} output values")
            seq = cast(Sequence[Any], values)
            if len(seq) != output_count:
                raise TypeError(f"COM sink handler must return {output_count} output values")
            return (hr, *wrap_result(seq))
        if conv == 1:
            if output_count == 0:
                return _normalize_hresult_int(result)
            assert wrap_result is not None
            expected = output_count + 1
            if not isinstance(result, (tuple, list)):
                raise TypeError(
                    f"COM sink semantic HRESULT handler must return {expected} values"
                )
            seq = cast(Sequence[Any], result)
            if len(seq) != expected:
                raise TypeError(
                    f"COM sink semantic HRESULT handler must return {expected} values"
                )
            hr = _normalize_hresult_int(seq[0])
            if hr < 0:
                return hr
            return (hr, *wrap_result(seq))
        if conv == 2:
            if output_count == 0:
                if result is not None:
                    raise TypeError("COM sink void handler must return None")
                return None
            assert wrap_result is not None
            if output_count == 1:
                return (wrap_result(result),)
            if not isinstance(result, (tuple, list)):
                raise TypeError(
                    f"COM sink void handler must return {output_count} output values"
                )
            seq = cast(Sequence[Any], result)
            if len(seq) != output_count:
                raise TypeError(
                    f"COM sink void handler must return {output_count} output values"
                )
            return tuple(wrap_result(seq))
        assert wrap_result is not None
        if output_count == 0:
            return wrap_result(result)
        expected = output_count + 1
        if not isinstance(result, (tuple, list)):
            raise TypeError(
                f"COM sink direct-return handler must return {expected} values"
            )
        seq = cast(Sequence[Any], result)
        if len(seq) != expected:
            raise TypeError(
                f"COM sink direct-return handler must return {expected} values"
            )
        return tuple(wrap_result(seq))

    return descriptor_type(lazy_iface.get(), iid, _dispatch)


def implement_com(
    descriptor_type: type[ComImplementationDescriptor],
    cls: type[_T],
    iid: WinGUID,
    handlers: object,
    additional: tuple[ComImplementationDescriptor, ...],
) -> _T:
    primary: ComImplementationDescriptor = cast(Any, cls).implementation(handlers)
    handle: DynComSinkHandle
    if not additional:
        handle = create_sink_handle(primary.interface_type, primary.dispatch)
        try:
            obj = handle.to_value()
            handle.release()
        except BaseException:
            handle.dispose()
            raise
    else:
        implementations: tuple[Any, ...] = (primary, *additional)
        by_iid: dict[str, ComImplementationDescriptor] = {}
        validated: list[ComImplementationDescriptor] = []
        for implementation in implementations:
            if not isinstance(implementation, descriptor_type):
                raise TypeError("Invalid generated COM implementation descriptor")
            key = implementation.iid.lower()
            if key in by_iid:
                raise TypeError(f"Duplicate COM implementation IID {implementation.iid}")
            by_iid[key] = implementation
            validated.append(implementation)

        def _dispatch(iid_str: str, vtable_index: int, *args: DynComValue) -> Any:
            implementation = by_iid.get(iid_str.lower())
            if implementation is None:
                raise LookupError(f"Unexpected COM implementation IID {iid_str}")
            return implementation.dispatch(vtable_index, *args)

        handle = create_object_handle(
            [impl.interface_type for impl in validated],
            _dispatch,
        )
        try:
            identity = handle.to_value()
            try:
                obj = identity.cast(iid)
            finally:
                identity.release()
            handle.release()
        except BaseException:
            handle.dispose()
            raise

    try:
        wrapper = cast(Any, cls)._from_com_native(obj)
        setattr(wrapper, "_sink", handle)
        return cast(_T, wrapper)
    except BaseException:
        obj.release()
        handle.dispose()
        raise


def activate_audio_interface_projected(
    descriptor: str,
    device_interface_path: str,
    interface_cls: type[_T],
) -> asyncio.Future[_T]:
    iid = projection_iid(interface_cls)
    raw_fut = DynComAsync.activate_audio_interface(descriptor, device_interface_path, iid)
    try:
        out_fut: asyncio.Future[_T] = raw_fut.get_loop().create_future()
    except BaseException:
        if not raw_fut.done():
            raw_fut.cancel()
        raise

    def _on_raw_done(completed: asyncio.Future[DynComValue]) -> None:
        if out_fut.done():
            if not completed.cancelled():
                exc = completed.exception()
                if exc is None:
                    completed.result().release()
            return
        if completed.cancelled():
            out_fut.cancel()
            return
        exc = completed.exception()
        if exc is not None:
            out_fut.set_exception(exc)
            return
        raw = completed.result()
        try:
            projected = project_as(raw, interface_cls)
        except BaseException as proj_exc:
            out_fut.set_exception(proj_exc)
        else:
            out_fut.set_result(projected)
        finally:
            raw.release()

    def _on_out_done(done_fut: asyncio.Future[_T]) -> None:
        if done_fut.cancelled() and not raw_fut.done():
            raw_fut.cancel()

    raw_fut.add_done_callback(_on_raw_done)
    out_fut.add_done_callback(_on_out_done)
    return out_fut
