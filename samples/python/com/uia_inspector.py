# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Read the desktop and up to five top-level UI Automation controls."""

from contextlib import ExitStack

from dynwinrt.com import COINIT_MULTITHREADED, ComApartment, project_as
from dynwinrt.com.abi import co_create_instance
from generated.com import (
    IUIAutomation, IUIAutomationAndCondition, IUIAutomationElement, IUIAutomationElementArray, TreeScope, UIA_PROPERTY_ID,
)

CLSID_CUIAUTOMATION = "ff48dba4-60ef-4201-aa87-54103eef594e"


def describe(element):
    print(
        f"{element.get_current_name()!r} ({element.get_current_class_name()}) "
        f"PID={element.get_current_process_id()} HWND={element.get_current_native_window_handle():#x}"
    )


with (
    ComApartment(COINIT_MULTITHREADED),
    co_create_instance(CLSID_CUIAUTOMATION, IUIAutomation.IID) as native,
    project_as(native, IUIAutomation) as automation,
    automation.get_root_element() as root_value,
    project_as(root_value, IUIAutomationElement) as root,
    automation.create_true_condition() as all_elements,
    automation.get_control_view_condition() as controls,
    automation.create_and_condition(all_elements, controls) as condition,
    project_as(condition, IUIAutomationAndCondition) as child_filter,
    root.find_all(TreeScope.TreeScope_Children, condition) as result,
    project_as(result, IUIAutomationElementArray) as children,
):
    describe(root)
    with root.get_runtime_id() as runtime_id:
        print("Desktop runtime ID:", automation.int_safe_array_to_native_array(runtime_id))
    with root.get_current_property_value(UIA_PROPERTY_ID.UIA_BoundingRectanglePropertyId) as bounds:
        if bounds.vartype == (0x2000 | 5):  # VT_ARRAY | VT_R8
            with bounds.to_safe_array() as coords, ExitStack() as owners:
                rects = [owners.enter_context(rect) for rect in automation.safe_array_to_rect_native_array(coords)]
                for rect in rects:
                    print("Desktop bounds:", rect.left, rect.top, rect.right, rect.bottom)
    with ExitStack() as owners:
        terms = [owners.enter_context(term) for term in child_filter.get_children_as_native_array()]
        print(f"Child filter: {len(terms)} conditions")
    for index in range(min(5, children.get_length())):
        with children.get_element(index) as value, project_as(value, IUIAutomationElement) as child:
            describe(child)
