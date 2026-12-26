// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { enterComApartment, projectAs } from '../../../../bindings/js/dist/com.js';
import * as runtime from '../../../../bindings/js/dist/com-unsafe.js';
import { connectLocal, firstRow, interfaceOutput, own } from '../../../../samples/js/com/com-helpers.mjs';
import {
  CLSID_WbemContext, CLSID_WbemLocator, IUIAutomationCondition, IUIAutomationElement,
  IWbemContext, IWbemServices, TreeScope, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags,
} from '../../e2e_generated/com/automation/com/index.mjs';
import {
  IClientSecurityUnsafe, IEnumWbemClassObjectUnsafe, IUIAutomationUnsafe, IWbemClassObjectUnsafe,
} from '../../e2e_generated/com/automation/com/unsafe/index.mjs';

function inspectDesktop() {
  const clsid = 'ff48dba4-60ef-4201-aa87-54103eef594e';
  using scope = new DisposableStack();
  const native = own(scope, runtime.DynCom.coCreateInstance(clsid, IUIAutomationUnsafe.iid));
  using automation = IUIAutomationUnsafe.from(native);
  const rootValue = own(scope, interfaceOutput(runtime, slot => automation.getRootElement(slot), IUIAutomationElement.IID));
  using root = projectAs(rootValue, IUIAutomationElement);
  assert.match(root.get_CurrentName(), /\S/);
  assert.match(root.get_CurrentClassName(), /\S/);
  // The desktop provider can expose a Window or a Pane (e.g. Windows 11).
  const type = root.get_CurrentControlType();
  assert.ok(type === 50032 || type === 50033, `Unexpected desktop control type: ${type}`);
  const hwnd = root.get_CurrentNativeWindowHandle();
  assert.equal(typeof hwnd, 'bigint');
  assert.notEqual(hwnd, 0n);
  assert.ok(root.get_CurrentProcessId() > 0);

  const condition = own(scope, interfaceOutput(runtime, slot => automation.createTrueCondition(slot), IUIAutomationCondition.IID));
  const result = own(scope, root.findFirst(TreeScope.TreeScope_Children, condition));
  if (!result.isNull()) {
    using child = projectAs(result, IUIAutomationElement);
    assert.ok(child.get_CurrentControlType() > 0);
  }
  console.log(`UI Automation desktop OK (control type ${type})`);
}

function queryOperatingSystem() {
  assert.equal(CLSID_WbemLocator.toLowerCase(), '4590f811-1d3a-11d0-891f-00aa004b2e24');
  using locator = new WbemLocator();
  using services = connectLocal(runtime, locator, IWbemServices, IClientSecurityUnsafe);
  using scope = new DisposableStack();
  const context = own(scope, runtime.DynCom.coCreateInstance(CLSID_WbemContext, IWbemContext.IID));
  const flags = Flags.WBEM_FLAG_FORWARD_ONLY | Flags.WBEM_FLAG_RETURN_IMMEDIATELY;
  const query = 'SELECT Caption, BuildNumber FROM Win32_OperatingSystem';
  const result = own(scope, services.execQuery('WQL', query, flags, context));
  using rows = IEnumWbemClassObjectUnsafe.from(result);
  const text = firstRow(runtime, rows, IWbemClassObjectUnsafe);
  assert.match(text, /instance of Win32_OperatingSystem/i);
  assert.match(text, /Caption\s*=\s*"[^"]+"/i);
  assert.match(text, /BuildNumber\s*=\s*"\d+"/i);
  console.log('WMI operating system row OK');
}

using diagnostics = watchDiagnostics('com');
using apartment = enterComApartment(1);
inspectDesktop();
try {
  queryOperatingSystem();
} catch (error) {
  // Only RPC_S_SERVER_UNAVAILABLE and ERROR_SERVICE_DISABLED allow a skip.
  const hr = error.hresult >>> 0;
  if (![0x800706ba, 0x80070422].includes(hr)) throw error;
  console.log(`SKIP local WMI: HRESULT 0x${hr.toString(16)}`);
}
