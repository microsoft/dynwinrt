// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { DynComSafeArray, enterComApartment, projectAs, setProxyImpersonation } from '../../../../bindings/js/dist/com.js';
import { DynCom } from '../../../../bindings/js/dist/com-abi.js';
import { own } from '../../../../samples/js/com/com-helpers.mjs';
import {
  CLSID_WbemLocator, IUIAutomation, IUIAutomationAndCondition, IUIAutomationCondition, IUIAutomationElement, RECT,
  IEnumWbemClassObject, IWbemClassObject, IWbemServices, TreeScope, WbemContext, WbemLocator, WBEM_GENERIC_FLAG_TYPE as Flags,
} from '../../e2e_generated/com/automation/com/index.mjs';

function inspectDesktop() {
  // Force separate parses of RECT at registration and extraction in this isolated process.
  const layout = { size: 4, alignment: 4, fields: [{ name: 'x', offset: 0, count: 1, type: { kind: 'i32' } }] };
  for (let i = 0; i < 4096; ++i) {
    DynCom.nativeStructType(JSON.stringify({ name: `Test.Pod${i}`, x86: layout, x64: layout, arm64: layout }));
  }
  const clsid = 'ff48dba4-60ef-4201-aa87-54103eef594e';
  using scope = new DisposableStack();
  const native = own(scope, DynCom.coCreateInstance(clsid, IUIAutomation.IID));
  using automation = projectAs(native, IUIAutomation);
  using root = projectAs(own(scope, automation.getRootElement()), IUIAutomationElement);
  assert.match(root.get_CurrentName(), /\S/);
  assert.match(root.get_CurrentClassName(), /\S/);
  // The desktop provider can expose a Window or a Pane (e.g. Windows 11).
  const type = root.get_CurrentControlType();
  assert.ok(type === 50032 || type === 50033, `Unexpected desktop control type: ${type}`);
  const hwnd = root.get_CurrentNativeWindowHandle();
  assert.equal(typeof hwnd, 'bigint');
  assert.notEqual(hwnd, 0n);
  assert.ok(root.get_CurrentProcessId() > 0);

  let children;
  {
    using inputs = new DisposableStack();
    const condition = own(inputs, automation.createTrueCondition());
    const combined = own(inputs, automation.createAndCondition(condition, condition));
    using filter = projectAs(combined, IUIAutomationAndCondition);
    children = filter.getChildrenAsNativeArray().map(child => scope.use(child));
    const result = own(inputs, root.findFirst(TreeScope.TreeScope_Children, combined));
    if (!result.isNull()) {
      using child = projectAs(result, IUIAutomationElement);
      assert.ok(child.get_CurrentControlType() > 0);
    }
  }
  // Each returned reference must remain usable after releasing the parent and its inputs.
  assert.equal(children.length, 2);
  for (const child of children) {
    assert.ok(child instanceof IUIAutomationCondition);
    using view = projectAs(child, IUIAutomationCondition);
  }
  using ints = DynComSafeArray.i32([-7, 0, 42]);
  assert.deepEqual(automation.intSafeArrayToNativeArray(ints), [-7, 0, 42]);
  using coords = DynComSafeArray.f64([0, 0, 30, 40, 0, 0, 50, 60]);
  const rects = automation.safeArrayToRectNativeArray(coords).map(rect => scope.use(rect));
  assert.ok(rects.every(rect => rect instanceof RECT));
  assert.deepEqual(rects.map(r => [r.left, r.top, r.right, r.bottom]), [[0, 0, 30, 40], [0, 0, 50, 60]]);
  using variant = automation.rectToVariant(rects[0]);
  using copy = automation.variantToRect(variant);
  assert.deepEqual([copy.left, copy.top, copy.right, copy.bottom], [0, 0, 30, 40]);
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
