// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
//
// Wave 8 E2E parity (JS):
// Live stock-Windows generated `*Unsafe` v2 companion invocation (WIC in-memory CPU path):
// - 3-layer boundary & manifest/schema v14 checks
// - IWICBitmapLockUnsafe: metadata-complete + manual pointerOutput ({ ownership: 'borrowed' })
// - IWICBitmapEncoderUnsafe: metadata-complete + pre-dispatch InterfaceReplacement rollback + live HRESULT error

import assert from 'node:assert/strict';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  enterComApartment,
  projectAs,
} from '../../../../bindings/js/dist/com.js';
import { DynCom } from '../../../../bindings/js/dist/com-abi.js';
import {
  DynComRaw,
  DynComRawMemory,
  DynComRawOwnedComPointer,
} from '../../../../bindings/js/dist/com-unsafe.js';
import * as safeWicBarrel from '../../e2e_generated/com/wic/com/index.mjs';
import * as unsafeWicBarrel from '../../e2e_generated/com/wic/com/unsafe/index.mjs';

const {
  IID_IWICImagingFactory,
  IWICBitmap,
  IWICImagingFactory,
  IWICStream,
  WICRect,
} = safeWicBarrel;
const {
  IWICBitmapEncoderUnsafe,
  IWICBitmapLockUnsafe,
  UnsafeInterfaceReplacementResult,
  UnsafeOwnedHandle,
  UnsafeOwnedPointer,
} = unsafeWicBarrel;

const CLSID_WIC_IMAGING_FACTORY = 'cacaf262-9370-4615-a13b-9f5539da4c0a';
const GUID_WIC_PIXEL_FORMAT_32BPP_BGRA = '6fddc324-4e03-4bfe-b185-3d77768dc90f';
const GUID_CONTAINER_FORMAT_PNG = '1b7cfaf4-713f-473c-bbcd-6137425faeaf';
const GUID_VENDOR_MICROSOFT = 'f0e749ca-edef-4589-a73a-ee0e626a2a2b';
const WIC_BITMAP_LOCK_READ = 1;
const WIC_BITMAP_ENCODER_NO_CACHE = 2;

function guidToBytesLE(guidStr) {
  const parts = guidStr.split('-');
  const buf = Buffer.alloc(16);
  buf.writeUInt32LE(parseInt(parts[0], 16), 0);
  buf.writeUInt16LE(parseInt(parts[1], 16), 4);
  buf.writeUInt16LE(parseInt(parts[2], 16), 6);
  const tail = Buffer.from(parts[3] + parts[4], 'hex');
  tail.copy(buf, 8);
  return buf;
}

// --------------------------------------------------------------------------
// 1. 3-layer boundary, manifest v8, support schema v14, and v2 barrel checks
// --------------------------------------------------------------------------
assert.equal('IWICBitmapLockUnsafe' in safeWicBarrel, false);
assert.equal('IWICBitmapEncoderUnsafe' in safeWicBarrel, false);
assert.equal(typeof IWICBitmapLockUnsafe, 'function');
assert.equal(typeof IWICBitmapEncoderUnsafe, 'function');
assert.equal(typeof UnsafeOwnedPointer, 'function');
assert.equal(typeof UnsafeOwnedHandle, 'function');
assert.equal(typeof UnsafeInterfaceReplacementResult, 'function');
for (const legacy of [
  'UnsafePointee',
  'UnsafeCountedBuffer',
  'UnsafeRawCall',
  'UnsafePointerOutput',
  'UnsafeHandleOutput',
  'UnsafeInterfaceReplacement',
]) {
  assert.equal(legacy in unsafeWicBarrel, false, `Legacy v1 export leaked: ${legacy}`);
}

const runnerDir = dirname(fileURLToPath(import.meta.url));
const wicComRoot = join(runnerDir, '..', '..', 'e2e_generated', 'com', 'wic', 'com');
const manifest = JSON.parse(readFileSync(join(wicComRoot, '.dynwinrt-com-manifest.json'), 'utf8'));
assert.equal(manifest.version, 8);
const support = JSON.parse(readFileSync(join(wicComRoot, 'unsafe', 'support.json'), 'utf8'));
assert.equal(support.schemaVersion, 14);
for (const iface of support.interfaces) {
  for (const method of iface.methods) {
    for (const req of method.strategyRequirements) {
      assert.notEqual(req.strategy, 'unmodeledManualContract');
      assert.notEqual(req.strategy, 'UnsafeRawCall');
    }
  }
}

using diagnostics = watchDiagnostics('com');
using apartment = enterComApartment(0);

// --------------------------------------------------------------------------
// 2. Live IWICBitmap -> IWICBitmapLockUnsafe (metadata-complete + v2 pointerOutput)
// --------------------------------------------------------------------------
const width = 4;
const height = 2;
const stride = width * 4;
const expectedPixels = Buffer.from(Array.from({ length: stride * height }, (_, i) => i));

const rawFactory = DynCom.coCreateInstance(CLSID_WIC_IMAGING_FACTORY, IID_IWICImagingFactory);
let factory;
try {
  factory = IWICImagingFactory._fromNative(rawFactory);
} finally {
  rawFactory.release();
}
using _factory = factory;

