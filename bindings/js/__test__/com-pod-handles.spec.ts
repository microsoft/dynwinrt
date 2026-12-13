// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import test from 'ava'
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { spawnSync } from 'node:child_process'

import { asHandle, asHwnd } from '../dist/com.js'
import { DynCom } from '../dist/com-abi.js'
import { runCodegen } from '../scripts/run-codegen.mjs'

const POINT_LAYOUT = {
  size: 8,
  alignment: 4,
  fields: [
    { name: 'x', offset: 0, count: 1, type: { kind: 'i32' } },
    { name: 'y', offset: 4, count: 1, type: { kind: 'i32' } },
  ],
}

const SIZED_OUTER_LAYOUT = {
  size: 40,
  alignment: 8,
  fields: [
    { name: 'cbStruct', offset: 0, count: 1, type: { kind: 'u32' } },
    { name: 'flags', offset: 4, count: 1, type: { kind: 'u32' } },
    {
      name: 'origin',
      offset: 8,
      count: 1,
      type: {
        kind: 'struct',
        name: 'Windows.Win32.Foundation.POINT',
        layout: POINT_LAYOUT,
      },
    },
    { name: 'handle', offset: 16, count: 1, type: { kind: 'pointer' } },
    { name: 'title', offset: 24, count: 8, type: { kind: 'u16' } },
  ],
}

const SIZED_OUTER_DESC = JSON.stringify({
  name: 'Test.SizedOuter',
  initializers: [{ kind: 'sizeOfLayout', field: 'cbStruct' }],
  x86: SIZED_OUTER_LAYOUT,
  x64: SIZED_OUTER_LAYOUT,
  arm64: SIZED_OUTER_LAYOUT,
})

const POINT_DESC = JSON.stringify({
  name: 'Windows.Win32.Foundation.POINT',
  x86: POINT_LAYOUT,
  x64: POINT_LAYOUT,
  arm64: POINT_LAYOUT,
})

const UNION_LAYOUT = {
  size: 8,
  alignment: 8,
  complete: true,
  fields: [
    { name: 'asU64', count: 1, type: { kind: 'u64' } },
    { name: 'asI32', count: 1, type: { kind: 'i32' } },
    { name: 'asBytes', count: 8, type: { kind: 'u8' } },
  ],
}

const UNION_DESC = JSON.stringify({
  name: 'Test.ScalarUnion',
  x86: UNION_LAYOUT,
  x64: UNION_LAYOUT,
  arm64: UNION_LAYOUT,
})

