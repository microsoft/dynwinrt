# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# Loaded into the native module's globals to preserve public type identity.

import threading as _implementation_threading
from typing import Generic as _ImplementationGeneric, TypeVar as _ImplementationTypeVar

_ImplementationValue = _ImplementationTypeVar("_ImplementationValue", covariant=True)


def _dynwinrt_require_sync_callable(callback, label):
    import inspect as _implementation_inspect

    if not callable(callback):
        raise TypeError(f"{label} callback must be callable")
    call = getattr(callback, "__call__", None)
    if any(
        _implementation_inspect.iscoroutinefunction(candidate)
        or _implementation_inspect.isasyncgenfunction(candidate)
        for candidate in (callback, call)
    ):
        raise TypeError(
            f"{label} callbacks must be synchronous; "
            "async callables are not supported"
        )


def _dynwinrt_require_sync_implementation_callable(callback):
    _dynwinrt_require_sync_callable(callback, "WinRT implementation")


def _dynwinrt_require_sync_delegate_callable(callback):
    _dynwinrt_require_sync_callable(callback, "WinRT delegate")


def _dynwinrt_validate_callback_outputs(result, label):
    import inspect as _implementation_inspect

    if (
        _implementation_inspect.isawaitable(result)
        or _implementation_inspect.isasyncgen(result)
    ):
        if _implementation_inspect.iscoroutine(result):
            result.close()
        raise TypeError(
            f"{label} callbacks must return synchronously; "
            "coroutine and awaitable results are not supported"
        )
    if not isinstance(result, list) or any(
        not isinstance(value, DynWinRTValue) for value in result
    ):
        raise TypeError(
            f"{label} callbacks must return a list of DynWinRTValue "
            "outputs in signature order (use [] for a void method)"
        )
    return result


def _dynwinrt_validate_implementation_result(result):
    return _dynwinrt_validate_callback_outputs(result, "WinRT implementation")


def _dynwinrt_validate_delegate_outputs(result):
    return _dynwinrt_validate_callback_outputs(result, "WinRT delegate")


def _dynwinrt_checked_implementation_callback(callback):
    _dynwinrt_require_sync_implementation_callable(callback)

    def invoke(interface_index, vtable_index, args):
        return _dynwinrt_validate_implementation_result(
            callback(interface_index, vtable_index, args)
        )

    return invoke


def _dynwinrt_checked_override_callback(callback):
    _dynwinrt_require_sync_callable(callback, "WinRT override")

    def invoke(vtable_index, args):
        return _dynwinrt_validate_callback_outputs(
            callback(vtable_index, args), "WinRT override"
        )

    return invoke


def _dynwinrt_legacy_override_adapter(shapes, callbacks):
    size_type = None

    def invoke(vtable_index, args):
        nonlocal size_type
        method_index = vtable_index - 6
        shape = shapes[method_index]
        callback = callbacks[vtable_index]
        if shape == "void0":
            callback()
            return []
        if shape == "size_f32_to_size_f32":
            struct_val = args[0].as_struct()
            result = callback((struct_val.get_f32(0), struct_val.get_f32(1)))
            if isinstance(result, tuple) and len(result) == 2:
                rw, rh = float(result[0]), float(result[1])
            else:
                rw, rh = float(result.width), float(result.height)
            if size_type is None:
                size_type = DynWinRTType.struct_type(
                    "Windows.Foundation.Size",
                    [DynWinRTType.f32_type(), DynWinRTType.f32_type()],
                )
            out = DynWinRTStruct.create(size_type)
            out.set_f32(0, rw)
            out.set_f32(1, rh)
            return [out.to_value()]
        raise RuntimeError(f"unsupported legacy override ABI shape '{shape}'")

    return invoke


class DynWinRTImplementationDescriptor:
    """One generated interface plan and its synchronous projected dispatcher."""

    __slots__ = ("_plan", "_dispatch", "__weakref__")

    def __init__(self, plan, dispatch):
        if not isinstance(plan, DynWinRTInterfacePlan):
            raise TypeError("plan must be a DynWinRTInterfacePlan")
        _dynwinrt_require_sync_implementation_callable(dispatch)
        self._plan = plan
        self._dispatch = dispatch

    @property
    def plan(self):
        return self._plan

    def dispatch(self, vtable_index, args):
        return _dynwinrt_validate_implementation_result(
            self._dispatch(vtable_index, args)
        )


