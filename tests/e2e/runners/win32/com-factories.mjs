// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFileSync, rmSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { isMissingMediaFoundation } from "../../../../bindings/js/__test__/helpers/optional-media-foundation.mjs";
import { DynComSafeArray, DynComVariant, enterComApartment, WinGuid } from "../../../../bindings/js/dist/com.js";
import { DynCom } from "../../../../bindings/js/dist/com-abi.js";
import { DynComRawOwnedComPointer, DynComRawPointer } from "../../../../bindings/js/dist/com-unsafe.js";
import { DynWin32, DynWin32Function } from "../../../../bindings/js/dist/win32-abi.js";
import { DynWinRtValue } from "../../../../bindings/js/dist/winrt.js";
import { IMFSample } from "../../e2e_generated/com/stream/com/windows/win32/media/media-foundation/IMFSample.js";
import { IBindCtx } from "../../e2e_generated/com/stream/com/windows/win32/system/com/IBindCtx.js";
import { IStream } from "../../e2e_generated/com/stream/com/windows/win32/system/com/IStream.js";
import {
  initializeMediaFoundation, mfCreateMediaType, mfCreateSample,
} from "../../e2e_generated/win32/win32/windows/win32/media/media-foundation/Apis.js";
import {
  coIsHandlerConnected, createAntiMoniker, createBindCtx, createFileMoniker, createItemMoniker,
} from "../../e2e_generated/win32/win32/windows/win32/system/com/Apis.js";
import {
  iUnknown_SetSite, shCreateStreamOnFileEx, shCreateStreamOnFileW,
} from "../../e2e_generated/win32/win32/windows/win32/ui/shell/Apis.js";

const CLSID_ShellLink = "00021401-0000-0000-c000-000000000046";
const IID_IShellLinkW = "000214f9-0000-0000-c000-000000000046";
const IID_IBindCtx = "0000000e-0000-0000-c000-000000000046";
const IID_IMoniker = "0000000f-0000-0000-c000-000000000046";
const IID_IMFSample = "c40a00f2-b93a-4d80-ae8c-5a1c634f58e4";
const IID_IMFMediaType = "44ae0fa8-ea31-4109-8d2e-4cae4997c555";

function checkInterface(value, iid) {
  assert(value instanceof DynWinRtValue);
  assert.equal(typeof coIsHandlerConnected(value), "boolean");
  const queried = value.cast(WinGuid.parse(iid));
  try {
    assert.equal(typeof coIsHandlerConnected(queried), "boolean");
  } finally {
    queried.release();
  }
}

