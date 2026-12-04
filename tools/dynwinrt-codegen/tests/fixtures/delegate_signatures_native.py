# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import importlib
import json
import sys
from collections import UserList
from pathlib import Path

from dynwinrt import DynWinRTDelegateMethod, DynWinRTValue, RoApartment, projected_lifetime_scope, release_projected

generated = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(generated / "src"))
package = importlib.import_module(generated.name)
callbacks = 0


def value_handler(first, second, third):
    global callbacks
    callbacks += 1
    return {"text": f"{first}/{second}/{third}", "result": first + second + third}


def array_handler(values, filled_capacity):
    global callbacks
    callbacks += 1
    assert values == [2, 4]
    assert filled_capacity == 3
    return {"filled": [6, 7, 8], "received": [9, 10], "result": True}


class Host:
    def __init__(self, value, notice):
        self.value = value
        self.notice = notice
        self.batch = [value, None]

    def use_value(self, handler):
        result = handler(1, 2, 3)
        assert result == {"text": "1/2/3", "result": 6}
        return result["result"]

    def get_value(self):
        return self.value

    def use_arrays(self, handler):
        result = handler([2, 4], 3)
        assert result == {"filled": [6, 7, 8], "received": [9, 10], "result": True}
        return result["result"]

    def use_bytes(self, handler):
        handler(b"\x01\xff")

    def use_nested(self, handler):
        handler(self.value)
        handler(None)

    def use_batch(self, handler):
        handler([self.notice, None])

    def get_batch(self):
        return self.batch


