// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { enterComApartment } from '../../../../bindings/js/dist/com.js';
import {
  DynCom,
  DynComPropVariant,
} from '../../../../bindings/js/dist/com-unsafe.js';
import {
  createPROPERTYKEY,
  IID_IPropertyStore,
  IPropertyStore,
} from '../../e2e_generated/com/shell/com/windows/win32/ui/shell/properties-system/IPropertyStore.js';
import { PROPERTYKEY } from '../../e2e_generated/com/shell/com/index.mjs';

const CLSID_SHELL_LINK = '00021401-0000-0000-c000-000000000046';
const VT_LPWSTR = 31;
const expected = 'Microsoft.DynWinRT.E2E.PropertyStore';
using diagnostics = watchDiagnostics('com');
using apartment = enterComApartment(1);
const key = createPROPERTYKEY(
  Buffer.from('55284c9f799f394ba8d0e1d42de1d5f305000000', 'hex'),
);

const native = DynCom.coCreateInstance(CLSID_SHELL_LINK, IID_IPropertyStore);
const store = IPropertyStore._fromNative(native);
native.release();

try {
  const input = DynComPropVariant.string(expected);
  try {
    store.setValue(key, input);
  } finally {
    input.release();
  }

  const output = store.getValue(key);
  try {
    assert.equal(output.vartype, VT_LPWSTR);
    assert.equal(output.kind, 'string');
    assert.equal(output.toStringValue(), expected);
  } finally {
    output.release();
  }

  using keywordsKey = new PROPERTYKEY({ fmtid: 'f29f85e0-4ff9-1068-ab91-08002b27b3d9', pid: 5 });
  const keywords = ['dynwinrt', '東京'];
  {
    using values = DynComPropVariant.stringVector(keywords);
    store.setValue(keywordsKey, values);
  }
  store.commit();
  using saved = store.getValue(keywordsKey);
  assert.equal(saved.vartype, 0x1000 | VT_LPWSTR);
  assert.deepEqual(saved.toStrings(), keywords);
} finally {
  store.release();
}

console.log('property-store ok');
