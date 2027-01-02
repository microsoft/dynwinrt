// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

use pyo3::prelude::*;

#[cfg(Py_LIMITED_API)]
mod abi3;
mod array_buffer;
mod async_runtime;
mod com;
mod com_automation;
mod com_borrowed;
mod com_completion;
mod com_input;
mod com_raw;
mod com_resources;
mod com_sink;
mod com_structs;
mod com_value;
mod delegate_method;
mod diagnostics;
mod errors;
mod implementation;
mod interop;
mod object_value;
mod runtime;
mod tracking;
mod utf16;
mod values;
mod win32;
mod win32_callback;
mod win32_error;
mod win32_io;
mod win32_message_window;
mod win32_subsystem;
#[cfg(feature = "test-hooks")]
mod winui_test_hooks;

#[pymodule(gil_used = false)]
mod dynwinrt {
    use pyo3::prelude::*;
    use windows::core::Interface;

    #[pymodule_init]
    pub(super) fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
        // CPython 3.11 can run this initializer in a subinterpreter. Reject it
        // before publishing callbacks or initializing process-wide Python state.
        if !super::runtime::is_main_interpreter(m.py())? {
            return Err(pyo3::exceptions::PyImportError::new_err(
                "dynwinrt does not support Python subinterpreters",
            ));
        }
        m.add_function(wrap_pyfunction!(
            super::diagnostics::_get_runtime_diagnostics,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(super::errors::_inspect_error, m)?)?;
        m.add_function(wrap_pyfunction!(
            super::errors::_dynwinrt_mark_cancelled,
            m
        )?)?;
        // Register Rust weakref tracking classes before defining ProjectedLifetimeScope.
        m.add_class::<super::tracking::NativeWeakRegistry>()?;
        m.add_class::<super::tracking::ApartmentRegistryView>()?;
        m.add_function(wrap_pyfunction!(super::tracking::release_projected, m)?)?;
        m.add_function(wrap_pyfunction!(
            super::tracking::_dynwinrt_apartment_registry,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::tracking::_dynwinrt_drain_apartment_owners_native,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::tracking::_dynwinrt_track_native,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::tracking::_dynwinrt_track_apartment_callback_copy,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::tracking::_dynwinrt_track_projected,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::tracking::_dynwinrt_cache_projected,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::tracking::_dynwinrt_projected_from_native,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::tracking::_dynwinrt_projected_from_native_exact,
            m
        )?)?;

        m.py().run(
            c"
_asyncio_mod = None

def _get_asyncio():
    global _asyncio_mod
    mod = _asyncio_mod
    if mod is None:
        import asyncio as mod
        _asyncio_mod = mod
    return mod

from collections.abc import (
    Coroutine as _Coroutine,
    Iterable as _Iterable,
    Iterator as _Iterator,
    ItemsView as _ItemsView,
    KeysView as _KeysView,
    Mapping as _Mapping,
    MappingView as _MappingView,
    MutableMapping as _MutableMapping,
    MutableSequence as _MutableSequence,
    Sequence as _Sequence,
    ValuesView as _ValuesView,
)
from datetime import datetime as _datetime, timedelta as _timedelta, timezone as _timezone
from contextvars import ContextVar as _ContextVar, copy_context as _copy_context
from enum import IntEnum as _IntEnum
from operator import index as _index
from threading import current_thread as _thread_current_thread
from sys import modules as _sys_modules
from types import MappingProxyType as _MappingProxyType, TracebackType as _TracebackType
from typing import Any as _Any, Awaitable as _Awaitable, Callable as _Callable
from typing import Protocol as _Protocol, TypeVar as _TypeVar
from uuid import UUID as _UUID
from weakref import finalize as _weakref_finalize

_T = _TypeVar('_T', covariant=True)
_P = _TypeVar('_P', covariant=True)
_WINRT_EPOCH = _datetime(1601, 1, 1, tzinfo=_timezone.utc)
_WINRT_EPOCH_NAIVE = _datetime(1601, 1, 1)
_WINRT_I64_MIN = -(1 << 63)
_WINRT_I64_MAX = (1 << 63) - 1
_WINRT_MIN_DATETIME_TICKS = -504_911_232_000_000_000
_WINRT_MAX_DATETIME_WHOLE_TICKS = 2_650_467_743_999_999_990
_WINRT_MAX_DATETIME_TICKS = 2_650_467_743_999_999_999
_WINRT_MAX_TZ_OFFSET_TICKS = 863_999_999_990

class AsyncStatus(_IntEnum):
    Started = 0
    Completed = 1
    Canceled = 2
    Error = 3

class WinRTAsync(_Awaitable[_T], _Protocol[_T]):
    @property
    def id(self) -> int: ...
    @property
    def status(self) -> AsyncStatus: ...
    @property
    def error_code(self) -> int: ...
    def wait(self) -> _T: ...
    def cancel(self) -> None: ...
    def release(self) -> None: ...

class WinRTAsyncWithProgress(WinRTAsync[_T], _Protocol[_T, _P]):
    def progress(self, callback: _Callable[[_P], object]) -> None: ...

class WinRTCoroutine(WinRTAsync[_T], _Coroutine[_Any, _Any, _T]):
    def wait_terminal(self, timeout: float | None = None) -> bool: ...

class WinRTCoroutineWithProgress(
    WinRTAsyncWithProgress[_T, _P],
    WinRTCoroutine[_T],
):
    pass

_active_projected_lifetime_scope = _ContextVar(
    'dynwinrt_active_projected_lifetime_scope',
    default=None,
)

def _dynwinrt_drain_apartment_owners():
    return _dynwinrt_drain_apartment_owners_native()

def _dynwinrt_release_owned_native(native):
    release_owner = getattr(native, '_release_apartment_owner', None)
    if release_owner is None:
        native.release()
    else:
        release_owner()

def _dynwinrt_release_scoped_native(native):
    release_owner = getattr(native, '_release_scope_owner', None)
    if release_owner is None:
        _dynwinrt_release_owned_native(native)
    else:
        release_owner()

def _dynwinrt_projected_native_values(value):
    native_values = []
    seen = set()
    for attribute in (
        '_obj',
        '_collection_obj',
        '_observable_obj',
        '_element_factory_implementation',
    ):
        native = getattr(value, attribute, None)
        if native is None or id(native) in seen:
            continue
        if callable(getattr(native, 'release', None)):
            seen.add(id(native))
            native_values.append(native)
    if not native_values and callable(getattr(value, 'release', None)):
        native_values.append(value)
    return native_values

def _dynwinrt_projection_scope_token():
    scope = _active_projected_lifetime_scope.get()
    if scope is None or not scope._active or scope._disposed:
        return None
    if isinstance(scope._native_refs, _NativeWeakRegistry):
        return scope._native_refs._get_projection_token()
    token = getattr(scope, '_projection_cache_token', None)
    if token is None:
        token = _dynwinrt_next_scope_serial()
        scope._projection_cache_token = token
    return token

class ProjectedLifetimeScope:
    def __init__(self):
        self._scope_id = _dynwinrt_next_scope_serial()
        self._registry = {}
        self._native_refs = _NativeWeakRegistry(self._scope_id)
        self._token = None
        self._owner_thread = None
        self._active = False
        self._scope_finalizer = None
        self._disposed = False
        self._retry_pending = False
        self._projection_cache_token = None

    @property
    def disposed(self):
        return self._disposed

    def _require_owner_thread(self, operation):
        if (
            self._owner_thread is not None
            and _thread_current_thread() is not self._owner_thread
        ):
            raise RuntimeError(
                f'Cannot {operation} a projection lifetime scope from a different '
                'thread. Worker threads must use their own '
                '`with projected_lifetime_scope():` (and `RoApartment(...)` when '
                'using an explicit apartment).'
            )

    def __enter__(self):
        self._require_owner_thread('enter')
        if self._disposed:
            raise RuntimeError('Cannot enter a disposed projection lifetime scope.')
        if self._active:
            raise RuntimeError('The projection lifetime scope is already active.')
        self._owner_thread = _thread_current_thread()
        self._token = _active_projected_lifetime_scope.set(self)
        self._active = True
        self._native_refs._set_entered()
        finalizer = _weakref_finalize(self, _dynwinrt_scope_exited)
        finalizer.atexit = False
        self._scope_finalizer = finalizer
        _dynwinrt_scope_entered()
        return self

    def __exit__(self, exc_type, exc_value, traceback):
        try:
            self.close()
        except BaseException as cleanup_error:
            if exc_value is not None:
                _dynwinrt_append_exception_cause(exc_value, cleanup_error)
                raise exc_value.with_traceback(traceback)
            raise
        return False

    def track(self, value, type_name=None):
        self._require_owner_thread('track values in')
        if not self._active or self._disposed:
            raise RuntimeError('Cannot track values in an inactive projection lifetime scope.')
        for native in _dynwinrt_projected_native_values(value):
            self._native_refs.pop(id(native), None)
            self._registry.setdefault(id(native), (native, type_name))
            register_scope = getattr(native, '_register_lifetime_scope', None)
            if register_scope is not None:
                register_scope(self._scope_id)
        return value

    def track_native(self, value):
        self._require_owner_thread('track values in')
        if not self._active or self._disposed:
            raise RuntimeError('Cannot track values in an inactive projection lifetime scope.')
        if id(value) not in self._registry:
            self._native_refs[id(value)] = value
        register_scope = getattr(value, '_register_lifetime_scope', None)
        if register_scope is not None:
            register_scope(self._scope_id)
        return value

    def close(self):
        self._require_owner_thread('close')
        if self._disposed:
            return
        if not self._active:
            if not self._retry_pending:
                raise RuntimeError('Cannot close a projection lifetime scope before entering it.')
        elif _active_projected_lifetime_scope.get() is not self:
            raise RuntimeError('Projection lifetime scopes must be closed in LIFO order.')
        else:
            _active_projected_lifetime_scope.reset(self._token)
            self._token = None
            self._active = False
            self._native_refs._set_inactive()
            finalizer = self._scope_finalizer
            self._scope_finalizer = None
            if finalizer is not None and finalizer.detach() is not None:
                _dynwinrt_scope_exited()

        try:
            _dynwinrt_drain_scope_cancelled(self._scope_id)
        except Exception:
            self._retry_pending = True
            raise

        for native, _ in self._registry.values():
            check = getattr(native, '_check_scope_release', None)
            if check is None:
                check = getattr(native, '_check_apartment_release', None)
            if check is not None:
                try:
                    check()
                except Exception:
                    self._retry_pending = True
                    raise
        try:
            self._native_refs._check_all_scope_release()
        except Exception:
            self._retry_pending = True
            raise

        first_error = None
        for key, (native, _) in reversed(list(self._registry.items())):
            try:
                _dynwinrt_release_scoped_native(native)
                del self._registry[key]
            except BaseException as error:
                if first_error is None:
                    first_error = error
        try:
            self._native_refs._drain_scope_release()
        except BaseException as error:
            if first_error is None:
                first_error = error
        if first_error is not None:
            self._retry_pending = True
            raise first_error

        self._token = None
        self._active = False
        self._retry_pending = False
        self._native_refs._set_disposed()
        self._disposed = True

def _dynwinrt_append_exception_cause(error, cleanup_error):
    current = error
    seen = set()
    while current.__cause__ is not None and id(current) not in seen:
        seen.add(id(current))
        current = current.__cause__
    if id(current) not in seen and current is not cleanup_error:
        current.__cause__ = cleanup_error
        current.__suppress_context__ = True

def projected_lifetime_scope():
    return ProjectedLifetimeScope()

def _dynwinrt_wrap_delegate_callback(callback):
    context = _copy_context()
    owner_thread = _thread_current_thread()

    def invoke(*args):
        callback_context = context.copy()
        if _thread_current_thread() is owner_thread:
            return callback_context.run(callback, *args)

        def invoke_foreign_thread():
            token = _active_projected_lifetime_scope.set(None)
            try:
                return callback(*args)
            finally:
                _active_projected_lifetime_scope.reset(token)

        return callback_context.run(invoke_foreign_thread)

    return invoke

def project_as(value, wrapper_type):
    '''Borrow a projected value and expose it as a generated runtime class.

    The input remains valid. The returned wrapper owns its QueryInterface
    result and participates in the active projected lifetime scope.
    '''
    source = getattr(value, '_obj', value)
    if not isinstance(source, DynWinRTValue):
        raise TypeError('project_as requires a DynWinRTValue or projected wrapper.')
    if getattr(wrapper_type, '_dynwinrt_interface_type', False):
        raise TypeError(
            'project_as only accepts generated runtime classes; use '
            'Interface.from_value(raw) or wrapper.as_interface(Interface).'
        )
    if not (
        getattr(wrapper_type, '_dynwinrt_runtime_class_type', False)
        or getattr(wrapper_type, '_dynwinrt_projectable_class_type', False)
    ):
        raise TypeError('project_as requires a generated runtime class type.')
    projector = getattr(wrapper_type, '_from_native', None)
    if not callable(projector):
        raise TypeError('project_as requires a generated runtime class type.')
    borrowed = source.cast(
        WinGUID.parse('00000000-0000-0000-c000-000000000046')
    )
    try:
        projected = projector(borrowed)
    except BaseException:
        borrowed.release()
        raise
    if not _dynwinrt_projected_native_values(projected):
        borrowed.release()
        raise TypeError('The generated type returned an invalid projection.')
    return projected

def _dynwinrt_guid(value):
    if isinstance(value, WinGUID):
        return value
    if not isinstance(value, _UUID):
        raise TypeError('requires uuid.UUID object')
    return WinGUID.parse(str(value))

def _dynwinrt_uuid(value):
    return _UUID(value.to_string())

def _dynwinrt_check_i64(value, label):
    if isinstance(value, bool):
        raise TypeError(f'WinRT {label} ticks require an int, not bool')
    try:
        ticks = _index(value)
    except TypeError:
        raise TypeError(
            f'WinRT {label} ticks require an int, not {type(value).__name__}'
        ) from None
    if ticks < _WINRT_I64_MIN or ticks > _WINRT_I64_MAX:
        raise OverflowError(
            f'{ticks} is out of range for WinRT {label} ({_WINRT_I64_MIN}..{_WINRT_I64_MAX})'
        )
    return ticks

def _dynwinrt_ticks_to_microseconds(value):
    return value // 10 if value >= 0 else -((-value) // 10)

_timedelta_days = _timedelta.days.__get__
_timedelta_seconds = _timedelta.seconds.__get__
_timedelta_microseconds = _timedelta.microseconds.__get__

def _dynwinrt_raw_timedelta_ticks(value):
    return (
        (_timedelta_days(value) * 86400 + _timedelta_seconds(value)) * 1_000_000
        + _timedelta_microseconds(value)
    ) * 10

def _dynwinrt_span_ticks(value):
    value_type = type(value)
    if issubclass(value_type, WinRTTimeSpan):
        return value._duration
    if issubclass(value_type, _timedelta):
        return _dynwinrt_raw_timedelta_ticks(value)
    return None

def _dynwinrt_divide_and_round(a, b):
    q, r = divmod(a, b)
    r *= 2
    greater_than_half = r > b if b > 0 else r < b
    if greater_than_half or (r == b and q % 2 == 1):
        q += 1
    return q

def _dynwinrt_datetime_diff_result(ticks):
    if _WINRT_I64_MIN <= ticks <= _WINRT_I64_MAX:
        return _dynwinrt_ticks_to_timedelta(ticks)
    return _timedelta(microseconds=_dynwinrt_ticks_to_microseconds(ticks))

_datetime_year = _datetime.year.__get__
_datetime_month = _datetime.month.__get__
_datetime_day = _datetime.day.__get__
_datetime_hour = _datetime.hour.__get__
_datetime_minute = _datetime.minute.__get__
_datetime_second = _datetime.second.__get__
_datetime_microsecond = _datetime.microsecond.__get__
_datetime_tzinfo = _datetime.tzinfo.__get__
_datetime_fold = _datetime.fold.__get__
_datetime_utcoffset = _datetime.utcoffset
_datetime_replace = _datetime.replace

def _dynwinrt_base_datetime_aware(value):
    if type(value) is _datetime:
        return value
    return _datetime(
        _datetime_year(value),
        _datetime_month(value),
        _datetime_day(value),
        _datetime_hour(value),
        _datetime_minute(value),
        _datetime_second(value),
        _datetime_microsecond(value),
        _datetime_tzinfo(value),
        fold=_datetime_fold(value),
    )

def _dynwinrt_raw_datetime_ticks(plain, offset):
    if not issubclass(type(offset), _timedelta):
        raise TypeError('utcoffset() must return a datetime.timedelta or None')
    return _dynwinrt_raw_timedelta_ticks(
        _datetime_replace(plain, tzinfo=None) - _WINRT_EPOCH_NAIVE
    ) - _dynwinrt_raw_timedelta_ticks(offset)

def _dynwinrt_is_fold_ambiguous(value):
    tz = _datetime_tzinfo(value)
    if tz is None or type(tz) is _timezone:
        return False
    plain = _dynwinrt_base_datetime_aware(value)
    off0 = _datetime_utcoffset(_datetime_replace(plain, fold=0))
    off1 = _datetime_utcoffset(_datetime_replace(plain, fold=1))
    if off0 is None or off1 is None:
        return off0 is not off1
    if not issubclass(type(off0), _timedelta) or not issubclass(type(off1), _timedelta):
        raise TypeError('utcoffset() must return a datetime.timedelta or None')
    return _dynwinrt_raw_timedelta_ticks(off0) != _dynwinrt_raw_timedelta_ticks(off1)

class WinRTTimeSpan(_timedelta):
    '''A ``datetime.timedelta`` subclass preserving exact signed 64-bit WinRT 100ns ticks.

    Arithmetic (``+``, ``-``, ``*``, ``/``, ``//``, ``%``, ``divmod``), unary operations
    (``+``, ``-``, ``abs``), comparisons, and ``total_seconds()`` on ``WinRTTimeSpan``
    stay tick-exact and raise ``OverflowError`` if a ``TimeSpan`` result exceeds signed
    64-bit ticks. Because CPython's ``datetime`` handles ``timedelta`` subclasses directly,
    use ``WinRTDateTime.from_datetime(dt) +/- ts`` (or ``.duration`` ticks) when exact
    100ns arithmetic with a plain ``datetime`` is needed. Unrelated third-party sibling
    subclasses of ``timedelta`` placed on the left-hand side of a comparison use
    CPython's inherited microsecond comparison without delegating to ``WinRTTimeSpan``.
    '''
    __slots__ = ('_duration',)

    def __new__(cls, duration=0):
        ticks = _dynwinrt_check_i64(duration, 'TimeSpan')
        obj = _timedelta.__new__(cls, microseconds=_dynwinrt_ticks_to_microseconds(ticks))
        obj._duration = ticks
        return obj

    @classmethod
    def from_ticks(cls, ticks):
        return cls(ticks)

    @classmethod
    def from_timedelta(cls, value):
        return cls(_dynwinrt_timedelta_to_ticks(value))

    @property
    def duration(self):
        return self._duration

    def total_seconds(self):
        return self._duration / 10_000_000

    def __add__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return _dynwinrt_ticks_to_timedelta(self._duration + other_ticks)

    def __radd__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return _dynwinrt_ticks_to_timedelta(other_ticks + self._duration)

    def __sub__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return _dynwinrt_ticks_to_timedelta(self._duration - other_ticks)

    def __rsub__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return _dynwinrt_ticks_to_timedelta(other_ticks - self._duration)

    def __mul__(self, other):
        other_type = type(other)
        if issubclass(other_type, int):
            return _dynwinrt_ticks_to_timedelta(self._duration * int.__index__(other))
        if issubclass(other_type, float):
            a, b = float.as_integer_ratio(other)
            return _dynwinrt_ticks_to_timedelta(_dynwinrt_divide_and_round(self._duration * a, b))
        return NotImplemented

    def __rmul__(self, other):
        return self.__mul__(other)

    def __truediv__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is not None:
            return self._duration / other_ticks
        other_type = type(other)
        if issubclass(other_type, int):
            return _dynwinrt_ticks_to_timedelta(
                _dynwinrt_divide_and_round(self._duration, int.__index__(other))
            )
        if issubclass(other_type, float):
            a, b = float.as_integer_ratio(other)
            return _dynwinrt_ticks_to_timedelta(
                _dynwinrt_divide_and_round(self._duration * b, a)
            )
        return NotImplemented

    def __rtruediv__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return other_ticks / self._duration

    def __floordiv__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is not None:
            return self._duration // other_ticks
        if issubclass(type(other), int):
            return _dynwinrt_ticks_to_timedelta(self._duration // int.__index__(other))
        return NotImplemented

    def __rfloordiv__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return other_ticks // self._duration

    def __mod__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return _dynwinrt_ticks_to_timedelta(self._duration % other_ticks)

    def __rmod__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return _dynwinrt_ticks_to_timedelta(other_ticks % self._duration)

    def __divmod__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        q, r = divmod(self._duration, other_ticks)
        return (q, _dynwinrt_ticks_to_timedelta(r))

    def __rdivmod__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        q, r = divmod(other_ticks, self._duration)
        return (q, _dynwinrt_ticks_to_timedelta(r))

    def __neg__(self):
        return _dynwinrt_ticks_to_timedelta(-self._duration)

    def __pos__(self):
        return _dynwinrt_ticks_to_timedelta(self._duration)

    def __abs__(self):
        return _dynwinrt_ticks_to_timedelta(abs(self._duration))

    def __bool__(self):
        return self._duration != 0

    def __eq__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return self._duration == other_ticks

    def __ne__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return self._duration != other_ticks

    def __lt__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return self._duration < other_ticks

    def __le__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return self._duration <= other_ticks

    def __gt__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return self._duration > other_ticks

    def __ge__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return self._duration >= other_ticks

    def __hash__(self):
        if self._duration % 10 == 0:
            return _timedelta.__hash__(self)
        return hash(('WinRTTimeSpan', self._duration))

    def __repr__(self):
        return f'WinRTTimeSpan({self._duration})'

    def __reduce__(self):
        return (type(self), (self._duration,))

    def __reduce_ex__(self, protocol, /):
        return (type(self), (self._duration,))

WinRTTimeSpan.MIN = WinRTTimeSpan(_WINRT_I64_MIN)
WinRTTimeSpan.MAX = WinRTTimeSpan(_WINRT_I64_MAX)

class WinRTDateTime(_datetime):
    '''A UTC ``datetime.datetime`` subclass preserving exact signed 64-bit WinRT 100ns ticks.

    Represents sub-microsecond timestamps and out-of-range WinRT ``DateTime`` sentinels
    (outside Python years ``1..9999``). Use ``WinRTDateTime.from_datetime(dt) +/- ts`` for
    tick-exact 100ns arithmetic with ``WinRTTimeSpan``. Unrelated third-party sibling
    subclasses of ``datetime`` placed on the left-hand side of a comparison use
    CPython's inherited microsecond comparison without delegating to ``WinRTDateTime``.
    '''
    __slots__ = ('_universal_time', '_out_of_range')

    def __new__(cls, universal_time=0):
        ticks = _dynwinrt_check_i64(universal_time, 'DateTime')
        if ticks < _WINRT_MIN_DATETIME_TICKS:
            obj = _datetime.__new__(cls, 1, 1, 1, 0, 0, 0, 0, _timezone.utc)
            obj._universal_time = ticks
            obj._out_of_range = True
            return obj
        if ticks > _WINRT_MAX_DATETIME_TICKS:
            obj = _datetime.__new__(cls, 9999, 12, 31, 23, 59, 59, 999999, _timezone.utc)
            obj._universal_time = ticks
            obj._out_of_range = True
            return obj
        dt = _WINRT_EPOCH + _timedelta(microseconds=ticks // 10)
        obj = _datetime.__new__(
            cls,
            dt.year,
            dt.month,
            dt.day,
            dt.hour,
            dt.minute,
            dt.second,
            dt.microsecond,
            _timezone.utc,
        )
        obj._universal_time = ticks
        obj._out_of_range = False
        return obj

    @classmethod
    def from_ticks(cls, ticks):
        return cls(ticks)

    @classmethod
    def from_datetime(cls, value):
        return cls(_dynwinrt_datetime_to_ticks(value))

    @property
    def universal_time(self):
        return self._universal_time

    @property
    def out_of_range(self):
        return self._out_of_range

    def _compare_pair(self, other):
        other_type = type(other)
        if not issubclass(other_type, _datetime):
            return None
        if issubclass(other_type, WinRTDateTime):
            return (self._universal_time, other._universal_time)
        plain = _dynwinrt_base_datetime_aware(other)
        offset = _datetime_utcoffset(plain)
        if offset is None:
            return 'naive'
        return (self._universal_time, _dynwinrt_raw_datetime_ticks(plain, offset))

    def __eq__(self, other):
        other_type = type(other)
        if not issubclass(other_type, _datetime):
            return NotImplemented
        if issubclass(other_type, WinRTDateTime):
            return self._universal_time == other._universal_time
        plain = _dynwinrt_base_datetime_aware(other)
        offset = _datetime_utcoffset(plain)
        if offset is None:
            return False
        if self._universal_time != _dynwinrt_raw_datetime_ticks(plain, offset):
            return False
        if _dynwinrt_is_fold_ambiguous(plain):
            return False
        if other_type is not _datetime and type(_datetime_tzinfo(plain)) is not _timezone:
            ref = WinRTDateTime._plain_equivalent_datetime(self)
            if ref is None:
                return False
            try:
                return _datetime.__eq__(ref, other) is True
            except Exception:
                return False
        return True

    def __ne__(self, other):
        result = self.__eq__(other)
        return NotImplemented if result is NotImplemented else not result

    def __lt__(self, other):
        pair = self._compare_pair(other)
        if pair is None:
            return NotImplemented
        if pair == 'naive':
            raise TypeError(\"can't compare offset-naive and offset-aware datetimes\")
        return pair[0] < pair[1]

    def __le__(self, other):
        pair = self._compare_pair(other)
        if pair is None:
            return NotImplemented
        if pair == 'naive':
            raise TypeError(\"can't compare offset-naive and offset-aware datetimes\")
        return pair[0] <= pair[1]

    def __gt__(self, other):
        pair = self._compare_pair(other)
        if pair is None:
            return NotImplemented
        if pair == 'naive':
            raise TypeError(\"can't compare offset-naive and offset-aware datetimes\")
        return pair[0] > pair[1]

    def __ge__(self, other):
        pair = self._compare_pair(other)
        if pair is None:
            return NotImplemented
        if pair == 'naive':
            raise TypeError(\"can't compare offset-naive and offset-aware datetimes\")
        return pair[0] >= pair[1]

    def _plain_equivalent_datetime(self):
        ticks = self._universal_time
        if ticks % 10 != 0:
            return None
        if self._out_of_range:
            if _WINRT_MIN_DATETIME_TICKS - _WINRT_MAX_TZ_OFFSET_TICKS <= ticks < _WINRT_MIN_DATETIME_TICKS:
                offset = _timedelta(microseconds=(_WINRT_MIN_DATETIME_TICKS - ticks) // 10)
                return _datetime(1, 1, 1, 0, 0, 0, 0, tzinfo=_timezone(offset))
            if _WINRT_MAX_DATETIME_WHOLE_TICKS < ticks <= _WINRT_MAX_DATETIME_WHOLE_TICKS + _WINRT_MAX_TZ_OFFSET_TICKS:
                offset = -_timedelta(microseconds=(ticks - _WINRT_MAX_DATETIME_WHOLE_TICKS) // 10)
                return _datetime(9999, 12, 31, 23, 59, 59, 999999, tzinfo=_timezone(offset))
            return None
        return _datetime(
            _datetime_year(self),
            _datetime_month(self),
            _datetime_day(self),
            _datetime_hour(self),
            _datetime_minute(self),
            _datetime_second(self),
            _datetime_microsecond(self),
            _timezone.utc,
        )

    def __hash__(self):
        ticks = self._universal_time
        if ticks % 10 != 0:
            return hash(('WinRTDateTime', ticks))
        if self._out_of_range:
            ref = WinRTDateTime._plain_equivalent_datetime(self)
            if ref is not None:
                return _datetime.__hash__(ref)
            return hash(('WinRTDateTime', ticks))
        return _datetime.__hash__(self)

    def _plain_datetime(self):
        if self._out_of_range:
            raise OverflowError(
                f'WinRT DateTime value ({self._universal_time} ticks) is outside the range of datetime.datetime'
            )
        return _datetime(
            _datetime_year(self),
            _datetime_month(self),
            _datetime_day(self),
            _datetime_hour(self),
            _datetime_minute(self),
            _datetime_second(self),
            _datetime_microsecond(self),
            _timezone.utc,
        )

    def astimezone(self, tz=None):
        return self._plain_datetime().astimezone(tz)

    def replace(self, *args, **kwargs):
        return self._plain_datetime().replace(*args, **kwargs)

    def isoformat(self, sep='T', timespec='auto'):
        return self._plain_datetime().isoformat(sep, timespec)

    def __add__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is None:
            return NotImplemented
        return WinRTDateTime(self._universal_time + other_ticks)

    def __radd__(self, other):
        return self.__add__(other)

    def __sub__(self, other):
        other_ticks = _dynwinrt_span_ticks(other)
        if other_ticks is not None:
            return WinRTDateTime(self._universal_time - other_ticks)
        other_type = type(other)
        if issubclass(other_type, WinRTDateTime):
            return _dynwinrt_datetime_diff_result(self._universal_time - other._universal_time)
        if issubclass(other_type, _datetime):
            plain = _dynwinrt_base_datetime_aware(other)
            offset = _datetime_utcoffset(plain)
            if offset is None:
                raise TypeError(\"can't subtract offset-naive and offset-aware datetimes\")
            return _dynwinrt_datetime_diff_result(
                self._universal_time - _dynwinrt_raw_datetime_ticks(plain, offset)
            )
        return NotImplemented

    def __rsub__(self, other):
        other_type = type(other)
        if issubclass(other_type, WinRTDateTime):
            return _dynwinrt_datetime_diff_result(other._universal_time - self._universal_time)
        if issubclass(other_type, _datetime):
            plain = _dynwinrt_base_datetime_aware(other)
            offset = _datetime_utcoffset(plain)
            if offset is None:
                raise TypeError(\"can't subtract offset-naive and offset-aware datetimes\")
            return _dynwinrt_datetime_diff_result(
                _dynwinrt_raw_datetime_ticks(plain, offset) - self._universal_time
            )
        return NotImplemented

    def __repr__(self):
        return f'WinRTDateTime({self._universal_time})'

    def __str__(self):
        if self._out_of_range:
            return f'WinRTDateTime(universal_time={self._universal_time})'
        return _datetime.__str__(self)

    def __reduce__(self):
        return (type(self), (self._universal_time,))

    def __reduce_ex__(self, protocol, /):
        return (type(self), (self._universal_time,))

WinRTDateTime.MIN = WinRTDateTime(_WINRT_I64_MIN)
WinRTDateTime.MAX = WinRTDateTime(_WINRT_I64_MAX)

def _dynwinrt_datetime_to_ticks(value):
    value_type = type(value)
    if issubclass(value_type, WinRTDateTime):
        return value._universal_time
    if not issubclass(value_type, _datetime):
        raise TypeError('requires datetime.datetime object')
    plain = _dynwinrt_base_datetime_aware(value)
    offset = _datetime_utcoffset(plain)
    if offset is None:
        raise ValueError('requires a timezone-aware datetime.datetime object')
    ticks = _dynwinrt_raw_datetime_ticks(plain, offset)
    if ticks < _WINRT_I64_MIN or ticks > _WINRT_I64_MAX:
        raise OverflowError(f'{value!r} is out of range for WinRT DateTime')
    return ticks

def _dynwinrt_ticks_to_datetime(value):
    ticks = _dynwinrt_check_i64(value, 'DateTime')
    if ticks < _WINRT_MIN_DATETIME_TICKS or ticks > _WINRT_MAX_DATETIME_TICKS:
        return WinRTDateTime(ticks)
    if ticks % 10 != 0:
        return WinRTDateTime(ticks)
    return _WINRT_EPOCH + _timedelta(microseconds=ticks // 10)

def _dynwinrt_timedelta_to_ticks(value):
    value_type = type(value)
    if issubclass(value_type, WinRTTimeSpan):
        return value._duration
    if not issubclass(value_type, _timedelta):
        raise TypeError('requires datetime.timedelta object')
    ticks = _dynwinrt_raw_timedelta_ticks(value)
    if ticks < _WINRT_I64_MIN or ticks > _WINRT_I64_MAX:
        raise OverflowError(f'{value!r} is out of range for WinRT TimeSpan')
    return ticks

def _dynwinrt_ticks_to_timedelta(value):
    ticks = _dynwinrt_check_i64(value, 'TimeSpan')
    if ticks % 10 == 0:
        return _timedelta(microseconds=ticks // 10)
    return WinRTTimeSpan(ticks)

_WINRT_E_NOINTERFACE = -2147467262

def _dynwinrt_native_collection(value):
    raw = getattr(value, '_collection_obj', None)
    if isinstance(raw, DynWinRTValue):
        return raw
    raw = getattr(value, '_obj', None)
    if isinstance(raw, DynWinRTValue):
        return raw
    return None

def _dynwinrt_is_native_collection_wrapper(value):
    return isinstance(value, (_WinRTMappingMixin, _WinRTSequenceMixin, _WinRTIterableMixin, _WinRTIteratorMixin))

def _dynwinrt_nointerface_error():
    return OSError(0, 'No such interface supported', None, _WINRT_E_NOINTERFACE)

def _dynwinrt_copy_native_vector_or_fail(value, raw, wrap, element_type, read_only_view):
    from_iterator = isinstance(value, _WinRTIteratorMixin)
    copy = _dynwinrt_try_copy_native_iterator if from_iterator else _dynwinrt_try_copy_native_vector
    copied = copy(raw, element_type, read_only_view)
    if copied is not None:
        return copied
    get_types = getattr(type(value), '_dynwinrt_collection_types', None)
    if callable(get_types):
        src_types = get_types()
        if isinstance(src_types, tuple) and len(src_types) == 1 and isinstance(src_types[0], DynWinRTType):
            copied = _dynwinrt_try_copy_native_vector_from_source(
                raw, src_types[0], wrap, element_type, read_only_view, from_iterator=from_iterator
            )
            if copied is not None:
                return copied
        raise _dynwinrt_nointerface_error()
    if _dynwinrt_is_native_collection_wrapper(value):
        raise _dynwinrt_nointerface_error()
    return None

def _dynwinrt_copy_native_array_or_fail(value, raw, wrap, element_type):
    from_iterator = isinstance(value, _WinRTIteratorMixin)
    copied = _dynwinrt_try_copy_native_array(raw, element_type, from_iterator=from_iterator)
    if copied is not None:
        return copied
    get_types = getattr(type(value), '_dynwinrt_collection_types', None)
    if callable(get_types):
        src_types = get_types()
        if isinstance(src_types, tuple) and len(src_types) == 1 and isinstance(src_types[0], DynWinRTType):
            copied = _dynwinrt_try_copy_native_array_from_source(
                raw, src_types[0], wrap, element_type, from_iterator=from_iterator
            )
            if copied is not None:
                return copied
        raise _dynwinrt_nointerface_error()
    if _dynwinrt_is_native_collection_wrapper(value):
        raise _dynwinrt_nointerface_error()
    return None

def _dynwinrt_copy_native_map_keys_or_fail(value, raw, wrap, element_type, as_array, read_only_view):
    get_types = getattr(type(value), '_dynwinrt_collection_types', None)
    if callable(get_types):
        src_types = get_types()
        if (
            isinstance(src_types, tuple)
            and len(src_types) == 2
            and isinstance(src_types[0], DynWinRTType)
            and isinstance(src_types[1], DynWinRTType)
        ):
            copied = _dynwinrt_try_copy_native_map_keys_from_source(
                raw, src_types[0], src_types[1], wrap, element_type, as_array, read_only_view
            )
            if copied is not None:
                return copied
        raise _dynwinrt_nointerface_error()
    if _dynwinrt_is_native_collection_wrapper(value):
        raise _dynwinrt_nointerface_error()
    return None

def _dynwinrt_copy_native_map_or_fail(value, raw, wrap_key, wrap_value, key_type, value_type, read_only_view):
    copied = _dynwinrt_try_copy_native_map(raw, key_type, value_type, read_only_view)
    if copied is not None:
        return copied
    get_types = getattr(type(value), '_dynwinrt_collection_types', None)
    if callable(get_types):
        src_types = get_types()
        if (
            isinstance(src_types, tuple)
            and len(src_types) == 2
            and isinstance(src_types[0], DynWinRTType)
            and isinstance(src_types[1], DynWinRTType)
        ):
            copied = _dynwinrt_try_copy_native_map_from_source(
                raw, src_types[0], src_types[1], wrap_key, wrap_value, key_type, value_type, read_only_view
            )
            if copied is not None:
                return copied
        raise _dynwinrt_nointerface_error()
    if _dynwinrt_is_native_collection_wrapper(value):
        raise _dynwinrt_nointerface_error()
    return None

def _dynwinrt_array(value, wrap, element_type, bytes_like=False):
    if isinstance(value, DynWinRTArray):
        return value.to_value()
    if isinstance(value, DynWinRTValue):
        return value
    if bytes_like and isinstance(value, (bytes, bytearray, memoryview)):
        return _dynwinrt_bytes_array_value(value)
    if isinstance(value, _Mapping):
        raw = _dynwinrt_native_collection(value)
        if raw is not None:
            copied = _dynwinrt_copy_native_map_keys_or_fail(
                value, raw, wrap, element_type, True, False
            )
            if copied is not None:
                return copied
    elif isinstance(value, _Iterable) and not isinstance(value, (str, bytes, bytearray)):
        raw = _dynwinrt_native_collection(value)
        if raw is not None:
            copied = _dynwinrt_copy_native_array_or_fail(value, raw, wrap, element_type)
            if copied is not None:
                return copied
    return DynWinRTArray.from_values([wrap(item) for item in value], element_type).to_value()

def _dynwinrt_vector(value, wrap, element_type):
    if isinstance(value, DynWinRTValue):
        return value
    raw = getattr(value, '_obj', None)
    if isinstance(raw, DynWinRTValue):
        # Older projections also use this mutable path for IIterable inputs.
        if isinstance(value, _WinRTIteratorMixin) and not (raw.is_null() and not raw.is_released()):
            copied = _dynwinrt_try_copy_native_iterator(raw, element_type, False)
            if copied is None:
                raise _dynwinrt_nointerface_error()
            return copied
        return raw
    return DynWinRTValue.create_vector([wrap(item) for item in value], element_type)

def _dynwinrt_vector_view(value, wrap, element_type, target_iid):
    raw = _dynwinrt_native_collection(value)
    if raw is None and isinstance(value, DynWinRTValue):
        raw = value
    if raw is not None:
        if raw.is_null() and not raw.is_released():
            return raw
        try:
            cast_val = raw.cast(target_iid)
        except OSError as exc:
            if getattr(exc, 'winerror', None) == _WINRT_E_NOINTERFACE:
                if isinstance(value, _Mapping):
                    copied = _dynwinrt_copy_native_map_keys_or_fail(
                        value, raw, wrap, element_type, False, True
                    )
                    if copied is not None:
                        return copied
                elif isinstance(value, _Iterable) and not isinstance(value, (str, bytes, bytearray)):
                    copied = _dynwinrt_copy_native_vector_or_fail(
                        value, raw, wrap, element_type, True
                    )
                    if copied is not None:
                        return copied
                else:
                    raise
            else:
                raise
        else:
            cast_val.release()
            return raw
    return DynWinRTValue.create_vector_view([wrap(item) for item in value], element_type)

def _dynwinrt_new_vector(value, wrap, element_type):
    if isinstance(value, _Mapping):
        raw = _dynwinrt_native_collection(value)
        if raw is not None:
            copied = _dynwinrt_copy_native_map_keys_or_fail(
                value, raw, wrap, element_type, False, False
            )
            if copied is not None:
                return copied
    elif isinstance(value, _Iterable) and not isinstance(value, (str, bytes, bytearray)):
        raw = _dynwinrt_native_collection(value)
        if raw is not None:
            copied = _dynwinrt_copy_native_vector_or_fail(value, raw, wrap, element_type, False)
            if copied is not None:
                return copied
    return DynWinRTValue.create_vector([wrap(item) for item in value], element_type)

def _dynwinrt_map(value, wrap_key, wrap_value, key_type, value_type):
    raw = getattr(value, '_obj', value)
    if isinstance(raw, DynWinRTValue):
        return raw
    items = list(raw.items())
    return DynWinRTValue.create_map(
        [wrap_key(key) for key, _ in items],
        [wrap_value(item) for _, item in items],
        key_type,
        value_type,
    )

def _dynwinrt_new_map(value, wrap_key, wrap_value, key_type, value_type):
    if isinstance(value, _Mapping):
        raw = _dynwinrt_native_collection(value)
        if raw is not None:
            copied = _dynwinrt_copy_native_map_or_fail(
                value, raw, wrap_key, wrap_value, key_type, value_type, False
            )
            if copied is not None:
                return copied
    items = list(value.items())
    return DynWinRTValue.create_map(
        [wrap_key(key) for key, _ in items],
        [wrap_value(item) for _, item in items],
        key_type,
        value_type,
    )

def _dynwinrt_map_view(value, wrap_key, wrap_value, key_type, value_type, target_iid):
    raw = _dynwinrt_native_collection(value)
    if raw is None and isinstance(value, DynWinRTValue):
        raw = value
    if raw is not None:
        if raw.is_null() and not raw.is_released():
            return raw
        try:
            cast_val = raw.cast(target_iid)
        except OSError as exc:
            if (
                getattr(exc, 'winerror', None) == _WINRT_E_NOINTERFACE
                and isinstance(value, _Mapping)
            ):
                copied = _dynwinrt_copy_native_map_or_fail(
                    value, raw, wrap_key, wrap_value, key_type, value_type, True
                )
                if copied is not None:
                    return copied
            else:
                raise
        else:
            cast_val.release()
            return raw
    items = list(value.items())
    return DynWinRTValue.create_map_view(
        [wrap_key(key) for key, _ in items],
        [wrap_value(item) for _, item in items],
        key_type,
        value_type,
    )

def _dynwinrt_bind_overload(parameter_names, args, kwargs):
    if len(args) > len(parameter_names):
        return None
    bound = list(args)
    for name in parameter_names[len(args):]:
        if name not in kwargs:
            return None
        bound.append(kwargs[name])
    if len(kwargs) != len(parameter_names) - len(args):
        return None
    if any(name in kwargs for name in parameter_names[:len(args)]):
        return None
    return tuple(bound)

def _dynwinrt_normalize_index(value, length):
    value = _index(value)
    if value < 0:
        value += length
    if value < 0 or value >= length:
        raise IndexError('collection index out of range')
    return value

def _dynwinrt_preflight_non_null_collection(self, values):
    contract = getattr(type(self), '_dynwinrt_non_null_collection_contract', None)
    if contract is None:
        return None
    native = getattr(self, '_collection_obj', self._obj)
    if not native._matches_runtime_class(*contract):
        return None
    items = list(values)
    for item in items:
        raw = getattr(item, '_obj', item)
        if raw is None:
            raw = DynWinRTValue.null_value()
        if isinstance(raw, DynWinRTValue):
            native._validate_non_null_collection_input(raw, *contract)
    return items

_dynwinrt_no_collection_identity = object()

def _dynwinrt_collection_identity(value):
    if value is None:
        return None
    native = getattr(value, '_obj', value)
    if not isinstance(native, DynWinRTValue):
        return _dynwinrt_no_collection_identity
    # The probe checks lifetime/thread access even for scalar and null carriers.
    if native._try_query_interface(_dynwinrt_collection_iunknown):
        identity = native.cast(_dynwinrt_collection_iunknown)
        try:
            return identity.as_raw()
        finally:
            identity.release()
    return None if native.is_null() else _dynwinrt_no_collection_identity

def _dynwinrt_collection_equal(left, right):
    left_identity = _dynwinrt_collection_identity(left)
    right_identity = _dynwinrt_collection_identity(right)
    if (
        left_identity is not _dynwinrt_no_collection_identity
        and right_identity is not _dynwinrt_no_collection_identity
    ):
        return left_identity == right_identity
    return left is right or left == right

def _dynwinrt_collection_key(key):
    identity = _dynwinrt_collection_identity(key)
    if identity is _dynwinrt_no_collection_identity:
        return key
    if identity is None:
        return None
    return (_dynwinrt_no_collection_identity, identity)

def _dynwinrt_mapping_equal(left, right):
    if not isinstance(right, _Mapping):
        return NotImplemented
    # Retain native keys while their canonical identities are dictionary keys.
    left_pairs = list(left.items())
    right_pairs = list(right.items())
    left_keys = [_dynwinrt_collection_key(key) for key, _ in left_pairs]
    right_values = {}
    for key, value in right_pairs:
        right_values.setdefault(_dynwinrt_collection_key(key), []).append(value)
    if len(left_pairs) != len(right_pairs):
        return False
    # Identity normalization must match entries one-to-one, not collapse aliases.
    for key, (_, value) in zip(left_keys, left_pairs):
        candidates = right_values.pop(key, ())
        if len(candidates) != 1 or not _dynwinrt_collection_equal(value, candidates[0]):
            return False
    return not right_values

def _dynwinrt_sequence_getter(sequence):
    cls = type(sequence)
    iid = getattr(cls, '_dynwinrt_collection_iid', None) or getattr(cls, '_dynwinrt_interface_iid', None)
    if isinstance(iid, WinGUID):
        reader = _StringCollectionReader.for_vector(iid)
        if reader is not None:
            raw = _dynwinrt_native_collection(sequence)
            if raw is not None:
                return lambda i: reader(raw, i)
    return sequence.get_at

class _WinRTSequenceMixin(_Sequence):
    def __len__(self):
        return self.size

    def __getitem__(self, index):
        if isinstance(index, slice):
            get = _dynwinrt_sequence_getter(self)
            return [get(i) for i in range(*index.indices(len(self)))]
        return _dynwinrt_sequence_getter(self)(_dynwinrt_normalize_index(index, len(self)))

    def __contains__(self, value):
        get = _dynwinrt_sequence_getter(self)
        return any(_dynwinrt_collection_equal(get(i), value) for i in range(len(self)))

    def index(self, value, start=0, stop=None):
        start, stop, _ = slice(_index(start), stop).indices(len(self))
        get = _dynwinrt_sequence_getter(self)
        for i in range(start, stop):
            if _dynwinrt_collection_equal(get(i), value):
                return i
        raise ValueError

    def count(self, value):
        get = _dynwinrt_sequence_getter(self)
        return sum(1 for i in range(len(self)) if _dynwinrt_collection_equal(get(i), value))

class _WinRTMutableSequenceMixin(_WinRTSequenceMixin, _MutableSequence):
    def __setitem__(self, index, value):
        if isinstance(index, slice):
            items = list(self)
            items[index] = value
            _dynwinrt_preflight_non_null_collection(self, items)
            self.replace_all(items)
            return
        self.set_at(_dynwinrt_normalize_index(index, len(self)), value)

    def __delitem__(self, index):
        if isinstance(index, slice):
            items = list(self)
            del items[index]
            self.replace_all(items)
            return
        self.remove_at(_dynwinrt_normalize_index(index, len(self)))

    def insert(self, index, value):
        index = _index(index)
        length = len(self)
        if index < 0:
            index = max(0, index + length)
        else:
            index = min(index, length)
        self.insert_at(index, value)

    def extend(self, values):
        checked = _dynwinrt_preflight_non_null_collection(self, values)
        return super().extend(values if checked is None else checked)

class _WinRTIterableMixin(_Iterable):
    def __iter__(self):
        return iter(self.first())

class _WinRTIteratorMixin(_Iterator):
    def __iter__(self):
        return self

    def __next__(self):
        if not self.has_current:
            raise StopIteration
        iid = getattr(type(self), '_dynwinrt_interface_iid', None)
        reader = _StringCollectionReader.for_iterator(iid) if isinstance(iid, WinGUID) else None
        raw = getattr(self, '_obj', None) if reader is not None else None
        value = reader(raw) if isinstance(raw, DynWinRTValue) else self.current
        self.move_next()
        return value

_dynwinrt_missing_pair_value = object()

def _dynwinrt_map_key_reader(mapping):
    cls = type(mapping)
    dispatch = getattr(cls, '_dynwinrt_map_dispatch', None)
    iid = dispatch[0] if dispatch else getattr(cls, '_dynwinrt_interface_iid', None)
    types = getattr(cls, '_dynwinrt_collection_types', None)
    if not isinstance(iid, WinGUID):
        return lambda pair: pair.key
    reader = _StringCollectionReader.for_map(iid, types()[1]) if types else None
    pair_type = None

    def key(pair):
        nonlocal reader, pair_type
        if not types and type(pair) is not pair_type:
            # preview.25 has eager pair registrations but no collection descriptors.
            pair_type = type(pair)
            pair_iid = getattr(pair_type, '_dynwinrt_interface_iid', None)
            method = getattr(pair_type, '_dynwinrt_interface_method', None)
            if method is None:
                registration = getattr(pair_type, '_dynwinrt_interface_reg', None)
                method = getattr(registration, 'method', None)
            reader = (_StringCollectionReader.for_pair_method(pair_iid, method(6))
                      if isinstance(pair_iid, WinGUID) and callable(method) else None)
        raw = getattr(pair, '_obj', None) if reader is not None else None
        return reader(raw) if isinstance(raw, DynWinRTValue) else pair.key
    return key

def _dynwinrt_pair_has_value(pair):
    return (
        getattr(type(pair), 'value', _dynwinrt_missing_pair_value)
        is not _dynwinrt_missing_pair_value
        or 'value' in getattr(pair, '__dict__', ())
    )

class _WinRTItemsView(_ItemsView):
    def __iter__(self):
        iter_pairs = getattr(self._mapping, '_iter_pairs', None)
        if callable(iter_pairs):
            read_key = _dynwinrt_map_key_reader(self._mapping)
            for pair in iter_pairs():
                key = read_key(pair)
                yield (key, pair.value if _dynwinrt_pair_has_value(pair) else self._mapping[key])
            return
        yield from super().__iter__()

    def __contains__(self, item):
        key, value = item
        try:
            candidate = self._mapping[key]
        except KeyError:
            return False
        return _dynwinrt_collection_equal(candidate, value)

class _WinRTValuesView(_ValuesView):
    def __iter__(self):
        iter_pairs = getattr(self._mapping, '_iter_pairs', None)
        if callable(iter_pairs):
            read_key = _dynwinrt_map_key_reader(self._mapping)
            for pair in iter_pairs():
                yield (pair.value if _dynwinrt_pair_has_value(pair) else self._mapping[read_key(pair)])
            return
        yield from super().__iter__()

    def __contains__(self, value):
        return any(_dynwinrt_collection_equal(item, value) for item in self)

class _WinRTMappingMixin(_Mapping):
    def __len__(self):
        return self.size

    def __iter__(self):
        read_key = _dynwinrt_map_key_reader(self)
        for pair in self._iter_pairs():
            yield read_key(pair)

    def __getitem__(self, key):
        if not self.has_key(key):
            raise KeyError(key)
        return self.lookup(key)

    def __eq__(self, other):
        return _dynwinrt_mapping_equal(self, other)

    def items(self):
        return _WinRTItemsView(self)

    def values(self):
        return _WinRTValuesView(self)

def _dynwinrt_update_may_alias(target, source):
    if not isinstance(source, _WinRTMappingMixin):
        return False
    # GetView can have a distinct IUnknown but still expire on writes to its
    # backing map. IMapView has no API to query that map's identity.
    if not isinstance(source, _MutableMapping):
        return True
    return _dynwinrt_native_collection(source).identity_raw() == _dynwinrt_native_collection(target).identity_raw()

def _dynwinrt_unmodified_pairs(other, source, keys):
    if other is source:
        return True
    if type(other) in (_ItemsView, _WinRTItemsView):
        return other._mapping is source
    if type(other) is _MappingProxyType and type(keys) is _KeysView:
        items = other.items()
        return type(items) in (_ItemsView, _WinRTItemsView) and items._mapping is source
    return False

def _dynwinrt_update_source(target, other, *, preflight=False, raw_objects=False):
    values = _sys_modules.get('dynwinrt.values')
    view_type = getattr(values, 'ObjectValueView', ())
    keys = None
    source = other
    if isinstance(other, _MappingView):
        source = getattr(other, '_mapping', None)
    elif isinstance(other, _Mapping) and not isinstance(other, (_WinRTMappingMixin, view_type, dict)):
        keys = other.keys()
        source = getattr(keys, '_mapping', other)
    if isinstance(source, view_type):
        # A backing map proves possible aliasing, not which pairs a caller
        # selected or whether it transformed their values.
        if (raw_objects and type(source) in (view_type, values.MutableObjectValueView)
                and _dynwinrt_unmodified_pairs(other, source, keys)):
            other = source.raw.items()
        source = source.raw
    if not preflight and not _dynwinrt_update_may_alias(target, source):
        return other
    # A write invalidates live WinRT iterators, even when replacing an existing value.
    if isinstance(other, _Mapping):
        return [(key, other[key]) for key in other]
    if hasattr(other, 'keys'):
        return [(key, other[key]) for key in other.keys()]
    return list(other)

class _WinRTMutableMappingMixin(_WinRTMappingMixin, _MutableMapping):
    def __setitem__(self, key, value):
        self.insert(key, value)

    def __delitem__(self, key):
        if not self.has_key(key):
            raise KeyError(key)
        self.remove(key)

    def setdefault(self, key, default=None):
        try:
            return self[key]
        except KeyError:
            self[key] = default
        return self[key]

    def update(self, other=(), /, **kwargs):
        contract = getattr(type(self), '_dynwinrt_non_null_collection_contract', None)
        native = getattr(self, '_collection_obj', self._obj)
        preflight = contract is not None and native._matches_runtime_class(*contract)
        entries = _dynwinrt_update_source(self, other, preflight=preflight)
        if not preflight:
            return super().update(entries, **kwargs)
        entries.extend(kwargs.items())
        for key, _ in entries:
            if key is None:
                raise TypeError('map key cannot be None')
        _dynwinrt_preflight_non_null_collection(self, (value for _, value in entries))
        return super().update(entries)

def _dynwinrt_settle_terminal_future(future, status):
    if not future.done():
        future.set_result(status)

def _dynwinrt_cache_exception(exc):
    cls = type(exc)
    # Retain only native scalar diagnostics, not the exception and its traceback.
    if cls.__module__ == 'builtins' and getattr(exc, 'dynwinrt_surface', None) == 'winrt':
        fields = {name: vars(exc)[name] for name in (
            'dynwinrt_code', 'dynwinrt_surface', 'dynwinrt_remediation',
            'dynwinrt_retryable', 'dynwinrt_hresult',
        ) if name in vars(exc)}
        args = exc.args
        if isinstance(exc, OSError) and exc.winerror is not None:
            args = (0, exc.strerror, None, exc.winerror)
        return ['native_error', (cls, args, fields)]
    if isinstance(exc, OSError) and cls.__module__ == 'builtins':
        winerror = getattr(exc, 'winerror', None)
        if (
            exc.filename is not None
            or exc.filename2 is not None
            or (winerror is not None and len(exc.args) < 4)
        ):
            errno = 0 if winerror is not None else exc.errno
            return [
                'os_error',
                (cls, errno, exc.strerror, exc.filename, winerror, exc.filename2),
            ]
    args = exc.args
    try:
        probe = cls(*args)
    except BaseException:
        return ['exc_obj', exc]
    if type(probe) is cls and probe.args == args:
        return ['exc_args', (cls, args)]
    return ['exc_obj', exc]

def _dynwinrt_replay_result(result_box):
    kind, payload = result_box
    if kind == 'ok':
        return payload
    if kind == 'cancelled':
        exc = _get_asyncio().CancelledError()
        _dynwinrt_mark_cancelled(exc)
        raise exc
    if kind == 'native_error':
        cls, args, fields = payload
        exc = cls(*args)
        vars(exc).update(fields)
        raise exc
    if kind == 'os_error':
        cls, errno, strerror, filename, winerror, filename2 = payload
        if winerror is not None:
            if filename2 is not None:
                raise cls(errno, strerror, filename, winerror, filename2)
            raise cls(errno, strerror, filename, winerror)
        if filename2 is not None:
            raise cls(errno, strerror, filename, None, filename2)
        if filename is not None:
            raise cls(errno, strerror, filename)
        raise cls(errno, strerror)
    if kind == 'exc_args':
        cls, args = payload
        raise cls(*args)
    raise payload

async def _dynwinrt_await_operation(driver, terminal_future, result_box, converter):
    _asyncio = _get_asyncio()
    try:
        if result_box:
            return _dynwinrt_replay_result(result_box)
        # The coroutine may first run on a different loop than its creator.
        if terminal_future.get_loop() is not _asyncio.get_running_loop():
            raise RuntimeError('Task got Future attached to a different loop')
        try:
            status = await _asyncio.shield(terminal_future)
        except _asyncio.CancelledError:
            driver._begin_cancel()
            try:
                if not terminal_future.done():
                    await _asyncio.shield(terminal_future)
            finally:
                if not result_box:
                    result_box[:] = ['cancelled', None]
                if terminal_future.done():
                    driver._finish_terminal_cleanup()
            raise
        except BaseException:
            driver._begin_cancel()
            raise
        else:
            driver._finish_terminal_cleanup()
            if result_box:
                return _dynwinrt_replay_result(result_box)
            try:
                value = converter(driver._get_results(status))
            except _asyncio.CancelledError:
                result_box[:] = ['cancelled', None]
                raise
            except BaseException as exc:
                result_box[:] = _dynwinrt_cache_exception(exc)
                raise
            result_box[:] = ['ok', value]
            return value
    finally:
        driver._detach()
        driver = None
        terminal_future = None
        result_box = None
        converter = None

async def _dynwinrt_cancel_unstarted_operation(driver, terminal_future, result_box, exc):
    _asyncio = _get_asyncio()
    try:
        driver._begin_cancel()
        try:
            if not terminal_future.done():
                await _asyncio.shield(terminal_future)
        finally:
            if not result_box:
                result_box[:] = ['cancelled', None]
            if terminal_future.done():
                driver._finish_terminal_cleanup()
        raise exc
    finally:
        driver._detach()
        driver = None
        terminal_future = None
        result_box = None
        exc = None

async def _dynwinrt_empty_coroutine():
    return None

def _dynwinrt_validate_throw(typ, value, traceback):
    if isinstance(typ, BaseException):
        if value is not None:
            raise TypeError('instance exception may not have a separate value')
    elif not isinstance(typ, type) or not issubclass(typ, BaseException):
        raise TypeError(
            'exceptions must be classes or instances deriving from BaseException'
        )
    if traceback is not None and not isinstance(traceback, _TracebackType):
        raise TypeError('throw() third argument must be a traceback object')

def _dynwinrt_materialize_throw(typ, value=None, traceback=None):
    if isinstance(typ, BaseException):
        exc = typ
    elif value is None:
        exc = typ()
    elif isinstance(value, typ):
        exc = value
    elif isinstance(value, tuple):
        exc = typ(*value)
    else:
        exc = typ(value)
    if traceback is not None:
        exc = exc.with_traceback(traceback)
    return exc

def _dynwinrt_link_cancellation(task, future, native=None):
    def cancel_inner(completed):
        if completed.cancelled():
            try:
                if native is not None and not native.is_released():
                    native.cancel()
            finally:
                if not future.done():
                    future.cancel()
    task.add_done_callback(cancel_inner)

def _dynwinrt_dispatch_progress(dispatch_state, value):
    if dispatch_state:
        callback, converter = dispatch_state
        callback(converter(value))
",
            Some(&m.dict()),
            None,
        )?;

        // Classes
        m.add_class::<super::runtime::WinAppSDKContext>()?;
        m.add_class::<super::runtime::RoApartment>()?;
        m.add_class::<super::runtime::WinGUID>()?;
        m.add_class::<super::runtime::DynWinRTType>()?;
        m.add_class::<super::runtime::StringCollectionReader>()?;
        m.add_class::<super::runtime::DynWinRTMethodSig>()?;
        m.add_class::<super::runtime::DynWinRTMethodHandle>()?;
        m.add_class::<super::runtime::DynWinRTFactoryMethodHandle>()?;
        m.add_class::<super::runtime::DynWinRTOverrideInterface>()?;
        m.add_class::<super::runtime::DynWinRTCompositionOwner>()?;
        m.add_class::<super::runtime::DynWinRTXamlRegistration>()?;
        m.add_class::<super::runtime::DynWinRTValue>()?;
        m.add(
            "_DynWinRTBufferBase",
            super::runtime::create_buffer_base_type(m.py())?,
        )?;
        m.add_class::<super::runtime::DynWinRTIBufferExport>()?;
        m.add_class::<super::delegate_method::DynWinRTDelegateMethod>()?;
        m.add_class::<super::runtime::DynWinRTArray>()?;
        m.add_class::<super::runtime::DynWinRTStruct>()?;
        m.add_class::<super::runtime::DynWinRtDelegate>()?;
        m.add_class::<super::runtime::DynWinRtElementFactory>()?;
        m.add_class::<super::async_runtime::DynWinRTAsyncDriver>()?;
        m.add_class::<super::async_runtime::DynWinRTAsync>()?;
        m.add_class::<super::async_runtime::DynWinRTAsyncWithProgress>()?;
        super::implementation::init(m)?;
        m.py().run(
            c"
_Coroutine.register(_DynWinRTAsync)
_Coroutine.register(_DynWinRTAsyncWithProgress)
",
            Some(&m.dict()),
            None,
        )?;

        // Constants
        for (name, apartment_type) in super::runtime::APARTMENT_TYPE_CONSTANTS {
            m.add(name, apartment_type.0)?;
        }
        m.add(
            "_dynwinrt_collection_iunknown",
            super::runtime::WinGUID(windows::core::IUnknown::IID),
        )?;

        // Functions
        m.add_function(wrap_pyfunction!(
            super::runtime::add_component_dll_directory,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(super::runtime::init_winappsdk, m)?)?;
        m.add_function(wrap_pyfunction!(super::runtime::shutdown_winappsdk, m)?)?;
        m.add_function(wrap_pyfunction!(super::interop::initialize_with_window, m)?)?;
        m.add_function(wrap_pyfunction!(super::interop::unwrap_native_value, m)?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::get_window_native_handle,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(super::interop::get_for_window, m)?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::create_graphics_capture_item_for_window,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::create_graphics_capture_item_for_monitor,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::get_data_transfer_manager_for_window,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::show_share_ui_for_window,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::get_system_media_transport_controls_for_window,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::get_window_id_from_window,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::get_window_from_window_id,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::get_display_id_from_monitor,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::interop::get_monitor_from_display_id,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(super::interop::get_icon_id_from_icon, m)?)?;
        m.add_function(wrap_pyfunction!(super::interop::get_icon_from_icon_id, m)?)?;
        m.add_function(wrap_pyfunction!(super::runtime::ro_initialize, m)?)?;
        m.add_function(wrap_pyfunction!(super::runtime::ro_uninitialize, m)?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::retry_pending_apartment_close,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::shutdown_python_callbacks,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_close_callback_gate,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::async_runtime::_dynwinrt_drain_scope_cancelled,
            m
        )?)?;
        m.py()
            .import("atexit")?
            .call_method1("register", (m.getattr("_dynwinrt_close_callback_gate")?,))?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_managed_apartment_depth,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_next_scope_serial,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_bytes_array_value,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_try_copy_native_iterator,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_try_copy_native_vector,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_try_copy_native_map,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_try_copy_native_array,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_try_copy_native_map_from_source,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_try_copy_native_vector_from_source,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_try_copy_native_array_from_source,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_try_copy_native_map_keys_from_source,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_dynwinrt_scope_entered,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(super::runtime::_dynwinrt_scope_exited, m)?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::_active_projected_scope_count,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(super::object_value::unbox_object, m)?)?;
        m.add_function(wrap_pyfunction!(super::object_value::to_winrt_object, m)?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::register_xaml_runtime_class,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(super::runtime::has_package_identity, m)?)?;
        m.add_function(wrap_pyfunction!(
            super::runtime::get_winappsdk_resource_pri_path,
            m
        )?)?;
        m.add_function(wrap_pyfunction!(super::runtime::get_computer_name, m)?)?;
        super::com::register_com_submodule(m)?;
        super::win32::register_win32_submodule(m)?;
        #[cfg(feature = "test-hooks")]
        {
            m.add_class::<super::winui_test_hooks::TestSlowCancelResource>()?;
            m.add_class::<super::winui_test_hooks::TestSlowCancelOpProbe>()?;
            m.add_class::<super::winui_test_hooks::TestComposablePanelFixture>()?;
            m.add_function(wrap_pyfunction!(super::com_value::_test_callee_array, m)?)?;
            m.add_function(wrap_pyfunction!(
                super::com_value::_test_wbem_enumerator,
                m
            )?)?;
            m.add_function(wrap_pyfunction!(
                super::winui_test_hooks::_test_winui_owned_references,
                m
            )?)?;
            m.add_function(wrap_pyfunction!(
                super::winui_test_hooks::_test_winui_module_paths,
                m
            )?)?;
            m.add_function(wrap_pyfunction!(
                super::winui_test_hooks::_test_winui_with_mta_runtime,
                m
            )?)?;
        }
        m.py().run(
            c"
__all__ = [name for name in __all__ if not name.startswith('_')]
for _name in (
   'AsyncStatus',
   'WinRTAsync',
   'WinRTAsyncWithProgress',
   'WinRTCoroutine',
   'WinRTCoroutineWithProgress',
   'WinRTDateTime',
   'WinRTTimeSpan',
   'DynWinRTImplementationDescriptor',
   'DynWinRTImplementationHandle',
   'ProjectedLifetimeScope',
   'projected_lifetime_scope',
   'retry_pending_apartment_close',
   'shutdown_python_callbacks',
   'project_as',
   'release_projected',
   'unbox_object',
   'to_winrt_object',
):
    if _name not in __all__:
        __all__.append(_name)
",
            Some(&m.dict()),
            None,
        )?;

        super::runtime::init_native_tracking(m)?;
        Ok(())
    }
}
