// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { coGetObject, DynComClsCtx, enterComApartment, getRunningObjectTable, projectAs } from '../../../../bindings/js/dist/com.js';
import { DynCom } from '../../../../bindings/js/dist/com-abi.js';
import { createItemMoniker } from '../../e2e_generated/win32/win32/windows/win32/system/com/Apis.js';
import {
  IClassFactory,
  ICreateErrorInfo,
  IErrorInfo,
  IID_IClassFactory,
  IID_IErrorInfo,
  IMalloc,
  IMediaSeeking,
  IRunningObjectTable,
  ROT_FLAGS,
} from '../../e2e_generated/com/infrastructure/com/index.mjs';
import {
  IID_ITaskbarList3,
  ITaskbarList3,
  IShellLinkW,
  TaskbarList,
} from '../../e2e_generated/com/shell/com/index.mjs';

const CLSID_TASKBAR_LIST = '56fdf344-fd6d-11d0-958a-006097c9a090';
const ERROR_GUID = '12345678-1234-5678-90ab-1234567890ab';

using diagnostics = watchDiagnostics('com');
using apartment = enterComApartment(1);

function projectOwned(value, type) {
  try {
    return projectAs(value, type);
  } finally {
    value.release();
  }
}

{
  const filterGraph = 'e436ebb3-524f-11ce-9f53-0020af0ba770';
  using seeking = projectOwned(DynCom.coCreateInstance(filterGraph, IMediaSeeking.IID), IMediaSeeking);
  assert.equal(seeking.isUsingTimeFormat('7b785574-8c82-11cf-bc0c-00aa00ac74f6'), 0); // TIME_FORMAT_MEDIA_TIME
  assert.equal(seeking.isUsingTimeFormat('00000000-0000-0000-0000-000000000000'), 1);
  assert.throws(() => seeking.setPositions(null, 1, 0n, 0), /requires pCurrent/);
  assert.throws(() => seeking.setPositions(0n, 0, undefined, 8), /requires pStop/);
}

{
  using taskbar = new TaskbarList(DynComClsCtx.InprocServer);
  taskbar.hrInit();
  using all = new TaskbarList(DynComClsCtx.All);
  assert.ok(all.supports(ITaskbarList3));
  for (const invalid of [0, -1, 1.5, NaN, 0x100000000]) {
    assert.throws(() => new TaskbarList(invalid), /clsctx/i);
  }

  const name = 'clsid:00021401-0000-0000-C000-000000000046';
  assert.throws(() => coGetObject(`${name}\0suffix`, IID_IClassFactory), /NUL/);
  assert.throws(() => coGetObject('clsid:not-a-guid', IID_IClassFactory), e => e.hresult < 0);
  DynCom.coGetObject(name, IID_IClassFactory.toString()).release();
  DynCom.getRunningObjectTable().release();
  using rot = projectOwned(getRunningObjectTable(), IRunningObjectTable);
  const { moniker } = createItemMoniker('!', randomUUID());
  assert.ok(moniker);
  try {
    // ShellLink instances reject ROT marshaling; register the class factory instead.
    const factory = coGetObject(name, IID_IClassFactory);
    try {
      const cookie = rot.register(ROT_FLAGS.ROTFLAGS_REGISTRATIONKEEPSALIVE, factory, moniker);
      try {
        using found = projectOwned(rot.getObject(moniker), IClassFactory);
        using link = projectOwned(found.createInstance(null, IShellLinkW.IID.toString()), IShellLinkW);
        link.setDescription('ROT lookup');
        assert.equal(link.getDescription(), 'ROT lookup');
      } finally {
        rot.revoke(cookie);
      }
    } finally {
      factory.release();
    }
  } finally {
    moniker.release();
  }
}

const allocatorValue = DynCom.coGetMalloc();
const allocator = IMalloc._fromNative(allocatorValue);
allocatorValue.release();
let allocation = allocator.alloc(32n);
assert.ok(allocation);
assert.ok(allocator.getSize(allocation) >= 32n);
assert.notEqual(allocator.didAlloc(allocation), 0);
const originalAllocation = allocation;
allocation = allocator.realloc(originalAllocation, 64);
assert.ok(allocation);
assert.equal(originalAllocation.released, true);
assert.ok(allocator.getSize(allocation) >= 64n);
allocator.free(allocation);
assert.equal(allocation.released, true);
allocator.heapMinimize();
allocator.release();

const factoryValue = DynCom.coGetClassObject(
  CLSID_TASKBAR_LIST,
  IID_IClassFactory,
);
const factory = IClassFactory._fromNative(factoryValue);
factoryValue.release();
factory.lockServer(true);
try {
  const taskbarValue = factory.createInstance(
    null,
    IID_ITaskbarList3.toString(),
  );
  const taskbar = ITaskbarList3._fromNative(taskbarValue);
  taskbarValue.release();
  taskbar.hrInit();
  taskbar.release();
} finally {
  factory.lockServer(false);
  factory.release();
}

const createValue = DynCom.createErrorInfo();
const create = ICreateErrorInfo._fromNative(createValue);
createValue.release();
create.setGUID(ERROR_GUID);
create.setSource('dynwinrt');
create.setDescription('generated COM error info');
create.setHelpFile('dynwinrt-help.chm');
create.setHelpContext(42);
DynCom.setErrorInfo(create._obj);
create.release();

const errorValue = DynCom.getErrorInfo();
assert.ok(errorValue);
const error = IErrorInfo._fromNative(errorValue);
errorValue.release();
assert.equal(error.getGUID().toLowerCase(), ERROR_GUID);
assert.equal(error.getSource(), 'dynwinrt');
assert.equal(error.getDescription(), 'generated COM error info');
assert.equal(error.getHelpFile(), 'dynwinrt-help.chm');
assert.equal(error.getHelpContext(), 42);
error.release();
assert.equal(DynCom.getErrorInfo(), null);

console.log('com-infrastructure ok');
