# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from contextlib import ExitStack

from _helpers import setup_generated_imports

setup_generated_imports()

from com import IDispatch
from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, DynComDispatch, DynComVariant
from dynwinrt.com.abi import co_create_instance

DICTIONARY = "ee09b103-97e0-11cf-978f-00a02463e06f"
DOCUMENT = "88d96a05-f192-11d4-a65f-0040963251e5"


def scalar(result: DynComVariant | None) -> object:
    assert result is not None
    with result:
        return result.to_py()


with ComApartment(COINIT_APARTMENTTHREADED):
    with co_create_instance(DICTIONARY, IDispatch.IID) as raw:
        dictionary = DynComDispatch(raw)
    with dictionary:
        assert dictionary.get_disp_id("Item") == 0
        added = dictionary.call("Add", "key", "first")
        if added is not None:
            added.release()
        assert scalar(dictionary.call("Exists", "key")) is True
        assert scalar(dictionary.get("Count")) == 1
        assert scalar(dictionary.get("Item", "key")) == "first"
        dictionary.put("Item", "second", "key")
        assert scalar(dictionary.get("Item", "key")) == "second"
        with dictionary.call("Keys") as keys, keys.to_safe_array() as array, ExitStack() as stack:
            values = [stack.enter_context(v) for v in array.to_variants()]
            assert [v.to_py() for v in values] == ["key"]
        for make in (
            DynComVariant.missing,
            lambda: DynComVariant.from_date(-2.75),
            lambda: DynComVariant.from_currency(-9007199254740993),
            lambda: DynComVariant.from_decimal(28, True, 42, 1),
        ):
            with make() as value:
                dictionary.put("Item", value, "key")
                with dictionary.get("Item", "key") as copy:
                    assert (copy.vt, copy.to_py()) == (value.vt, value.to_py())

        with co_create_instance(DOCUMENT, IDispatch.IID) as raw, IDispatch.from_value(raw) as doc:
            xml = DynComDispatch(doc)
        with xml:
            xml.put("async", False)
            assert scalar(xml.call("loadXML", "<root id='1'>hello</root>")) is True
            with xml.get("documentElement") as element, element.to_interface() as obj:
                child = DynComDispatch(obj)
            with child:
                assert scalar(child.get("text")) == "hello"
                dictionary.put_ref("Item", child, "key")
            with dictionary.get("Item", "key") as item, item.to_interface() as obj, DynComDispatch(obj) as stored:
                assert scalar(stored.get("text")) == "hello"
        removed = dictionary.call("Remove", "key")
        if removed is not None:
            removed.release()
        assert scalar(dictionary.get("Count")) == 0

print("automation_scripting ok")