with RoApartment(), projected_lifetime_scope():
    stored = package.ValueHandlerCreate(value_handler)
    notice = package.Notice_StringCreate(lambda value: None)
    host_impl = Host(stored, notice)
    owner = package.IHost.implement(host_impl)
    try:
        echo = package.EchoHostsFromValue(package.EchoHostsCreate(lambda values: UserList(values)))
        hosts = echo(UserList([owner.value, None]))
        assert isinstance(hosts[0], package.IHost) and hosts[1] is None
        assert echo(hosts)[0]._obj.identity_raw() == owner.value._obj.identity_raw()
        try:
            echo(iter(hosts))
        except TypeError as error:
            assert "sequence" in str(error)
        else:
            raise AssertionError("a one-shot iterator is not a sequence")
        assert owner.value.use_value(value_handler) == 6
        # Forward method returns a projected callable directly, retaining _obj identity.
        with projected_lifetime_scope():
            scoped_returned = owner.value.get_value()
            assert callable(scoped_returned)
            assert scoped_returned._obj.identity_raw() == stored.identity_raw()
            assert scoped_returned(4, 5, 6) == {"text": "4/5/6", "result": 15}
            assert owner.value.use_value(scoped_returned) == 6
        assert scoped_returned._obj.is_released()
        assert not stored.is_released()

        # Null forward delegate return projects to None cleanly.
        host_impl.value = None
        assert owner.value.get_value() is None
        host_impl.value = stored

        # Explicit release_projected() works on forward-returned callables and arrays.
        returned = owner.value.get_value()
        assert callable(returned)
        release_projected(returned)
        assert returned._obj.is_released()
        first_batch, empty_batch = owner.value.get_batch()
        assert callable(first_batch) and empty_batch is None
        assert first_batch(4, 5, 6) == {"text": "4/5/6", "result": 15}
        release_projected(first_batch)
        assert first_batch._obj.is_released()

        # Exception cleanup in _dynwinrt_delegate_from_value and _dynwinrt_delegate_from_native
        # when DynWinRTDelegateMethod.create raises.
        vh_mod = importlib.import_module(f"{generated.name}.tests__callbacks__value_handler")
        runtime_mod = importlib.import_module(f"{generated.name}._runtime")
        saved_method = vh_mod._ValueHandler_method[0]
        vh_mod._ValueHandler_method[0] = None
        original_create = DynWinRTDelegateMethod.create
        created_natives = []
        original_cast = stored.cast

        class SpyValue:
            def __init__(self, inner):
                self._inner = inner
                self.released = False

            def is_released(self):
                return self.released or self._inner.is_released()

            def is_null(self):
                return self._inner.is_null()

            def cast(self, iid):
                native = original_cast(iid)
                created_natives.append(native)
                return native

            def release(self):
                self.released = True

        def fail_create(_iid, _sig):
            raise RuntimeError("boom in delegate method create")

        DynWinRTDelegateMethod.create = staticmethod(fail_create)
        try:
            spy = SpyValue(stored)
            try:
                package.ValueHandlerFromValue(spy)
            except RuntimeError as error:
                assert "boom" in str(error)
            else:
                raise AssertionError("ValueHandlerFromValue must propagate create failure")
            assert len(created_natives) == 1 and created_natives[0].is_released()
            assert not spy.released  # borrowed helper must not release caller value

            spy_owned = SpyValue(stored)
            try:
                runtime_mod._dynwinrt_delegate_from_native(
                    "tests__callbacks__value_handler", "ValueHandlerFromValue", spy_owned
                )
            except RuntimeError as error:
                assert "boom" in str(error)
            else:
                raise AssertionError("_dynwinrt_delegate_from_native must propagate create failure")
            assert len(created_natives) == 2 and created_natives[1].is_released()
            assert spy_owned.released  # owned helper must release temporary raw value
        finally:
            DynWinRTDelegateMethod.create = original_create
            vh_mod._ValueHandler_method[0] = saved_method

        # Array rollback: if element 1 fails projection, element 0's callable and remaining raw elements
        # are released, and errors during rollback release() do not mask the original exception or abort cleanup.
        class FailingElem:
            def __init__(self, should_fail, release_boom=False, cast_release_boom=False):
                self._fail = should_fail
                self._release_boom = release_boom
                self._cast_release_boom = cast_release_boom
                self.released = False
                self.cast_released = False

            def is_released(self):
                return self.released

            def is_null(self):
                return False

            def cast(self, iid):
                if self._fail:
                    raise RuntimeError("element 1 failed")
                native = stored.cast(iid)
                if not self._cast_release_boom:
                    return native

                class BoomNative:
                    def is_released(self_inner):
                        return native.is_released()

                    def release(self_inner):
                        if not self.cast_released:
                            self.cast_released = True
                            native.release()
                            raise RuntimeError("projected rollback release boom")

                return BoomNative()

            def release(self):
                self.released = True
                if self._release_boom:
                    raise RuntimeError("remaining rollback release boom")

        e0 = FailingElem(False, cast_release_boom=True)
        e1 = FailingElem(True)
        e2 = FailingElem(False, release_boom=True)
        e3 = FailingElem(False)
        try:
            runtime_mod._dynwinrt_wrap_delegates(
                "tests__callbacks__value_handler", "ValueHandlerFromValue", [e0, e1, e2, e3]
            )
        except RuntimeError as error:
            assert "element 1 failed" in str(error), str(error)
        else:
            raise AssertionError("_dynwinrt_wrap_delegates must propagate element failure")
        assert e0.released and e0.cast_released and e1.released and e2.released and e3.released

        # Trailing values[count:] cleanup also guards release() failures so all trailing items are released
        # and projected results are still returned cleanly.
        t0 = FailingElem(False)
        t1 = FailingElem(False, release_boom=True)
        t2 = FailingElem(False)
        trailing_results = runtime_mod._dynwinrt_wrap_delegates(
            "tests__callbacks__value_handler", "ValueHandlerFromValue", [t0, t1, t2], 1
        )
        assert len(trailing_results) == 1 and callable(trailing_results[0])
        assert t0.released and t1.released and t2.released
        release_projected(trailing_results[0])

        assert owner.value.use_arrays(array_handler)
        assert callbacks == 5
        assert owner.value.use_value(stored) == 6

        seen = []
        def on_bytes(data):
            seen.append(data.hex())
        def on_nested(inner):
            assert inner is None or isinstance(inner, DynWinRTValue)
            seen.append(None if inner is None else inner.identity_raw())
        def on_batch(items):
            first, empty = items
            assert isinstance(first, DynWinRTValue) and empty is None
            seen.append(first.identity_raw())
        for register, create, callback in (
            (owner.value.use_bytes, package.VoidBytesCreate, on_bytes),
            (owner.value.use_nested, package.VoidNestedCreate, on_nested),
            (owner.value.use_batch, package.VoidBatchCreate, on_batch),
        ):
            register(callback)
            explicit = create(callback)
            try:
                register(explicit)
            finally:
                explicit.release()
        assert seen == ["01ff", "01ff", stored.identity_raw(), None, stored.identity_raw(), None,
                        notice.identity_raw(), notice.identity_raw()]

        batch = package.ReadBatchCreate(lambda: {"data": b"\x01\x02", "source": owner.value._obj, "result": [stored, None]})
        read = package.ReadBatchFromValue(batch)
        try:
            assert hasattr(package, "ReadBatchCallableResult")
            assert not hasattr(package, "ValueHandlerCallableResult")
            fields = read()
            assert fields["data"] == [1, 2]
            assert isinstance(fields["source"], package.IHost)
            first, empty = fields["result"]
            assert first(2, 3, 4)["result"] == 9 and empty is None
            same = package.ReadBatchCreate(read)
            assert same.identity_raw() == batch.identity_raw()
            same.release()
            forwarded = package.ReadBatchCreate(lambda: fields)
            try:
                again = package.ReadBatchFromValue(forwarded)()
                assert again["data"] == [1, 2] and again["result"][0](1, 2, 3)["result"] == 6
            finally:
                forwarded.release()
        finally:
            read._obj.release()
            batch.release()

        async def async_callback(*_args):
            return {"text": "bad", "result": 0}

        try:
            package.ValueHandlerCreate(async_callback)
        except TypeError as error:
            assert "synchronous" in str(error)
        else:
            raise AssertionError("result-bearing delegate must reject async def")

        async_notice = package.VoidBytesCreate(async_callback)
        async_notice.release()

        null = DynWinRTValue.null_value()
        copy = package.ValueHandlerCreate(null)
        copy.release()
        assert not null.is_released()
        assert package.ValueHandlerFromValue(null) is None
        null.release()
        for helper in (package.ValueHandlerCreate, package.ValueHandlerFromValue):
            try:
                helper(null)
            except RuntimeError as error:
                assert "released" in str(error)
            else:
                raise AssertionError("a released value must not become a live null")

        invalid = package.ArrayHandlerCreate(
            lambda values, capacity: {"filled": [], "received": [], "result": True}
        )
        invoke_invalid = package.ArrayHandlerFromValue(invalid)
        invalid.release()
        reports = []
        original_hook = sys.unraisablehook
        sys.unraisablehook = reports.append
        try:
            try:
                invoke_invalid([2, 4], 3)
            except OSError:
                assert any(isinstance(report.exc_value, ValueError) for report in reports)
            else:
                raise AssertionError("a mismatched fill-array result must fail")
        finally:
            sys.unraisablehook = original_hook
            invoke_invalid._obj.release()
    finally:
        owner.dispose()
        stored.release()
        notice.release()

print(json.dumps({"language": "py", "callbacks": callbacks}))
