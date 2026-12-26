# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Live desktop UI Automation and local WMI query."""

from pathlib import Path
import re
import sys

from _helpers import setup_generated_imports

setup_generated_imports()
sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "samples" / "python" / "com"))
from com_helpers import interface_output
from dynwinrt import get_runtime_diagnostics
from dynwinrt.com import COINIT_MULTITHREADED, ComApartment, project_as, set_proxy_impersonation
from dynwinrt.com.abi import co_create_instance
from com import (
    IEnumWbemClassObject, IUIAutomationCondition, IUIAutomationElement, IWbemClassObject, IWbemServices, TreeScope,
    WbemContext, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags,
)
from com.unsafe import (
    IUIAutomationUnsafe,
)


def inspect_desktop() -> None:
    clsid = "ff48dba4-60ef-4201-aa87-54103eef594e"
    with (
        co_create_instance(clsid, IUIAutomationUnsafe.IID) as native,
        IUIAutomationUnsafe.from_value(native) as automation,
        interface_output(automation.get_root_element, IUIAutomationElement.IID) as root_value,
        project_as(root_value, IUIAutomationElement) as root,
    ):
        assert root.get_current_name().strip()
        assert root.get_current_class_name().strip()
        # The desktop provider can expose a Window or a Pane (e.g. Windows 11).
        control_type = root.get_current_control_type()
        assert control_type in (50032, 50033), control_type
        assert root.get_current_native_window_handle()
        assert root.get_current_process_id() > 0
        with (
            interface_output(automation.create_true_condition, IUIAutomationCondition.IID) as condition,
            root.find_first(TreeScope.TreeScope_Children, condition) as result,
        ):
            if not result.is_null():
                with project_as(result, IUIAutomationElement) as child:
                    assert child.get_current_control_type() > 0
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
    inspect_desktop()
    before = get_runtime_diagnostics().com
    try:
        query_operating_system()
    except OSError as error:
        # Only RPC_S_SERVER_UNAVAILABLE and ERROR_SERVICE_DISABLED allow a skip.
        hr = (getattr(error, "winerror", None) or 0) & 0xFFFFFFFF
        if hr not in (0x800706BA, 0x80070422):
            raise
        print(f"SKIP local WMI: HRESULT 0x{hr:08X}")
    assert get_runtime_diagnostics().com == before
