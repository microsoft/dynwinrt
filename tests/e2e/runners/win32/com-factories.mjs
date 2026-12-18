// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFileSync, rmSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { isMissingMediaFoundation } from "../../../../bindings/js/__test__/helpers/optional-media-foundation.mjs";
import { enterComApartment, WinGuid } from "../../../../bindings/js/dist/com.js";
import { DynWinRtValue } from "../../../../bindings/js/dist/winrt.js";
import { IStream } from "../../e2e_generated/com/stream/com/windows/win32/system/com/IStream.js";
import {
  initializeMediaFoundation, mfCreateMediaType, mfCreateSample,
} from "../../e2e_generated/win32/win32/windows/win32/media/media-foundation/Apis.js";
import {
  coIsHandlerConnected, createAntiMoniker, createBindCtx, createFileMoniker, createItemMoniker,
} from "../../e2e_generated/win32/win32/windows/win32/system/com/Apis.js";
import {
  shCreateStreamOnFileEx, shCreateStreamOnFileW,
} from "../../e2e_generated/win32/win32/windows/win32/ui/shell/Apis.js";

const IID_IBindCtx = "0000000e-0000-0000-c000-000000000046";
const IID_IMoniker = "0000000f-0000-0000-c000-000000000046";
const IID_IMFSample = "c40a00f2-b93a-4d80-ae8c-5a1c634f58e4";
const IID_IMFMediaType = "44ae0fa8-ea31-4109-8d2e-4cae4997c555";

function checkInterface(value, iid) {
  assert(value instanceof DynWinRtValue);
  assert.equal(typeof coIsHandlerConnected(value), "boolean");
  const queried = value.cast(WinGuid.parse(iid));
  queried.release();
}

function checkFactory(call, value, iid) {
  try {
    assert.equal(call.status, 0);
    checkInterface(value, iid);
  } finally {
    value?.release();
  }
}

function projectStream(call) {
  try {
    assert.equal(call.status, 0);
    assert(call.stream instanceof DynWinRtValue);
    assert.equal(typeof coIsHandlerConnected(call.stream), "boolean");
    return IStream._fromNative(call.stream);
  } finally {
    // The generated wrapper must keep its own QI reference.
    call.stream?.release();
  }
}

function checkStreams(path) {
  const STGM_SHARE_EXCLUSIVE = 0x10;
  const STGM_CREATE_READWRITE = 0x1002;
  const FILE_ATTRIBUTE_NORMAL = 0x80;
  const missing = shCreateStreamOnFileW(path, STGM_SHARE_EXCLUSIVE);
  assert(missing.status < 0);
  assert.equal(missing.stream, null);

  const payload = Buffer.from("Flat Win32 → IStream\0JS");
  const writer = projectStream(shCreateStreamOnFileEx(
    path, STGM_CREATE_READWRITE | STGM_SHARE_EXCLUSIVE, FILE_ATTRIBUTE_NORMAL, true,
  ));
  try {
    assert.deepEqual(writer.write(payload), [0, payload.length]);
    assert.equal(writer.seek(0n, 0), 0n);
    assert.deepEqual(writer.read(Buffer.alloc(payload.length)), [0, payload]);
    const stat = writer.stat(1);
    try {
      assert.equal(stat.size, BigInt(payload.length));
    } finally {
      stat.release();
    }
  } finally {
    writer.release();
  }
  assert.deepEqual(readFileSync(path), payload);
  const reader = projectStream(shCreateStreamOnFileW(path, STGM_SHARE_EXCLUSIVE));
  try {
    assert.deepEqual(reader.read(Buffer.alloc(payload.length)), [0, payload]);
  } finally {
    reader.release();
  }
}

function checkMediaFoundation() {
  let mf;
  try {
    mf = initializeMediaFoundation();
  } catch (error) {
    if (!isMissingMediaFoundation(error)) throw error;
    console.log(`SKIP optional Media Foundation factories: ${error.message}`);
    return;
  }
  let sample, mediaType;
  try {
    try {
      sample = mfCreateSample(mf);
      mediaType = mfCreateMediaType(mf);
    } finally {
      mf.close();
    }
    assert.equal(sample.status, 0);
    assert.equal(mediaType.status, 0);
    assert.throws(() => mfCreateSample(mf), /context is closed/);
    checkInterface(sample.sample, IID_IMFSample);
    checkInterface(mediaType.mediaType, IID_IMFMediaType);
  } finally {
    mediaType?.mediaType?.release();
    sample?.sample?.release();
  }
}

const path = fileURLToPath(new URL(`../../e2e_generated/stream-流-${randomUUID()}.bin`, import.meta.url));
const apartment = enterComApartment(1);
try {
  try {
    checkStreams(path);
    const ctx = createBindCtx();
    checkFactory(ctx, ctx.bindCtx, IID_IBindCtx);
    const file = createFileMoniker(path);
    checkFactory(file, file.moniker, IID_IMoniker);
    const item = createItemMoniker("!", "part");
    checkFactory(item, item.moniker, IID_IMoniker);
    const anti = createAntiMoniker();
    checkFactory(anti, anti.moniker, IID_IMoniker);
  } finally {
    rmSync(path, { force: true });
  }
  checkMediaFoundation();
} finally {
  apartment.dispose();
}
console.log("PASS flat Win32 → Classic COM factories");
