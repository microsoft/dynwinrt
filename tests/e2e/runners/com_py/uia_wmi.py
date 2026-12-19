# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Live desktop UI Automation and local WMI query."""

from pathlib import Path
import re
import sys

from _helpers import setup_generated_imports

setup_generated_imports()
sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "samples" / "python" / "com"))
from com_helpers import connect_local, first_row, interface_output
from dynwinrt.com import COINIT_MULTITHREADED, ComApartment, project_as
from dynwinrt.com.abi import co_create_instance
from com import (
    IUIAutomationCondition, IUIAutomationElement, IWbemServices, TreeScope,
    WbemContext, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags,
)
from com.unsafe import (
    IClientSecurityUnsafe, IEnumWbemClassObjectUnsafe, IUIAutomationUnsafe, IWbemClassObjectUnsafe,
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
    query = "SELECT Caption, BuildNumber FROM Win32_OperatingSystem"
    with (
        WbemLocator() as locator,
        connect_local(locator, IWbemServices, IClientSecurityUnsafe) as services,
        WbemContext() as context,
        services.exec_query("WQL", query, flags, context) as result,
        IEnumWbemClassObjectUnsafe.from_value(result) as rows,
    ):
        text = first_row(rows, IWbemClassObjectUnsafe)
        assert re.search(r"instance of Win32_OperatingSystem", text, re.I)
        assert re.search(r'Caption\s*=\s*"[^"]+"', text, re.I)
        assert re.search(r'BuildNumber\s*=\s*"\d+"', text, re.I)
        print("WMI operating system row OK")


with ComApartment(COINIT_MULTITHREADED):
    inspect_desktop()
    try:
        query_operating_system()
    except OSError as error:
        # WBEM_E_LOCAL_CREDENTIALS, RPC_S_SERVER_UNAVAILABLE, ERROR_SERVICE_DISABLED.
        hr = (getattr(error, "winerror", None) or 0) & 0xFFFFFFFF
        if hr not in (0x80041064, 0x800706BA, 0x80070422):
            raise
        print(f"SKIP local WMI: HRESULT 0x{hr:08X}")
