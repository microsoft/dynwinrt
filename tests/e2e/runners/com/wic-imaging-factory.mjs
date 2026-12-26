// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { getRuntimeDiagnostics } from '../../../../bindings/js/dist/winrt.js';
import { enterComApartment, projectAs } from '../../../../bindings/js/dist/com.js';
import { DynCom, DynComMethodSig, WinGuid } from '../../../../bindings/js/dist/com-unsafe.js';
import {
  IID_IWICImagingFactory,
  IWICBitmapFrameEncode,
  IWICImagingFactory,
  IWICStream,
} from '../../e2e_generated/com/wic/com/index.mjs';
import { IWICBitmapEncoderUnsafe } from '../../e2e_generated/com/wic/com/unsafe/index.mjs';

const CLSID_WIC_IMAGING_FACTORY = 'cacaf262-9370-4615-a13b-9f5539da4c0a';
const PNG = '1b7cfaf4-713f-473c-bbcd-6137425faeaf';
const MICROSOFT = 'f0e749ca-edef-4589-a73a-ee0e626a2a2b';
const BGRA = '6fddc324-4e03-4bfe-b185-3d77768dc90f';
const IID_IPropertyBag2 = WinGuid.parse('22f55882-280b-11d0-a8a9-00a0c90c2004');

using apartment = enterComApartment(1);

const before = getRuntimeDiagnostics().com;
const png = Buffer.alloc(4096);
function encodePixel() {
  using refs = new DisposableStack();
  const own = value => refs.adopt(value, ref => ref.release());
  const rawFactory = own(DynCom.coCreateInstance(CLSID_WIC_IMAGING_FACTORY, IID_IWICImagingFactory));
  using factory = projectAs(rawFactory, IWICImagingFactory);
  const stream = own(factory.createStream());
  assert.equal(stream.isNull(), false);
  // Keep the writable backing bytes alive until the stream and encoder are released.
  DynCom.registerIUnknownInterface('IWICStream', IWICStream.IID)
    .addMethodAt(16, 'InitializeFromMemory', new DynComMethodSig()
      .addIn(DynCom.pointerType()).addIn(DynCom.u32Type()))
    .method(16).invoke(stream, [DynCom.pointer(png), DynCom.u32(png.length)]);
  const rawEncoder = own(factory.createEncoder(PNG, MICROSOFT));
  using encoder = IWICBitmapEncoderUnsafe.from(rawEncoder);
  encoder.initialize(stream, 2); // WICBitmapEncoderNoCache
  // WIC requires an initially NULL IPropertyBag2* slot and returns an owned default bag.
  const createFrame = DynCom.registerIUnknownInterface('IWICBitmapEncoder', IWICBitmapEncoderUnsafe.iid)
    .addMethodAt(10, 'CreateNewFrame', new DynComMethodSig()
      .addOut(DynCom.interfaceType(IWICBitmapFrameEncode.IID)).addOut(DynCom.interfaceType(IID_IPropertyBag2)))
    .method(10);
  const [rawFrame, options] = createFrame.invokeAll(rawEncoder, []).map(own);
  using frame = projectAs(rawFrame, IWICBitmapFrameEncode);
  frame.initialize(options);
  frame.setSize(1, 1);
  assert.throws(() => frame.setPixelFormat(null), /cannot be null/);
  const format = frame.setPixelFormat(BGRA);
  assert.ok(format instanceof WinGuid);
  assert.equal(format.toString().toLowerCase(), BGRA);
  frame.writePixels(1, 4, Buffer.from([0, 0, 255, 255]));
  frame.commit();
  encoder.commit();
}
encodePixel();
assert.deepEqual(png.subarray(0, 8), Buffer.from('89504e470d0a1a0a', 'hex'));
assert.ok(png.indexOf('IDAT') > 0 && png.indexOf('IEND') > png.indexOf('IDAT'));
assert.equal(getRuntimeDiagnostics().com.references, before.references);
// Primitive argument/result carriers are finalized by V8, unlike the owned references above.
for (let i = 0; i < 10 && getRuntimeDiagnostics().com.values !== before.values; i++) {
  global.gc();
  await new Promise(resolve => setImmediate(resolve));
}
assert.deepEqual(getRuntimeDiagnostics().com, before);

console.log('wic-imaging-factory ok');
