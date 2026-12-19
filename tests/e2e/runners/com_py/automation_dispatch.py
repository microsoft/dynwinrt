# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""E2E: IDispatch on stock Windows MSXML 6 DOMDocument60 + DynComDispatchParams, DynComVariant, DynComSafeArray, DynComExcepInfo."""

from __future__ import annotations

from _helpers import setup_generated_imports

CLSID_DOM_DOCUMENT_60 = "88d96a05-f192-11d4-a65f-0040963251e5"
CLSID_WBEM_CONTEXT = "674b6698-ee92-11d0-ad71-00c04fd8fdff"
IID_NULL = "00000000-0000-0000-0000-000000000000"
DISPATCH_METHOD = 1
DISPATCH_PROPERTYGET = 2
DISP_E_EXCEPTION = -2147352567  # 0x80020009


def main() -> None:
    setup_generated_imports()

    from dynwinrt.com import (
        COINIT_APARTMENTTHREADED,
        ComApartment,
        DynComDispatchParams,
        DynComExcepInfo,
        DynComSafeArray,
        DynComVariant,
    )
    from dynwinrt.com.abi import co_create_instance
    from com import IDispatch, IWbemContext

    with ComApartment(COINIT_APARTMENTTHREADED):
        raw_context = co_create_instance(CLSID_WBEM_CONTEXT, IWbemContext.IID)
        with IWbemContext.from_value(raw_context) as context:
            raw_context.release()
            for value, expected in [
                (DynComVariant.from_date(-2.75), -2.75),
                (DynComVariant.from_currency(-9007199254740993), -9007199254740993),
                (DynComVariant.from_decimal(28, True, 42, 1), (28, True, 42, 1)),
                (DynComVariant.from_error(-1), -1),
                (DynComVariant.missing(), -2147352572),
            ]:
                with value:
                    vt = value.vt
                    context.set_value("sample", 0, value)
                context.begin_enumeration(0)
                try:
                    name, output = context.next(0)
                    with output:
                        assert name == "sample"
                        assert output.vt == vt
                        assert output.to_py() == expected
                finally:
                    context.end_enumeration()

        # 1. DynComSafeArray + DynComVariant value round-trip.
        with DynComSafeArray.from_bstr(["alpha", "beta", "gamma"]) as sa_str:
            assert len(sa_str) == 3
            assert sa_str.to_strings() == ["alpha", "beta", "gamma"]
            with DynComVariant.from_safe_array(sa_str) as v_sa:
                assert v_sa.kind == "safe_array"
                with v_sa.to_safe_array() as roundtripped:
                    assert roundtripped.to_strings() == ["alpha", "beta", "gamma"]

        with DynComSafeArray.from_i32([10, 20, 30]) as sa_i32:
            assert sa_i32.to_ints() == [10, 20, 30]

        # 2. Live MSXML 6 DOMDocument60 via IDispatch.
        raw_doc = co_create_instance(CLSID_DOM_DOCUMENT_60, IDispatch.IID)
        with IDispatch.from_value(raw_doc) as doc:
            raw_doc.release()
            assert doc.get_type_info_count() >= 1

            (dispid_load_xml,) = doc.get_ids_of_names(IID_NULL, ["loadXML"], 0)
            (dispid_xml,) = doc.get_ids_of_names(IID_NULL, ["xml"], 0)
            (dispid_create_elem,) = doc.get_ids_of_names(IID_NULL, ["createElement"], 0)

            sample_xml = "<root><item>dynwinrt</item></root>"
            with (
                DynComVariant.from_bstr(sample_xml) as arg_xml,
                DynComDispatchParams([arg_xml]) as load_params,
            ):
                loaded = doc.invoke(
                    dispid_load_xml,
                    IID_NULL,
                    0,
                    DISPATCH_METHOD,
                    load_params,
                    result=True,
                    excep_info=True,
                    arg_err=True,
                )
                assert loaded is not None
                with loaded:
                    assert loaded.to_bool() is True

            with DynComDispatchParams([]) as empty_params:
                xml_var = doc.invoke(
                    dispid_xml,
                    IID_NULL,
                    0,
                    DISPATCH_PROPERTYGET,
                    empty_params,
                    result=True,
                    excep_info=True,
                    arg_err=True,
                )
                assert xml_var is not None
                with xml_var:
                    assert "<item>dynwinrt</item>" in xml_var.to_str()

            # 3. Verify EXCEPINFO capture on MSXML createElement with invalid XML name.
            with (
                DynComVariant.from_bstr("123 invalid xml tag") as bad_tag,
                DynComDispatchParams([bad_tag]) as bad_params,
            ):
                try:
                    doc.invoke(
                        dispid_create_elem,
                        IID_NULL,
                        0,
                        DISPATCH_METHOD,
                        bad_params,
                        result=True,
                        excep_info=True,
                        arg_err=True,
                    )
                    raise AssertionError("Expected IDispatch.invoke(createElement) to fail")
                except OSError as exc:
                    hresult = getattr(exc, "hresult", None)
                    assert isinstance(hresult, int) and hresult < 0
                    excep_info = getattr(exc, "excep_info", None)
                    if hresult == DISP_E_EXCEPTION:
                        assert isinstance(excep_info, DynComExcepInfo)
                        with excep_info:
                            assert excep_info.scode < 0 or excep_info.code != 0
                            assert excep_info.description is not None

            # 4. Invalid DISPID raises OSError with negative HRESULT.
            with DynComDispatchParams([]) as empty_params:
                try:
                    doc.invoke(
                        0x7FFFFFFF,
                        IID_NULL,
                        0,
                        DISPATCH_PROPERTYGET,
                        empty_params,
                    )
                    raise AssertionError("Expected invalid DISPID to fail")
                except OSError as exc:
                    hresult = getattr(exc, "hresult", None)
                    assert isinstance(hresult, int) and hresult < 0

    print("automation-dispatch ok")


if __name__ == "__main__":
    main()
