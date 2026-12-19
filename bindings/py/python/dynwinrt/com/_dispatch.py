# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Late-bound Automation over the COM-local IDispatch contracts."""

from __future__ import annotations

from contextlib import ExitStack
from struct import unpack
from types import TracebackType
from typing import Protocol, TypeAlias

from dynwinrt import DynWinRTValue
from . import DynComDispatchParams, DynComSafeArray, DynComVariant
from .abi import DynComInterface, DynComMethodSig, DynComType, DynComValue

_IID = "00020400-0000-0000-c000-000000000046"
_NULL = "00000000-0000-0000-0000-000000000000"
_METHOD, _GET, _PUT, _PUT_REF = 1, 2, 4, 8
_DISPID_PROPERTYPUT = -3


class _Projected(Protocol):
    @property
    def _obj(self) -> DynComValue | DynWinRTValue: ...


_Source: TypeAlias = DynComValue | DynWinRTValue | _Projected
_Argument: TypeAlias = _Source | DynComVariant | DynComSafeArray | str | int | float | None


_dispatch: DynComInterface | None = None


def _interface() -> DynComInterface:
    global _dispatch
    if _dispatch is not None:
        return _dispatch
    _dispatch = (
        DynComInterface.register_iunknown("Windows.Win32.System.Com.IDispatch", _IID)
        .add_method_at(
            5, "GetIDsOfNames",
            DynComMethodSig()
            .add_in(DynComType.refiid())
            .add_input_string_array(2, wide=True)
            .add_in(DynComType.u32())
            .add_in(DynComType.u32())
            .add_caller_output_buffer(DynComType.i32(), 2),
        )
        .add_method_at(
            6, "Invoke",
            DynComMethodSig()
            .add_in(DynComType.i32())
            .add_in(DynComType.refiid())
            .add_in(DynComType.u32())
            .add_in(DynComType.u16())
            .add_in(DynComType.dispatch_params())
            .add_optional_out(DynComType.variant())
            .add_optional_out(DynComType.excep_info())
            .add_optional_out(DynComType.u32())
            .capture_dispatch_invoke_hresult(),
        )
    )
    return _dispatch


def _source(stack: ExitStack, value: _Source) -> DynComValue:
    obj = value if isinstance(value, (DynComValue, DynWinRTValue)) else getattr(value, "_obj", None)
    if isinstance(obj, DynWinRTValue):
        return stack.enter_context(DynComValue.from_winrt_value(obj))
    if not isinstance(obj, DynComValue):
        raise TypeError("Expected a managed COM value or generated interface")
    return obj


def _box(stack: ExitStack, value: _Argument) -> DynComVariant:
    if isinstance(value, DynComVariant):
        return value
    if value is None:
        variant = DynComVariant.empty()
    elif isinstance(value, bool):
        variant = DynComVariant.from_bool(value)
    elif isinstance(value, int):
        variant = DynComVariant.from_i32(value)
    elif isinstance(value, float):
        variant = DynComVariant.from_f64(value)
    elif isinstance(value, str):
        variant = DynComVariant.from_bstr(value)
    elif isinstance(value, DynComSafeArray):
        variant = DynComVariant.from_safe_array(value)
    elif isinstance(value, DynComDispatch):
        variant = DynComVariant.from_dispatch(value._obj)
    else:
        variant = DynComVariant.from_unknown(_source(stack, value))
    return stack.enter_context(variant)


class DynComDispatch:
    """Own an independent IDispatch view. Callers own returned variants."""

    def __init__(self, value: _Source) -> None:
        with ExitStack() as stack:
            self._obj = _source(stack, value).cast(_IID)

    def release(self) -> None:
        self._obj.release()

    close = release

    def __enter__(self) -> DynComDispatch:
        self._obj.__enter__()
        return self

    def __exit__(self, exc_type: type[BaseException] | None, exc_value: BaseException | None,
                 traceback: TracebackType | None) -> None:
        self.release()

    def get_disp_id(self, name: str) -> int:
        if "\0" in name:
            raise ValueError("IDispatch names cannot contain NUL")
        with ExitStack() as stack:
            own = stack.enter_context
            result = _interface().method(5).invoke(self._obj, [
                own(DynComValue.from_refiid(_NULL)),
                own(DynComValue.from_wide_string_array([name])),
                own(DynComValue.from_u32(0)),
                own(DynComValue.from_caller_output_buffer(DynComType.i32(), 1)),
            ])
            if result is None:
                raise RuntimeError("IDispatch::GetIDsOfNames returned no DISPID")
            return int(unpack("<i", own(result).to_bytes())[0])

    def _invoke(self, name: str, flags: int, args: tuple[_Argument, ...]) -> DynComVariant | None:
        with ExitStack() as rollback:
            pending = self._invoke_scoped(rollback, name, flags, args)
            rollback.pop_all()
            return pending

    def _invoke_scoped(
        self, rollback: ExitStack, name: str, flags: int, args: tuple[_Argument, ...]
    ) -> DynComVariant | None:
        dispid = self.get_disp_id(name)
        writing = flags in (_PUT, _PUT_REF)
        with ExitStack() as stack:
            own = stack.enter_context
            variants = [_box(stack, arg) for arg in args]
            params = own(DynComDispatchParams(variants, [_DISPID_PROPERTYPUT] if writing else []))
            result = own(_interface().method(6).invoke_dispatch(self._obj, [
                own(DynComValue.from_i32(dispid)),
                own(DynComValue.from_refiid(_NULL)),
                own(DynComValue.from_u32(0)),
                own(DynComValue.from_u16(flags)),
                own(DynComValue.from_dispatch_params(params)),
                own(DynComValue.from_bool(not writing)),
                own(DynComValue.from_bool(True)),
                own(DynComValue.from_bool(True)),
            ]))
            try:
                result.raise_for_hresult()
            except OSError as error:
                info = result.take_excep_info()
                if info is not None:
                    own(info)
                error.__dict__.update(
                    hresult=result.hresult, arg_err=result.arg_err,
                    finalization_error=result.finalization_error,
                    excep_info=None if info is None else dict(
                        code=info.code, source=info.source, description=info.description,
                        help_file=info.help_file, help_context=info.help_context, scode=info.scode,
                    ),
                )
                raise
            pending = None if writing else result.take_result()
            if pending is not None:
                rollback.callback(pending.release)
            return pending

    def call(self, name: str, *args: _Argument) -> DynComVariant | None:
        return self._invoke(name, _METHOD, args)

    def get(self, name: str, *args: _Argument) -> DynComVariant | None:
        return self._invoke(name, _GET, args)

    def put(self, name: str, value: _Argument, *index_args: _Argument) -> None:
        # DISPPARAMS reverses natural order, putting the named value first.
        self._invoke(name, _PUT, (*index_args, value))

    def put_ref(self, name: str, value: _Argument, *index_args: _Argument) -> None:
        self._invoke(name, _PUT_REF, (*index_args, value))
