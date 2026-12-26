// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { statSync } from 'node:fs';
import { basename } from 'node:path';
import { fileURLToPath } from 'node:url';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { DynComPropVariant, enterComApartment, projectAs } from '../../../../bindings/js/dist/com.js';
import { own } from '../../../../samples/js/com/com-helpers.mjs';
import { DynCom } from '../../../../bindings/js/dist/com-abi.js';
import { shCreateItemFromParsingName } from '../../e2e_generated/win32/win32/windows/win32/ui/shell/Apis.js';
import {
  createPROPERTYKEY,
  IID_IPropertyStore,
  IPropertyStore,
} from '../../e2e_generated/com/shell/com/windows/win32/ui/shell/properties-system/IPropertyStore.js';
import { IShellItem2, PROPERTYKEY, PROPERTYKEYArray, SFGAO_FLAGS } from '../../e2e_generated/com/shell/com/index.mjs';

const CLSID_SHELL_LINK = '00021401-0000-0000-c000-000000000046';
const VT_LPWSTR = 31;
const expected = 'Microsoft.DynWinRT.E2E.PropertyStore';
using diagnostics = watchDiagnostics('com');
using apartment = enterComApartment(1);

{
  const path = fileURLToPath(import.meta.url);
  const { status, shellItem } = shCreateItemFromParsingName(path, null);
  try {
    assert.equal(status, 0);
    using item = projectAs(shellItem, IShellItem2);
    using fileNameKey = new PROPERTYKEY({ fmtid: '41cf5ae0-f75a-4806-bd87-59c7d9248eb9', pid: 100 });
    using sizeKey = new PROPERTYKEY({ fmtid: 'b725f130-47ef-101a-a5f1-02608c9eebac', pid: 12 });
    assert.equal(item.getString(fileNameKey), basename(path));
    assert.equal(item.getUInt64(sizeKey), statSync(path, { bigint: true }).size);
    assert.deepEqual(item.compare(shellItem, 0), [0, 0]);
    const mask = SFGAO_FLAGS.SFGAO_FILESYSTEM | SFGAO_FLAGS.SFGAO_FOLDER;
    const [hr, attributes] = item.getAttributes(mask);
    assert.equal(hr, 1); // S_FALSE: this file is not a folder.
    assert.equal(attributes & mask, SFGAO_FLAGS.SFGAO_FILESYSTEM);
    using keys = PROPERTYKEYArray.from([fileNameKey, sizeKey]);
    using scope = new DisposableStack();
    const storeValue = own(scope, item.getPropertyStoreForKeys(keys, 0, IPropertyStore.IID.toString()));
    using selected = projectAs(storeValue, IPropertyStore);
    using selectedName = selected.getValue(fileNameKey);
    assert.equal(selectedName.toStringValue(), basename(path));
    using fileName = item.getProperty(fileNameKey);
    assert.equal(fileName.vartype, VT_LPWSTR);
    assert.equal(fileName.toStringValue(), basename(path));
  } finally {
    shellItem?.release();
  }
}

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