{
  const rawBmp = factory.createBitmapFromMemory(
    width,
    height,
    GUID_WIC_PIXEL_FORMAT_32BPP_BGRA,
    stride,
    expectedPixels,
  );
  try {
    using bmp = projectAs(rawBmp, IWICBitmap);
    using lockRect = new WICRect({ x: 0, y: 0, width, height });
    const rawLock = bmp.lock(lockRect, WIC_BITMAP_LOCK_READ);
    try {
      using lockUnsafe = IWICBitmapLockUnsafe.from(rawLock);
      using wMem = DynComRawMemory.allocate(4, 4);
      using hMem = DynComRawMemory.allocate(4, 4);
      lockUnsafe.getSize(wMem, hMem);
      assert.equal(wMem.readU32(0), width);
      assert.equal(hMem.readU32(0), height);

      using strideMem = DynComRawMemory.allocate(4, 4);
      lockUnsafe.getStride(strideMem);
      assert.equal(strideMem.readU32(0), stride);

      using fmtMem = DynComRawMemory.allocate(16, 4);
      lockUnsafe.getPixelFormat(fmtMem);
      assert.deepEqual(fmtMem.readBytes(0, 16), guidToBytesLE(GUID_WIC_PIXEL_FORMAT_32BPP_BGRA));

      // Manual v2 pointerOutput with required { ownership: 'borrowed' }.
      using cbMem = DynComRawMemory.allocate(4, 4);
      const dataPtr = lockUnsafe.getDataPointer(cbMem, { ownership: 'borrowed' });
      assert.equal(cbMem.readU32(0), expectedPixels.length);
      assert.equal(dataPtr.isNull, false);

      using pixelView = DynComRawMemory.fromUnsafePointer(dataPtr, expectedPixels.length, 1);
      assert.deepEqual(pixelView.readBytes(0, expectedPixels.length), expectedPixels);

      // Pre-dispatch fail-closed checks: missing options & overlapping writable spans.
      assert.throws(() => lockUnsafe.getDataPointer(cbMem));
      const ptrSize = DynComRaw.pointerSize();
      using overlap = DynComRawMemory.allocate(ptrSize, ptrSize);
      assert.throws(
        () => lockUnsafe.getDataPointer(overlap, { ownership: 'borrowed', slot: overlap }),
        /overlap/i,
      );
    } finally {
      rawLock.release();
    }
  } finally {
    rawBmp.release();
  }
}

// --------------------------------------------------------------------------
// 3. Live IWICBitmapEncoderUnsafe (getContainerFormat, initialize, pre-dispatch rollback, HRESULT)
// --------------------------------------------------------------------------
const GENERIC_WRITE = 0x40000000;
const tmpDir = mkdtempSync(join(tmpdir(), 'dynwinrt-w8-wic-'));
try {
  const rawEncoder = factory.createEncoder(GUID_CONTAINER_FORMAT_PNG, GUID_VENDOR_MICROSOFT);
  let encoder;
  try {
    encoder = IWICBitmapEncoderUnsafe.from(rawEncoder);
  } finally {
    rawEncoder.release();
  }
  using _encoder = encoder;

  using fmtMem = DynComRawMemory.allocate(16, 4);
  encoder.getContainerFormat(fmtMem);
  assert.deepEqual(fmtMem.readBytes(0, 16), guidToBytesLE(GUID_CONTAINER_FORMAT_PNG));

  const rawStream = factory.createStream();
  try {
    using stream = projectAs(rawStream, IWICStream);
    stream.initializeFromFilename(join(tmpDir, 'out.png'), GENERIC_WRITE);
    encoder.initialize(rawStream, WIC_BITMAP_ENCODER_NO_CACHE);

    // Pre-dispatch InterfaceReplacement rollback check ONLY: overlapping frame/options slots
    // intentionally reject BEFORE native IWICBitmapEncoder::CreateNewFrame is ever entered.
    // Do not call live CreateNewFrame with a populated InterfaceReplacement owner — WIC requires
    // ppIEncoderOptions to be NULL or a pointer to NULL.
    const ptrSize = DynComRaw.pointerSize();
    using owner = DynComRawOwnedComPointer.addRef(rawStream);
    const originalAddr = owner.address;
    using sharedSlot = DynComRawMemory.allocate(ptrSize, ptrSize);
    assert.throws(
      () =>
        encoder.createNewFrame(sharedSlot, {
          owner,
          mode: 'consumesOld',
          slot: sharedSlot,
        }),
      /overlap/i,
    );
    assert.equal(owner.released, false);
    assert.equal(owner.address, originalAddr);

    // Live WIC HRESULT failure: Commit() before adding any frame fails with negative HRESULT.
    assert.throws(
      () => encoder.commit(),
      (error) => typeof error.hresult === 'number' && error.hresult < 0,
    );
  } finally {
    rawStream.release();
  }
} finally {
  rmSync(tmpDir, { recursive: true, force: true });
}

console.log('wave8-unsafe-companion ok');
