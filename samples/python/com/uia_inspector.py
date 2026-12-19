# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Read the desktop and up to five top-level UI Automation elements."""

from dynwinrt.com import COINIT_MULTITHREADED, ComApartment, project_as
from dynwinrt.com.abi import co_create_instance
from generated.com import IUIAutomationCondition, IUIAutomationElement, IUIAutomationElementArray, TreeScope
from generated.com.unsafe import IUIAutomationUnsafe
from com_helpers import interface_output

CLSID_CUIAUTOMATION = "ff48dba4-60ef-4201-aa87-54103eef594e"


def describe(element):
    print(
        f"{element.get_current_name()!r} ({element.get_current_class_name()}) "
        f"PID={element.get_current_process_id()} HWND={element.get_current_native_window_handle():#x}"
    )


with (
    ComApartment(COINIT_MULTITHREADED),
    co_create_instance(CLSID_CUIAUTOMATION, IUIAutomationUnsafe.IID) as native,
    IUIAutomationUnsafe.from_value(native) as automation,
    interface_output(automation.get_root_element, IUIAutomationElement.IID) as root_value,
    project_as(root_value, IUIAutomationElement) as root,
    interface_output(automation.create_true_condition, IUIAutomationCondition.IID) as condition,
    root.find_all(TreeScope.TreeScope_Children, condition) as result,
    project_as(result, IUIAutomationElementArray) as children,
):
    describe(root)
    for index in range(min(5, children.get_length())):
        with children.get_element(index) as value, project_as(value, IUIAutomationElement) as child:
            describe(child)
