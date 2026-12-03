# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import importlib
import json
import sys
from collections import UserList
from pathlib import Path

from dynwinrt import DynWinRTValue, RoApartment, projected_lifetime_scope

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


with RoApartment(), projected_lifetime_scope():
    stored = package.ValueHandlerCreate(value_handler)
    notice = package.Notice_StringCreate(lambda value: None)
    owner = package.IHost.implement(Host(stored, notice))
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
        raw = owner.value.get_value()
        assert isinstance(raw, DynWinRTValue)
        returned = package.ValueHandlerFromValue(raw)
        raw.release()
        assert callable(returned)
        assert returned(4, 5, 6) == {"text": "4/5/6", "result": 15}
        assert owner.value.use_arrays(array_handler)
        assert callbacks == 3
        assert owner.value.use_value(stored) == 6
        returned._obj.release()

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