test('DynComNativeStruct checked codecs, live nested sub-view, cbStruct readonly, and disposal', (t) => {
  const outer = DynCom.createNativeStruct(SIZED_OUTER_DESC)
  try {
    t.is(outer.name, 'Test.SizedOuter')
    t.is(outer.byteSize, 40)
    t.is(outer.alignment, 8)
    t.is(outer.fieldCount, 5)
    t.deepEqual(outer.fieldNames, ['cbStruct', 'flags', 'origin', 'handle', 'title'])
    t.is(outer.getField(0), 40)
    t.is(outer.getField('cbStruct'), 40)

    // Mutating cbStruct to anything other than layout size (40) MUST fail closed.
    t.throws(() => outer.setField('cbStruct', 99), { message: /sizeOfLayout/ })
    t.is(outer.getField('cbStruct'), 40)

    // Live nested sub-view mutates parent native bytes in place!
    const nested = outer.getNestedStructView('origin')
    nested.setField(0, -42)
    nested.setField('y', 1337)
    t.is(outer.bytes.readInt32LE(8), -42)
    t.is(outer.bytes.readInt32LE(12), 1337)

    // getField on nested struct ALSO returns a live bound sub-view.
    const nestedViaGetField = outer.getField('origin') as typeof nested
    nestedViaGetField.setField('x', 77)
    t.is(nested.getField('x'), 77)
    t.is(outer.bytes.readInt32LE(8), 77)

    // Releasing a sub-view detaches only the sub-view, keeping parent alive.
    nestedViaGetField.release()
    t.true(nestedViaGetField.released)
    t.false(outer.released)
    t.throws(() => nestedViaGetField.getField('x'), { message: /released/ })
    t.is(nested.getField('x'), 77)

    // Self-assignment and cloning work cleanly without deadlock.
    outer.setField('origin', nested)
    const cloned = nested.clone()
    cloned.setField('x', 999)
    t.is(outer.bytes.readInt32LE(8), 77)
    t.is(cloned.getField('x'), 999)
    cloned.dispose()

    // UTF-16 fixed buffer codec rejects embedded NUL and overflow.
    outer.writeUtf16Field('title', 'Hello')
    t.is(outer.readUtf16Field('title'), 'Hello')
    t.throws(() => outer.writeUtf16Field('title', 'TooLongText'), { message: /fit/ })
    t.throws(() => outer.writeUtf16Field('title', 'a\0b'), { message: /NUL/ })

    // Pointer field rejects Electron Buffer (only confirmed HWND converts Buffers).
    t.throws(() => outer.setField('handle', Buffer.alloc(8)), { message: /bigint|number/ })
    outer.setField('handle', 0x1234n)
    t.is(outer.getField('handle'), 0x1234n)

    // Bounds checks via js_numbers reject fractional / out-of-range / wrong-type inputs.
    t.throws(() => outer.setField('flags', -1))
    t.throws(() => outer.setField('flags', 1.5))
    t.throws(() => outer.setField('flags', true))
  } finally {
    outer.dispose()
  }
  t.true(outer.released)
})

test('DynComNativeStructArray live element sub-views mutate parent array in place', (t) => {
  const arr = DynCom.createNativeStructArray(SIZED_OUTER_DESC, 2)
  try {
    t.is(arr.count, 2)
    t.is(arr.elementSize, 40)
    t.is(arr.byteSize, 80)

    const elem0 = arr.at(0)
    const elem1 = arr.at(1)
    t.is(elem0.getField('cbStruct'), 40)
    t.is(elem1.getField('cbStruct'), 40)

    // Nested sub-view inside array element mutates array's native bytes directly!
    const origin1 = elem1.getNestedStructView('origin')
    origin1.setField('x', 555)
    origin1.setField('y', -666)
    t.is(arr.bytes.readInt32LE(40 + 8), 555)
    t.is(arr.bytes.readInt32LE(40 + 12), -666)

    // Self-copy and cross-element copy do not deadlock.
    arr.set(0, elem1)
    t.is(arr.bytes.readInt32LE(8), 555)
    arr.set(0, elem0)
    t.is(arr.bytes.readInt32LE(8), 555)

    // Wrong layout element fails closed.
    const wrong = DynCom.createNativeStruct(POINT_DESC)
    t.throws(() => arr.set(0, wrong), { message: /mismatch/ })
    wrong.dispose()

    // Releasing parent array invalidates all live sub-views immediately.
    arr.dispose()
    t.true(arr.released)
    t.true(elem0.released)
    t.true(origin1.released)
    t.throws(() => origin1.getField('x'), { message: /released/ })
  } finally {
    arr.dispose()
  }
})

