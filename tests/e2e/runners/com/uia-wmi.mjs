// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { enterComApartment, projectAs, setProxyImpersonation } from '../../../../bindings/js/dist/com.js';
import * as runtime from '../../../../bindings/js/dist/com-unsafe.js';
import { interfaceOutput, own } from '../../../../samples/js/com/com-helpers.mjs';
import {
  CLSID_WbemLocator, IUIAutomationCondition, IUIAutomationElement,
  IEnumWbemClassObject, IWbemClassObject, IWbemServices, TreeScope, WbemContext, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags,
} from '../../e2e_generated/com/automation/com/index.mjs';
import {
  IUIAutomationUnsafe,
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
  using scope = new DisposableStack();
  const connection = own(scope, locator.connectServer('ROOT\\CIMV2', null, null, null, 0, null, null));
  setProxyImpersonation(connection);
  using services = projectAs(connection, IWbemServices);
  using context = new WbemContext();
  const flags = Flags.WBEM_FLAG_FORWARD_ONLY | Flags.WBEM_FLAG_RETURN_IMMEDIATELY;
  const query = 'SELECT Caption, Version FROM Win32_OperatingSystem';
  const result = own(scope, services.execQuery('WQL', query, flags, own(scope, context.clone())));
  using rows = projectAs(result, IEnumWbemClassObject);
  const [status, items] = rows.next(5000, 1);
  using row = items[0];
  assert.equal(status, 0);
  assert.ok(row instanceof IWbemClassObject);
  using caption = row.get('Caption', 0)[0];
  using version = row.get('Version', 0)[0];
  assert.match(caption.toStringValue(), /\S/);
  assert.match(version.toStringValue(), /^\d+\.\d+/);
  const properties = new Map();
  row.beginEnumeration(0);
  try {
    for (;;) {
      const entry = row.next(0);
      if (entry[0] === 0x40005) {
        assert.deepEqual(entry, [0x40005]);
        break;
      }
      using value = entry[2];
      assert.equal(entry[0], 0);
      if (entry[1] === 'Caption' || entry[1] === 'Version') properties.set(entry[1], value.toStringValue());
    }
  } finally {
    row.endEnumeration();
  }
  assert.equal(properties.get('Caption'), caption.toStringValue());
  assert.equal(properties.get('Version'), version.toStringValue());
  assert.deepEqual(rows.next(5000, 2), [1, []]);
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