function checkSite(sample, mediaType) {
  const link = DynCom.coCreateInstance(CLSID_ShellLink, WinGuid.parse(IID_IShellLinkW));
  let ordinary;
  try {
    ordinary = createBindCtx().bindCtx;
    assert.equal(iUnknown_SetSite(link, ordinary).status, 0);
    for (const retained of [sample, mediaType]) {
      assert.throws(() => iUnknown_SetSite(link, retained), /subsystem-dependent/);
    }
    // An opt-in borrow prepared for CoIsHandlerConnected cannot be repurposed.
    const iid = "00000000-0000-0000-c000-000000000046";
    const setSite = DynWin32Function.bind({
      dll: "shlwapi.dll",
      entryPoint: "IUnknown_SetSite",
      parameters: [{ type: "pointer", direction: "in" }, { type: "pointer", direction: "in" }],
      returnType: "i32",
    });
    const receiver = DynWin32.comObject(link, iid);
    let borrowed;
    try {
      borrowed = DynWin32.comObject(sample, iid, false, true);
      assert.throws(() => setSite.invokeI32([receiver, borrowed]), /subsystem-dependent/);
    } finally {
      if (borrowed) DynWin32.releaseComInput(borrowed);
      DynWin32.releaseComInput(receiver);
    }
    assert.equal(iUnknown_SetSite(link, null).status, 0);
  } finally {
    link.release();
    ordinary?.release();
  }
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

// Invoke the same owned-output contract without opening a new MF context.
function bindSampleProbe() {
  const value = { kind: "defined", ownership: { kind: "value" }, delivery: "deliver" };
  const iid = [...Buffer.from(IID_IMFSample.replaceAll("-", ""), "hex")];
  const plan = DynWin32Function.bind({
    dll: "MFPlat.dll",
    entryPoint: "MFCreateSample",
    parameters: [{ type: "pointer", direction: "out" }],
    returnType: "i32",
    successRule: "nonnegative",
    callContractDescriptor: JSON.stringify({
      version: 3,
      results: [
        { target: { kind: "return" }, onSuccess: value, onFailure: value, overrides: [] },
        {
          target: { kind: "parameter", index: 0 },
          onSuccess: { ...value, ownership: { kind: "owned-com", iid } },
          onFailure: { kind: "undefined" },
          overrides: [],
        },
      ],
      resourceEffects: [],
    }),
  });
  return () => {
    const call = plan.invoke([]);
    assert.equal(DynWin32.toNumber(call.returnValue), 0);
    DynWin32.toComObject(call.outputs[0]).release();
  };
}

function checkRawGuards(alias, iid) {
  const guarded = /cannot detach a subsystem-dependent COM reference/;
  assert.throws(() => DynComRawOwnedComPointer.addRef(alias), guarded);
  assert.throws(() => DynComRawOwnedComPointer.queryInterface(alias, WinGuid.parse(iid)), guarded);
  assert.throws(() => DynComRawPointer.fromManagedBorrowed(alias), guarded);
}

function checkLastAlias(alias, iid, probe) {
  try {
    probe();
    checkInterface(alias, iid);
    checkRawGuards(alias, iid);
  } finally {
    alias?.release();
  }
  assert.throws(probe, /Media Foundation subsystem is not initialized/);
}

function checkReceiver(value, sample) {
  const ctx = IBindCtx._fromNative(value);
  try {
    assert.throws(() => ctx.registerObjectParam("k", sample), /receiver without subsystem retention/);
  } finally {
    ctx.release();
  }
}

function checkSampleAttribute(probe) {
  const mf = initializeMediaFoundation();
  const key = randomUUID();
  let a, b, projection, alias;
  try {
    a = mfCreateSample(mf).sample;
    projection = IMFSample._fromNative(a);
    b = mfCreateSample(mf).sample;
    const raw = createBindCtx().bindCtx;
    try {
      checkReceiver(raw, b);
    } finally {
      raw.release();
    }
    projection.setUnknown(key, b);
    b.release();
    b = null;
    alias = projection.getUnknown(key, IID_IMFSample);
    projection.deleteItem(key);
  } finally {
    mf.close();
    b?.release();
    a?.release();
    projection?.release();
  }
  checkLastAlias(alias, IID_IMFSample, probe);
}

function checkBindCtxAttribute(probe) {
  const mf = initializeMediaFoundation();
  const key = randomUUID();
  let a, b, c, projection, alias, queried;
  try {
    a = mfCreateSample(mf).sample;
    b = mfCreateSample(mf).sample;
    c = createBindCtx().bindCtx;
    projection = IMFSample._fromNative(a);
    projection.setUnknown(key, c);
    alias = projection.getUnknown(key, IID_IBindCtx);
    projection.deleteItem(key);
    queried = alias.cast(WinGuid.parse(IID_IBindCtx));
    for (const value of [alias, queried]) {
      checkReceiver(value, b);
      checkRawGuards(value, IID_IBindCtx);
    }
  } finally {
    mf.close();
    alias?.release();
    projection?.release();
    a?.release();
    b?.release();
    c?.release();
  }
  checkLastAlias(queried, IID_IBindCtx, probe);
}

function checkMixedArray(probe) {
  const mf = initializeMediaFoundation();
  let b, c, array, ordinary, retained;
  try {
    try {
      b = mfCreateSample(mf).sample;
      c = createBindCtx().bindCtx;
      array = DynComSafeArray.unknown([c, b]);
      [ordinary, retained] = array.toInterfaces();
    } finally {
      mf.close();
      array?.release();
      c?.release();
      b?.release();
    }
    checkReceiver(ordinary, retained);
    DynComRawOwnedComPointer.addRef(ordinary).release();
    // MF must shut down while the ordinary element is still live.
    checkLastAlias(retained, IID_IMFSample, probe);
    checkInterface(ordinary, IID_IBindCtx);
  } finally {
    ordinary?.release();
  }
}

function nestedVariant(value) {
  const item = DynComVariant.unknown(value);
  let array;
  try {
    array = DynComSafeArray.variant([item]);
    return DynComVariant.safeArray(array);
  } finally {
    array?.release();
    item.release();
  }
}

function nestedInterface(variant) {
  const array = variant.toSafeArray();
  let item;
  try {
    [item] = array.toVariants();
    return item.toInterface();
  } finally {
    item?.release();
    array.release();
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
    checkSite(sample.sample, mediaType.mediaType);
  } finally {
    mediaType?.mediaType?.release();
    sample?.sample?.release();
  }

  const probe = bindSampleProbe();
  checkSampleAttribute(probe);
  checkBindCtxAttribute(probe);
  checkMixedArray(probe);
  for (const [create, iid] of [
    [ctx => mfCreateSample(ctx).sample, IID_IMFSample],
    [ctx => mfCreateMediaType(ctx).mediaType, IID_IMFMediaType],
  ]) {
    const guid = WinGuid.parse(iid);
    for (const [wrap, extract] of [
      [value => value.castBase(guid), base => DynCom.tryCast(base, guid)],
      [value => DynComVariant.unknown(value), variant => variant.toInterface()],
      [value => DynComSafeArray.unknown([value]), array => array.toInterfaces()[0]],
      [nestedVariant, nestedInterface],
    ]) {
      const ctx = initializeMediaFoundation();
      let source, container, alias;
      try {
        try {
          source = create(ctx);
          container = wrap(source);
        } finally {
          ctx.close();
          source?.release();
        }
        probe();
        alias = extract(container);
      } finally {
        container?.release();
      }
      checkLastAlias(alias, iid, probe);
    }
  }
}

const path = fileURLToPath(new URL(`../../e2e_generated/stream-流-${randomUUID()}.bin`, import.meta.url));
const apartment = enterComApartment(0); // STA for ShellLink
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