test('DynComNativeUnion enforces active-field discipline and zeroes stale bytes', (t) => {
  const u = DynCom.createNativeUnion(UNION_DESC, 'asU64')
  try {
    t.is(u.activeField, 'asU64')
    u.setField('asU64', 0x0102030405060708n)
    t.is(u.getField('asU64'), 0x0102030405060708n)

    // Reading inactive field fails closed.
    t.throws(() => u.getField('asI32'), { message: /activeField/ })

    // Writing narrower field updates activeField and zeroes tail bytes.
    u.setField('asI32', -7)
    t.is(u.activeField, 'asI32')
    t.is(u.getField(), -7)
    t.deepEqual(u.bytes.subarray(4), Buffer.alloc(4))

    // Explicit assertActiveField enables reading alternate interpretation.
    u.assertActiveField('asBytes')
    t.is(u.activeField, 'asBytes')
    const bytes = u.getField('asBytes') as number[]
    t.is(bytes.length, 8)
    t.deepEqual(bytes.slice(4), [0, 0, 0, 0])

    // Nominal union layout verification passes for matching descriptor and rejects mismatched unions/structs.
    t.notThrows(() => DynCom.assertNativeUnionLayout(UNION_DESC, u))
    const altUnionDesc = JSON.stringify({
      name: 'Test.AltUnion',
      x86: { size: 8, alignment: 8, fields: [{ name: 'asF64', count: 1, type: { kind: 'f64' } }] },
      x64: { size: 8, alignment: 8, fields: [{ name: 'asF64', count: 1, type: { kind: 'f64' } }] },
      arm64: { size: 8, alignment: 8, fields: [{ name: 'asF64', count: 1, type: { kind: 'f64' } }] },
    })
    t.throws(() => DynCom.assertNativeUnionLayout(altUnionDesc, u), { instanceOf: TypeError })
    t.throws(
      () =>
        DynCom.assertNativeUnionLayout(
          UNION_DESC,
          DynCom.createNativeStruct(POINT_DESC) as unknown as typeof u,
        ),
      { instanceOf: TypeError },
    )
  } finally {
    u.dispose()
  }
  t.true(u.released)
})

test('asHwnd accepts Electron Buffer/Uint8Array while asHandle rejects buffers', (t) => {
  const ptrWidth = process.arch === 'ia32' ? 4 : 8
  const buf = Buffer.alloc(ptrWidth)
  if (ptrWidth === 8) {
    buf.writeBigUInt64LE(0x00123456n, 0)
  } else {
    buf.writeUInt32LE(0x00123456, 0)
  }

  t.is(asHwnd(buf) as bigint, 0x00123456n)
  t.is(asHwnd(new Uint8Array(buf)) as bigint, 0x00123456n)
  t.is(asHwnd(0x00123456n) as bigint, 0x00123456n)
  t.is(asHwnd(0x00123456) as bigint, 0x00123456n)
  t.throws(() => asHwnd(Buffer.alloc(ptrWidth - 1)))

  t.is(asHandle<'HICON'>(0xabcden) as bigint, 0xabcden)
  t.is(asHandle<'HBITMAP'>(42) as bigint, 42n)
  t.throws(() => asHandle<'HICON'>(buf as unknown as bigint), {
    message: /Buffer\/Uint8Array is only accepted for HWND/,
  })
  t.throws(() => asHandle<'HICON'>(-1n))
})

