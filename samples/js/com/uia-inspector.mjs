// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { enterComApartment, projectAs } from '@microsoft/dynwinrt/com';
import { DynCom } from '@microsoft/dynwinrt/com/abi';
import {
  IUIAutomation, IUIAutomationAndCondition, IUIAutomationElement, IUIAutomationElementArray, TreeScope, UIA_PROPERTY_ID,
} from './generated/com/index.mjs';
import { own } from './com-helpers.mjs';

const CLSID_CUIAutomation = 'ff48dba4-60ef-4201-aa87-54103eef594e';

function describe(element) {
  const name = element.get_CurrentName();
  const className = element.get_CurrentClassName();
  const pid = element.get_CurrentProcessId();
  const hwnd = element.get_CurrentNativeWindowHandle();
  console.log(`${JSON.stringify(name)} (${className}) PID=${pid} HWND=0x${hwnd.toString(16)}`);
}

using apartment = enterComApartment(1);
using scope = new DisposableStack();
const native = own(scope, DynCom.coCreateInstance(CLSID_CUIAutomation, IUIAutomation.IID));
using automation = projectAs(native, IUIAutomation);
using root = projectAs(own(scope, automation.getRootElement()), IUIAutomationElement);
describe(root);
using runtimeId = root.getRuntimeId();
console.log('Desktop runtime ID:', automation.intSafeArrayToNativeArray(runtimeId));
using bounds = root.getCurrentPropertyValue(UIA_PROPERTY_ID.UIA_BoundingRectanglePropertyId);
if (bounds.vartype === (0x2000 | 5)) { // VT_ARRAY | VT_R8
  using coords = bounds.toSafeArray();
  const rects = automation.safeArrayToRectNativeArray(coords).map(rect => scope.use(rect));
  for (const { left, top, right, bottom } of rects) console.log('Desktop bounds:', left, top, right, bottom);
}

const all = own(scope, automation.createTrueCondition());
const controls = own(scope, automation.get_ControlViewCondition());
const condition = own(scope, automation.createAndCondition(all, controls));
using filter = projectAs(condition, IUIAutomationAndCondition);
const terms = filter.getChildrenAsNativeArray().map(term => scope.use(term));
console.log(`Child filter: ${terms.length} conditions`);
const result = own(scope, root.findAll(TreeScope.TreeScope_Children, condition));
using children = projectAs(result, IUIAutomationElementArray);
const limit = Math.min(5, children.get_Length());
for (let index = 0; index < limit; index++) {
  using item = new DisposableStack();
  using child = projectAs(own(item, children.getElement(index)), IUIAutomationElement);
  describe(child);
}
