# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Live desktop UI Automation and local WMI query."""

from contextlib import ExitStack
import json
import re

from _helpers import setup_generated_imports

setup_generated_imports()
from dynwinrt import get_runtime_diagnostics
from dynwinrt.com import COINIT_MULTITHREADED, ComApartment, DynComSafeArray, project_as, set_proxy_impersonation
from dynwinrt.com.abi import DynComType, co_create_instance
from com import (
    IEnumWbemClassObject, IUIAutomation, IUIAutomationAndCondition, IUIAutomationCondition, IUIAutomationElement,
    IWbemClassObject, IWbemServices, RECT, TreeScope,
    WbemContext, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags,
)


def inspect_desktop() -> None:
    # Force separate parses of RECT at registration and extraction in this isolated process.
    layout = {"size": 4, "alignment": 4, "fields": [{"name": "x", "offset": 0, "count": 1, "type": {"kind": "i32"}}]}
    for i in range(4096):
        DynComType.native_struct(json.dumps({"name": f"Test.Pod{i}", "x86": layout, "x64": layout, "arm64": layout}))
    clsid = "ff48dba4-60ef-4201-aa87-54103eef594e"
    with (
        co_create_instance(clsid, IUIAutomation.IID) as native,
        project_as(native, IUIAutomation) as automation,
        automation.get_root_element() as root_value,
        project_as(root_value, IUIAutomationElement) as root,
        ExitStack() as owners,
    ):
        assert root.get_current_name().strip()
        assert root.get_current_class_name().strip()
        # The desktop provider can expose a Window or a Pane (e.g. Windows 11).
        control_type = root.get_current_control_type()
        assert control_type in (50032, 50033), control_type
        assert root.get_current_native_window_handle()
        assert root.get_current_process_id() > 0
        with (
            automation.create_true_condition() as condition,
            automation.create_and_condition(condition, condition) as combined,
            project_as(combined, IUIAutomationAndCondition) as conjunction,
        ):
            children = [owners.enter_context(child) for child in conjunction.get_children_as_native_array()]
            with root.find_first(TreeScope.TreeScope_Children, combined) as result:
                if not result.is_null():
                    with project_as(result, IUIAutomationElement) as element:
                        assert element.get_current_control_type() > 0
        # Each returned reference must remain usable after releasing the parent and its inputs.
        assert len(children) == 2
        for child in children:
            assert isinstance(child, IUIAutomationCondition)
            with project_as(child, IUIAutomationCondition) as view:
                assert isinstance(view, IUIAutomationCondition)
        with DynComSafeArray.from_i32([-7, 0, 42]) as ints:
            assert automation.int_safe_array_to_native_array(ints) == [-7, 0, 42]
        with DynComSafeArray.from_f64([0, 0, 30, 40, 0, 0, 50, 60]) as coords:
            rects = [owners.enter_context(rect) for rect in automation.safe_array_to_rect_native_array(coords)]
            assert all(isinstance(rect, RECT) for rect in rects)
            assert [(r.left, r.top, r.right, r.bottom) for r in rects] == [(0, 0, 30, 40), (0, 0, 50, 60)]
            with automation.rect_to_variant(rects[0]) as variant, automation.variant_to_rect(variant) as copy:
                assert (copy.left, copy.top, copy.right, copy.bottom) == (0, 0, 30, 40)
        print(f"UI Automation desktop OK (control type {control_type})")


def query_operating_system() -> None:
    assert WbemLocator.CLSID.to_string().lower() == "4590f811-1d3a-11d0-891f-00aa004b2e24"
    flags = Flags.WBEM_FLAG_FORWARD_ONLY | Flags.WBEM_FLAG_RETURN_IMMEDIATELY
    query = "SELECT Caption, Version FROM Win32_OperatingSystem"
    with (
        WbemLocator() as locator,
        locator.connect_server(r"ROOT\CIMV2", None, None, None, 0, None, None) as connection,
    ):
        set_proxy_impersonation(connection)
        query_properties(connection, query, flags)


def query_properties(connection, query, flags):
    with (
        project_as(connection, IWbemServices) as services,
        WbemContext() as context,
        services.exec_query("WQL", query, flags, context) as result,
        project_as(result, IEnumWbemClassObject) as rows,
    ):
        status, items = rows.next(5000, 1)
        with items[0] as row, row.get("Caption", 0)[0] as caption, row.get("Version", 0)[0] as version:
            assert status == 0 and isinstance(row, IWbemClassObject)
            assert caption.to_py().strip()
            assert re.match(r"^\d+\.\d+", version.to_py())
            properties = {}
            row.begin_enumeration(0)
            try:
                while True:
                    entry = row.next(0)
                    if entry[0] == 0x40005:
                        assert entry == (0x40005,)
                        break
                    with entry[2] as value:
                        assert entry[0] == 0
                        if entry[1] in ("Caption", "Version"):
                            properties[entry[1]] = value.to_py()
            finally:
                row.end_enumeration()
            assert properties == {"Caption": caption.to_py(), "Version": version.to_py()}
        assert rows.next(5000, 2) == (1, [])
        print("WMI operating system row OK")


with ComApartment(COINIT_MULTITHREADED):
    before = get_runtime_diagnostics().com
    inspect_desktop()
    assert get_runtime_diagnostics().com == before
    try:
        query_operating_system()
    except OSError as error:
        # Only RPC_S_SERVER_UNAVAILABLE and ERROR_SERVICE_DISABLED allow a skip.
        hr = (getattr(error, "winerror", None) or 0) & 0xFFFFFFFF
        if hr not in (0x800706BA, 0x80070422):
            raise
        print(f"SKIP local WMI: HRESULT 0x{hr:08X}")
    assert get_runtime_diagnostics().com == before