test('generated JS POD classes support live nested sub-views, readonly cbStruct, array iteration, and strict tsc', (t) => {
  const repoRoot = resolve(process.cwd(), '..', '..')
  const configuredWinmd = process.env.DYNWINRT_WIN32_WINMD?.trim()
  const winmd =
    configuredWinmd ||
    join(
      process.env.USERPROFILE || '',
      '.nuget',
      'packages',
      'Microsoft.Windows.SDK.Win32Metadata.71.0.14-preview',
      'Windows.Win32.winmd',
    )
  if (configuredWinmd) {
    t.true(existsSync(winmd), `DYNWINRT_WIN32_WINMD points to missing file: ${winmd}`)
  } else if (!existsSync(winmd)) {
    t.log(`Skipping live codegen test (Windows.Win32.winmd unavailable at ${winmd})`)
    t.pass()
    return
  }

  const tmpOut = mkdtempSync(join(tmpdir(), 'dynwinrt-js-pod-e2e-'))
  try {
    const gen = runCodegen(
      [
        'generate',
        '--winmd',
        winmd,
        '--class-name',
        'Windows.Win32.UI.Shell.IShellLinkW,Windows.Win32.System.Com.IBindCtx,Windows.Win32.UI.Shell.ITaskbarList3,Windows.Win32.System.Ole.IDropTarget',
        '--import-name',
        join(process.cwd(), 'dist', 'com.js').replace(/\\/g, '/'),
        '--output',
        tmpOut,
      ],
      { cwd: repoRoot, encoding: 'utf8', windowsHide: true },
    )
    t.is(gen.status, 0, `dynwinrt-codegen failed:\n${gen.stdout}\n${gen.stderr}`)

    const runtimeScript = `
const assert = require('node:assert/strict');
const { WIN32_FIND_DATAW } = require(${JSON.stringify(join(tmpOut, 'com', 'windows', 'win32', 'storage', 'file-system', 'WIN32_FIND_DATAW.js'))});
const { BIND_OPTS } = require(${JSON.stringify(join(tmpOut, 'com', 'windows', 'win32', 'system', 'com', 'BIND_OPTS.js'))});
const { RECT, RECTArray } = require(${JSON.stringify(join(tmpOut, 'com', 'windows', 'win32', 'foundation', 'RECT.js'))});
const { THUMBBUTTON, THUMBBUTTONArray } = require(${JSON.stringify(join(tmpOut, 'com', 'windows', 'win32', 'ui', 'shell', 'THUMBBUTTON.js'))});

// Live nested FILETIME sub-view inside WIN32_FIND_DATAW!
const fd = new WIN32_FIND_DATAW({ nFileSizeLow: 123, cFileNameText: 'hello.txt' });
fd.ftCreationTime.dwLowDateTime = 0x11223344;
fd.ftCreationTime.dwHighDateTime = 0x55667788;
assert.equal(fd.nFileSizeLow, 123);
assert.equal(fd.cFileNameText, 'hello.txt');
assert.equal(fd.ftCreationTime.dwLowDateTime, 0x11223344);
assert.equal(fd.bytes.readUInt32LE(4), 0x11223344);
assert.equal(fd.bytes.readUInt32LE(8), 0x55667788);
fd.dispose();

// BIND_OPTS readonly cbStruct & nominal _fromNative layout validation!
const opts = new BIND_OPTS({ grfMode: 2 });
assert.equal(opts.cbStruct, BIND_OPTS.byteSize);
assert.equal(opts.cbStruct, 16);
assert.equal(opts.grfMode, 2);
assert.throws(() => { 'use strict'; opts.cbStruct = 99; });
assert.throws(() => new BIND_OPTS({ cbStruct: 99 }));
assert.throws(() => opts.nativeStruct.setField('cbStruct', 8));
assert.throws(() => RECT._fromNative(opts.nativeStruct), TypeError);
assert.throws(() => RECT._fromNative({}), TypeError);
assert.throws(() => RECT._fromNative(null), TypeError);

// RECTArray live sub-view mutation, nominal _fromNative validation & iteration!
const rects = new RECTArray(2);
const optsArr = new (require(${JSON.stringify(join(tmpOut, 'com', 'windows', 'win32', 'system', 'com', 'BIND_OPTS.js'))}).BIND_OPTSArray)(2);
assert.throws(() => RECT._fromNative(rects.nativeArray), TypeError);
assert.throws(() => RECTArray._fromNative(opts.nativeStruct), TypeError);
assert.throws(() => RECTArray._fromNative(optsArr.nativeArray), TypeError);
optsArr.dispose();
opts.dispose();

// Positive: RECT._fromNative on a live array sub-view preserves live backing identity!
const liveView = RECT._fromNative(rects.nativeArray.at(0));
liveView.left = 10;
liveView.bottom = 40;
assert.equal(rects.at(0).left, 10);
assert.equal(rects.bytes.readInt32LE(0), 10);
assert.equal(rects.bytes.readInt32LE(12), 40);
const items = [...rects];
assert.equal(items.length, 2);
assert.equal(items[0].left, 10);
const r = new RECT({ left: 1, top: 2, right: 3, bottom: 4 });
rects.set(1, r);
assert.equal(rects.at(1).right, 3);
r.dispose();
rects.dispose();

// THUMBBUTTON hIcon rejects Buffer at runtime while accepting bigint/number.
const buttons = new THUMBBUTTONArray(1);
buttons.at(0).szTipText = 'Play';
assert.equal(buttons.at(0).szTipText, 'Play');
assert.throws(() => { buttons.at(0).hIcon = Buffer.alloc(8); });
buttons.at(0).hIcon = 0x42n;
assert.equal(buttons.at(0).hIcon, 0x42n);
buttons.dispose();
console.log('generated-js-pod-ok');
`
    const run = spawnSync(process.execPath, ['-e', runtimeScript], {
      encoding: 'utf8',
      windowsHide: true,
    })
    t.is(run.status, 0, `${run.stdout}\n${run.stderr}`)
    t.regex(run.stdout, /generated-js-pod-ok/)

    // Strict tsc --noEmit --strict check on the freshly generated .d.ts files!
    const consumerPath = join(tmpOut, 'consumer.ts')
    writeFileSync(
      consumerPath,
      `
import type { HBITMAP, HICON, HWND } from ${JSON.stringify(join(process.cwd(), 'dist', 'com.js').replace(/\\/g, '/'))};
import { ITaskbarList3, RECT, RECTArray, THUMBBUTTON, BIND_OPTS, WIN32_FIND_DATAW, POINTL } from './com/index.js';

function check(
  tb: ITaskbarList3,
  hwnd: HWND,
  hicon: HICON,
  hbmp: HBITMAP,
  electronBuf: Buffer,
  point: POINTL,
  opts: BIND_OPTS,
  fd: WIN32_FIND_DATAW,
) {
  tb.setProgressValue(electronBuf, 10n, 100n);
  tb.setProgressValue(hwnd, 10n, 100n);
  tb.setProgressValue(0n, 10n, 100n);
  tb.setOverlayIcon(hwnd, hicon, 'tip');
  const r = new RECT({ left: 1, top: 2 });
  tb.setThumbnailClip(hwnd, r);
  const arr = new RECTArray(2);
  arr.at(0).left = 99;
  fd.ftCreationTime.dwLowDateTime = 123;
  const btn = new THUMBBUTTON({ hIcon: hicon, szTipText: 'Play' });
  const cb: number = opts.cbStruct;
  void [btn, cb];

  // @ts-expect-error HICON rejected in HWND slot
  tb.setProgressValue(hicon, 1n, 2n);
  // @ts-expect-error HBITMAP rejected in HWND slot
  tb.setProgressValue(hbmp, 1n, 2n);
  // @ts-expect-error Electron Buffer rejected in HICON slot
  tb.setOverlayIcon(hwnd, electronBuf, 'tip');
  // @ts-expect-error POINTL rejected in RECT slot (nominal brand)
  tb.setThumbnailClip(hwnd, point);
  // @ts-expect-error cbStruct is readonly on BIND_OPTS
  opts.cbStruct = 99;
}
void check;
`,
    )
    const tscCmd = join(process.cwd(), 'node_modules', '.bin', 'tsc.cmd')
    const tsc = spawnSync(
      tscCmd,
      [
        '--noEmit',
        '--strict',
        '--target',
        'ESNext',
        '--module',
        'NodeNext',
        '--moduleResolution',
        'NodeNext',
        '--types',
        'node',
        '--typeRoots',
        join(process.cwd(), 'node_modules', '@types'),
        consumerPath,
      ],
      { encoding: 'utf8', shell: true, windowsHide: true },
    )
    t.is(tsc.status, 0, `strict tsc on generated POD/handle .d.ts failed:\n${tsc.stdout}\n${tsc.stderr}`)
  } finally {
    rmSync(tmpOut, { recursive: true, force: true })
  }
})