class DynWinRTImplementationHandle(_ImplementationGeneric[_ImplementationValue]):
    """Manage a lazy, stable typed primary view without mixing lifecycle methods into it."""

    def __init__(self, owner, projector):
        if not isinstance(owner, DynWinRTImplementation) or not callable(projector):
            raise TypeError("A WinRT implementation handle requires an owner and typed projector")
        self._owner = owner
        self._projector = projector
        self._value = None
        self._released = False
        self._projecting = False
        self._projecting_thread = None
        self._condition = _implementation_threading.Condition(_implementation_threading.Lock())

    @staticmethod
    def _create(interface, handlers, additional, interfaces, *, agile=False):
        descriptors = [interface.implementation(handlers), *additional]
        for entry in interfaces:
            if (
                not isinstance(entry, (tuple, list)) or len(entry) != 2
                or not getattr(entry[0], "_dynwinrt_interface_type", False)
                or not callable(getattr(entry[0], "implementation", None))
                or not callable(getattr(entry[0], "from_implementation", None))
            ):
                raise TypeError("Each interface entry must be (generated_interface, handler)")
            descriptors.append(entry[0].implementation(entry[1]))
        if any(not isinstance(item, DynWinRTImplementationDescriptor) for item in descriptors):
            raise TypeError("Invalid WinRT implementation descriptor")
        dispatchers = tuple(item.dispatch for item in descriptors)

        def callback(index, slot, args):
            if not isinstance(index, int) or index < 0 or index >= len(dispatchers):
                raise ValueError("Unknown implementation interface index")
            return dispatchers[index](slot, args)

        plans = [item.plan for item in descriptors]
        if agile:
            owner = DynWinRTImplementation.create(plans, callback, agile=True)
        else:
            owner = DynWinRTImplementation.create(plans, callback)
        return DynWinRTImplementationHandle(owner, interface.from_implementation)

    @property
    def value(self):
        current_thread = _implementation_threading.get_ident()
        with self._condition:
            while True:
                if self._released or self._owner.is_closed:
                    raise RuntimeError("WinRT implementation handle is closed or released")
                if self._value is not None:
                    return self._value
                if self._projecting:
                    if self._projecting_thread == current_thread:
                        raise RuntimeError("WinRT implementation primary view creation is reentrant")
                    self._condition.wait()
                    continue
                self._projecting = True
                self._projecting_thread = current_thread
                break
        value = None
        should_dispose = False
        try:
            value = self._projector(self._owner)
            with self._condition:
                if self._released or self._owner.is_closed:
                    should_dispose = True
                else:
                    self._value = value
                    self._projecting = False
                    self._projecting_thread = None
                    self._condition.notify_all()
                    return value
        except BaseException:
            try:
                self.dispose()
            finally:
                with self._condition:
                    self._projecting = False
                    self._projecting_thread = None
                    self._condition.notify_all()
            raise
        if should_dispose:
            try:
                release_projected(value)
            finally:
                try:
                    self.dispose()
                finally:
                    with self._condition:
                        self._projecting = False
                        self._projecting_thread = None
                        self._condition.notify_all()
            raise RuntimeError("WinRT implementation was released during primary view creation")

    def to_value(self):
        with self._condition:
            if self._released:
                raise RuntimeError("WinRT implementation handle is released")
        return self._owner.to_value()

    def release(self):
        with self._condition:
            if self._released:
                return
            value = self._value
            self._released = True
            self._value = None
            self._condition.notify_all()
        try:
            if value is not None:
                release_projected(value)
        finally:
            self._owner.release()

    def disconnect(self):
        self._owner.disconnect()
        with self._condition:
            self._condition.notify_all()

    def dispose(self):
        self.disconnect()
        self.release()

    @property
    def is_closed(self):
        return self._owner.is_closed

    def take_error(self):
        return self._owner.take_error()

    def __enter__(self):
        with self._condition:
            if self._released or self.is_closed:
                raise RuntimeError("WinRT implementation handle is closed or released")
        return self

    def __exit__(self, _exc_type, _exc_value, _traceback):
        self.dispose()
        return False
