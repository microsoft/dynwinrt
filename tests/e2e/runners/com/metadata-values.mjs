// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { own } from '../../../../samples/js/com/com-helpers.mjs';
import {
  DynComPropVariant, DynComVariant, enterComApartment, projectAs,
} from '../../../../bindings/js/dist/com.js';
import { DynCom } from '../../../../bindings/js/dist/com-abi.js';
import { IWICMetadataReader, IWICMetadataWriter } from '../../e2e_generated/com/wic/com/index.mjs';
import {
  IPropertyBag, IWbemClassObject, IWbemQualifierSet,
} from '../../e2e_generated/com/automation/com/index.mjs';

const CLSID_WIC_IFD_METADATA_WRITER = 'b1ebfc28-c9bd-47a2-8d33-b948769777a7';
const CLSID_WIC_XMP_METADATA_WRITER = '1765e14e-1bd4-462e-b6b1-590bf1262ac6';
const CLSID_IN_MEMORY_PROPERTY_STORE = '9a02e012-6303-4e1e-b9a1-630f802592c5';
const CLSID_WBEM_CLASS_OBJECT = '9a653086-174f-11d2-b5f9-00104b703efd';

function projectOwned(value, type) {
  try {
    return projectAs(value, type);
  } finally {
    value.release();
  }
}

function activate(clsid, type) {
  return projectOwned(DynCom.coCreateInstance(clsid, type.IID), type);
}

const invalidInput = error => error.hresult === undefined;
const hresult = code => error => (error.hresult >>> 0) === code;

using diagnostics = watchDiagnostics('com');
using apartment = enterComApartment(1);

{
  using writer = activate(CLSID_WIC_IFD_METADATA_WRITER, IWICMetadataWriter);
  using reader = projectAs(writer, IWICMetadataReader);
  using id = DynComPropVariant.u16(256); // TIFF ImageWidth
  using width = DynComPropVariant.u32(123);
  assert.throws(() => writer.setValue(null, id, null), invalidInput);
  assert.throws(() => reader.getValue(null, null), invalidInput);
  writer.setValue(null, id, width);
  assert.equal(reader.getCount(), 1);
  using outputs = new DisposableStack();
  const [schema, tag, value] = reader.getValueByIndex(0).map(v => outputs.use(v));
  assert.deepEqual([schema.kind, tag.toNumber(), value.toNumber()], ['empty', 256, 123]);
  using output = reader.getValue(null, id);
  assert.equal(output.toNumber(), 123);
  writer.removeValue(null, id);
  assert.throws(() => reader.getValue(null, id), hresult(0x88982f40)); // WINCODEC_ERR_PROPERTYNOTFOUND
}

{
  using writer = activate(CLSID_WIC_XMP_METADATA_WRITER, IWICMetadataWriter);
  using schema = DynComPropVariant.string('http://ns.adobe.com/xap/1.0/');
  using id = DynComPropVariant.string('CreatorTool');
  using original = DynComPropVariant.string('sample');
  using updated = DynComPropVariant.string('updated');
  writer.setValue(schema, id, original);
  using outputs = new DisposableStack();
  const [savedSchema, savedId, savedValue] = writer.getValueByIndex(0).map(v => outputs.use(v));
  writer.setValueByIndex(0, schema, id, updated);
  using current = writer.getValue(schema, id);
  // The ABI accepts null here, but XMP requires a namespace. Expect native E_INVALIDARG.
  assert.throws(() => writer.setValueByIndex(0, null, id, updated), hresult(0x80070057));
  writer.removeValueByIndex(0);
  assert.throws(() => writer.getValueByIndex(0), hresult(0x88982f40));
  // All three strings must remain independently owned after replacement and removal.
  assert.equal(savedSchema.toStringValue(), schema.toStringValue());
  assert.equal(savedId.toStringValue(), 'CreatorTool');
  assert.equal(savedValue.toStringValue(), 'sample');
  assert.equal(current.toStringValue(), 'updated');
}

{
  using bag = activate(CLSID_IN_MEMORY_PROPERTY_STORE, IPropertyBag);
  assert.throws(() => bag.write('Test', null), invalidInput);
  assert.throws(() => bag.read('Test', null), hresult(0x80004005)); // E_FAIL: absent
  {
    using text = DynComVariant.bstr('sample');
    bag.write('Test', text);
  }
  using first = bag.read('Test', null);
  using number = DynComVariant.i32(-123);
  bag.write('Test', number);
  using second = bag.read('Test', null);
  assert.equal(first.toStringValue(), 'sample');
  assert.equal(second.toNumber(), -123);
}

{
  // A fresh class has no qualifiers and needs no WMI service or provider.
  using object = activate(CLSID_WBEM_CLASS_OBJECT, IWbemClassObject);
  assert.throws(() => object.get('Demo', 1), /must be zero/);
  assert.throws(() => object.getNames(null, 1, null), /requires qualifierName/);
  assert.throws(() => object.getNames('Test', 3, null), /requires pQualifierVal/);
  object.put('Demo', 0, null, 3); // CIM_SINT32
  using names = object.getNames(null, 0, null);
  assert.ok(names.toStrings().includes('Demo'));
  using references = new DisposableStack();
  const snapshot = own(references, object.clone());
  assert.equal(object.compareTo(0, snapshot), 0);
  using number = DynComVariant.i32(42);
  object.put('Demo', 0, number, 0);
  assert.equal(object.compareTo(0, snapshot), 0x40003); // WBEM_S_DIFFERENT
  assert.equal(object.inheritsFrom('NotBase'), 1);
  object.putMethod('Sample', 0, null, null);
  object.beginMethodEnumeration(0);
  try {
    const [status, method, inSig, outSig] = object.nextMethod(0);
    own(references, inSig);
    own(references, outSig);
    assert.deepEqual([status, method, inSig.isNull(), outSig.isNull()], [0, 'Sample', true, true]);
    assert.deepEqual(object.nextMethod(0), [0x40005]);
  } finally {
    object.endMethodEnumeration();
  }
  using qualifiers = projectOwned(object.getQualifierSet(), IWbemQualifierSet);
  assert.throws(() => qualifiers.get('Test', 0), hresult(0x80041002)); // WBEM_E_NOT_FOUND
  using input = DynComVariant.bstr('sample');
  qualifiers.put('Test', input, 1); // WBEM_FLAVOR_FLAG_PROPAGATE_TO_INSTANCE
  const [value, flavor] = qualifiers.get('Test', 0);
  using saved = value;
  using qualifierNames = qualifiers.getNames(0);
  assert.deepEqual(qualifierNames.toStrings(), ['Test']);
  assert.equal(saved.toStringValue(), 'sample');
  assert.equal(flavor, 1);
  qualifiers.beginEnumeration(0);
  try {
    const [hr, name, output, flags] = qualifiers.next(0);
    using item = output;
    assert.deepEqual([hr, name, item.toStringValue(), flags], [0, 'Test', 'sample', 1]);
    assert.deepEqual(qualifiers.next(0), [0x40005]); // WBEM_S_NO_MORE_DATA
  } finally {
    qualifiers.endEnumeration();
  }
}

console.log('metadata-values ok');
