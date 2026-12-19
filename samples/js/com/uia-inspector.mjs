// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { enterComApartment, projectAs } from '@microsoft/dynwinrt/com';
import * as runtime from '@microsoft/dynwinrt/com/unsafe';
import { IUIAutomationCondition, IUIAutomationElement, IUIAutomationElementArray, TreeScope } from './generated/com/index.mjs';
import { IUIAutomationUnsafe } from './generated/com/unsafe/index.mjs';
import { interfaceOutput, own } from './com-helpers.mjs';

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
const native = own(scope, runtime.DynCom.coCreateInstance(CLSID_CUIAutomation, IUIAutomationUnsafe.iid));
using automation = IUIAutomationUnsafe.from(native);
const rootValue = own(scope, interfaceOutput(runtime, slot => automation.getRootElement(slot), IUIAutomationElement.IID));
using root = projectAs(rootValue, IUIAutomationElement);
describe(root);

const condition = own(scope, interfaceOutput(runtime, slot => automation.createTrueCondition(slot), IUIAutomationCondition.IID));
const result = own(scope, root.findAll(TreeScope.TreeScope_Children, condition));
using children = projectAs(result, IUIAutomationElementArray);
const limit = Math.min(5, children.get_Length());
for (let index = 0; index < limit; index++) {
  using item = new DisposableStack();
  using child = projectAs(own(item, children.getElement(index)), IUIAutomationElement);
  describe(child);
}
