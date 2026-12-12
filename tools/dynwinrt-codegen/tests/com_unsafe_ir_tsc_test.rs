// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Strict `tsc --noEmit --strict` verification of generated `*Unsafe` `.d.ts`
//! companions across all 4 W8-4 classifier fix categories (PWSTR*/LPVOID*,
//! 1-field handle outputs, VT_VARIANT SAFEARRAY**, and direct-return
//! pointer/handle outputs).

mod support;

use std::fs;
use std::process::Command;

#[test]
fn upgraded_unsafe_companions_pass_strict_tsc_positive_and_negative_checks() {
    let Some(winmd) = support::resolve_win32_winmd() else {
        eprintln!("Skipping: Win32 winmd not available");
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        eprintln!("Skipping: tsc not available");
        return;
    };

    let tmp = support::TempDir::new("unsafe-ir-tsc");
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.Data.Xml.XmlLite.IXmlReader,\
             Windows.Win32.AI.MachineLearning.WinML.IWinMLModel,\
             Windows.Win32.Graphics.Direct2D.ID2D1GdiInteropRenderTarget,\
             Windows.Win32.Graphics.Direct3D.ID3DBlob,\
             Windows.Win32.Graphics.Direct2D.ID2D1HwndRenderTarget,\
             Windows.Win32.System.ComponentServices.ICOMAdminCatalog,\
             Windows.Win32.UI.Shell.IExtractImage",
            "--output",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("spawn dynwinrt-codegen");
    assert!(
        output.status.success(),
        "codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    support::write_com_unsafe_raw_runtime_stub(tmp.path());

    let consumer = tmp.path().join("consumer.ts");
    fs::write(
        &consumer,
        r#"import {
  IXmlReaderUnsafe,
  IWinMLModelUnsafe,
  ID2D1GdiInteropRenderTargetUnsafe,
  ID3DBlobUnsafe,
  ID2D1HwndRenderTargetUnsafe,
  ICOMAdminCatalogUnsafe,
  UnsafeHandleOutput,
  UnsafePointerOutput,
  UnsafeRawCall,
} from './com/unsafe/index.js';
import type { UnsafeOwnedPointer } from './com/unsafe/runtime.js';
import type {
  DynComRawMemory,
  DynComRawPointer,
  DynWinRtValue,
} from '@microsoft/dynwinrt/com/unsafe/raw';

declare const native: DynWinRtValue;
declare const mem: DynComRawMemory;

// Bug 1: PWSTR* / LPVOID* -> UnsafePointerOutput (not UnsafeRawCall)
const reader = IXmlReaderUnsafe.from(native);
const xmlValue: DynComRawPointer | null = reader.getValue(UnsafePointerOutput.borrowed(), mem);
void xmlValue;
// @ts-expect-error PWSTR* output requires UnsafePointerOutput, not UnsafeRawCall
reader.getValue(UnsafeRawCall.value(mem), mem);

const model = IWinMLModelUnsafe.from(native);
const [keyPtr, valuePtr]: readonly [DynComRawPointer | null, DynComRawPointer | null] =
  model.enumerateMetadata(0, UnsafePointerOutput.borrowed(), UnsafePointerOutput.borrowed());
void keyPtr;
void valuePtr;

// Bug 2: 1-field handle struct (HDC*) -> UnsafeHandleOutput with no trailing UnsafeRawCall
const gdi = ID2D1GdiInteropRenderTargetUnsafe.from(native);
const dc: DynComRawPointer | null = gdi.getDC(0, UnsafeHandleOutput.borrowed());
void dc;
// @ts-expect-error GetDC no longer takes a trailing UnsafeRawCall.acknowledge()
gdi.getDC(0, UnsafeHandleOutput.borrowed(), UnsafeRawCall.acknowledge());
// @ts-expect-error GetDC requires UnsafeHandleOutput, not UnsafePointerOutput
gdi.getDC(0, UnsafePointerOutput.borrowed());

// Category 3: Out SAFEARRAY** (VT_VARIANT) -> UnsafePointerOutput.safeArray()
const catalog = ICOMAdminCatalogUnsafe.from(native);
const [clsids, classNames, fileFlags, compFlags]: readonly [
  UnsafeOwnedPointer | null,
  UnsafeOwnedPointer | null,
  UnsafeOwnedPointer | null,
  UnsafeOwnedPointer | null,
] = catalog.getMultipleComponentsInfo(
  'app',
  mem,
  UnsafePointerOutput.safeArray(),
  UnsafePointerOutput.safeArray(),
  UnsafePointerOutput.safeArray(),
  UnsafePointerOutput.safeArray(),
);
void clsids;
void classNames;
void fileFlags;
void compFlags;
// @ts-expect-error SAFEARRAY** outputs require UnsafePointerOutput, not UnsafeRawCall
catalog.getMultipleComponentsInfo('app', mem, UnsafeRawCall.value(mem), UnsafePointerOutput.safeArray(), UnsafePointerOutput.safeArray(), UnsafePointerOutput.safeArray());

// Category 4: Direct-return pointer & handle -> UnsafePointerOutput / UnsafeHandleOutput
const blob = ID3DBlobUnsafe.from(native);
const bufPtr: DynComRawPointer | null = blob.getBufferPointer(UnsafePointerOutput.borrowed());
void bufPtr;
// @ts-expect-error Direct-return pointer requires UnsafePointerOutput, not UnsafeRawCall
blob.getBufferPointer(UnsafeRawCall.acknowledge());

const hwndTarget = ID2D1HwndRenderTargetUnsafe.from(native);
const hwnd: DynComRawPointer | null = hwndTarget.getHwnd(UnsafeHandleOutput.borrowed());
void hwnd;
// @ts-expect-error Direct-return handle requires UnsafeHandleOutput, not UnsafePointerOutput
hwndTarget.getHwnd(UnsafePointerOutput.borrowed());
// @ts-expect-error Direct-return handle requires UnsafeHandleOutput, not UnsafeRawCall
hwndTarget.getHwnd(UnsafeRawCall.acknowledge());
"#,
    )
    .expect("write strict tsc consumer");

    support::run_strict_tsc(&tsc, tmp.path());

    // Verify all 6 generated JS files parse cleanly with `node --check` and
    // verify DirectReturn + SafeArray runtime contract helpers execute cleanly.
    let js_files = [
        "com/unsafe/runtime.js".to_string(),
        "com/unsafe/index.js".to_string(),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Data.Xml.XmlLite",
                "IXmlReaderUnsafe",
                "js",
            )
            .unwrap()
        ),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.AI.MachineLearning.WinML",
                "IWinMLModelUnsafe",
                "js",
            )
            .unwrap()
        ),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Graphics.Direct2D",
                "ID2D1GdiInteropRenderTargetUnsafe",
                "js",
            )
            .unwrap()
        ),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Graphics.Direct3D",
                "ID3DBlobUnsafe",
                "js",
            )
            .unwrap()
        ),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Graphics.Direct2D",
                "ID2D1HwndRenderTargetUnsafe",
                "js",
            )
            .unwrap()
        ),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.System.ComponentServices",
                "ICOMAdminCatalogUnsafe",
                "js",
            )
            .unwrap()
        ),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.UI.Shell",
                "IExtractImageUnsafe",
                "js",
            )
            .unwrap()
        ),
    ];
    for rel in &js_files {
        let path = tmp.path().join(rel);
        assert!(path.is_file(), "expected generated file {}", path.display());
        let check = Command::new("node")
            .args(["--check", path.to_str().unwrap()])
            .output()
            .expect("spawn node --check");
        assert!(
            check.status.success(),
            "node --check failed for {rel}:\n{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }

    let runtime_js = fs::read_to_string(tmp.path().join("com/unsafe/runtime.js")).unwrap();
    let support_json = fs::read_to_string(tmp.path().join("com/unsafe/support.json")).unwrap();
    let reader_js = fs::read_to_string(tmp.path().join(format!(
        "com/unsafe/{}",
        dynwinrt_codegen::codegen::com::canonical_module_file_path(
            "Windows.Win32.Data.Xml.XmlLite",
            "IXmlReaderUnsafe",
            "js",
        )
        .unwrap()
    )))
    .unwrap();
    let gdi_js = fs::read_to_string(tmp.path().join(format!(
        "com/unsafe/{}",
        dynwinrt_codegen::codegen::com::canonical_module_file_path(
            "Windows.Win32.Graphics.Direct2D",
            "ID2D1GdiInteropRenderTargetUnsafe",
            "js",
        )
        .unwrap()
    )))
    .unwrap();
    let blob_js = fs::read_to_string(tmp.path().join(format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Graphics.Direct3D",
                "ID3DBlobUnsafe",
                "js",
            )
            .unwrap()
        )))
    .unwrap();
    let hwnd_js = fs::read_to_string(tmp.path().join(format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Graphics.Direct2D",
                "ID2D1HwndRenderTargetUnsafe",
                "js",
            )
            .unwrap()
        )))
    .unwrap();
    let catalog_js = fs::read_to_string(tmp.path().join(format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.System.ComponentServices",
                "ICOMAdminCatalogUnsafe",
                "js",
            )
            .unwrap()
        )))
    .unwrap();
    let extract_js = fs::read_to_string(tmp.path().join(format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.UI.Shell",
                "IExtractImageUnsafe",
                "js",
            )
            .unwrap()
        )))
    .unwrap();
    let probe = format!(
        r#"
const assert = require('node:assert/strict');

let safeArrayDestroyed = 0;
let deleteObjectCount = 0;
let comReleased = 0;
let borrowThrows = false;
let slotsAllocated = 0;
let slotsReleased = 0;
let invokeCount = 0;
let nextDirectReturn = 0x5555n;
let slotWriteBackValue = 0x7777n;
const memoryByAddr = new Map();

class FakePointer {{
  constructor(address) {{ this.address = BigInt(address); }}
  get isNull() {{ return this.address === 0n; }}
  toValue() {{ return {{ ptr: this.address }}; }}
  static null() {{ return new FakePointer(0n); }}
  static fromAddress(addr) {{ return new FakePointer(addr); }}
}}
class FakeMemory {{
  constructor(size, alignment) {{
    this.size = BigInt(size);
    this.alignment = BigInt(alignment);
    this.released = false;
    this._addr = 0x1000n + BigInt(slotsAllocated++) * 0x100n;
    this._stored = FakePointer.null();
    memoryByAddr.set(this._addr, this);
  }}
  static allocate(size, alignment) {{ return new FakeMemory(size, alignment); }}
  pointer() {{ return new FakePointer(this._addr); }}
  readPointer() {{ return this._stored; }}
  writePointer(_off, p) {{ this._stored = p; }}
  release() {{ if (!this.released) {{ this.released = true; slotsReleased++; }} }}
}}
class FakeOwnedCom {{
  constructor(ptr) {{ this.ptr = ptr; }}
  static assumeTransferred(ptr) {{ return new FakeOwnedCom(ptr); }}
  release() {{ comReleased++; }}
}}
function FakeSig() {{
  return new Proxy({{}}, {{ get() {{ return () => FakeSig(); }} }});
}}
function makeFakeInterface() {{
  return {{
    addMethodAt() {{ return this; }},
    method(slot) {{ return {{ slot }}; }},
  }};
}}
const fakeRawModule = {{
  WinGuid: {{ parse(s) {{ return {{ guid: s }}; }} }},
  DynComMethodSig: FakeSig,
  DynComRawStructLayout: {{ fromDescriptor(d) {{ return {{ byValueType() {{ return d; }} }}; }} }},
  DynComRawUnionLayout: {{ fromDescriptor(d) {{ return {{ byValueType() {{ return d; }} }}; }} }},
  DynCom: new Proxy({{
    bindComObject() {{}},
    asPointerBigint(v) {{ return BigInt(v); }},
    bstr(s) {{ return {{ bstr: s }}; }},
  }}, {{ get(target, prop) {{ return target[prop] ?? ((...args) => ({{ [prop]: args }})); }} }}),
  DynComUnsafe: {{
    registerIUnknownInterface() {{ return makeFakeInterface(); }},
    registerIInspectableInterface() {{ return makeFakeInterface(); }},
    borrowComPointer(addr, iid) {{
      if (borrowThrows) throw new Error('E_NOINTERFACE');
      return {{ addr, iid, released: false, release() {{ this.released = true; }} }};
    }},
  }},
  DynComRaw: {{
    pointerSize() {{ return 8; }},
    __validateGuid(g) {{ return g; }},
    __createDispatchState() {{ return {{ entered: false }}; }},
    __dispatchEntered(d) {{ return d.entered; }},
    __invokeAllTracked(_method, _obj, args, dispatch) {{
      dispatch.entered = true;
      invokeCount++;
      for (const arg of args) {{
        if (arg && typeof arg === 'object' && typeof arg.ptr === 'bigint') {{
          const mem = memoryByAddr.get(arg.ptr);
          if (mem && !mem.released) {{
            mem.writePointer(0, new FakePointer(slotWriteBackValue));
          }}
        }}
      }}
      return [nextDirectReturn];
    }},
  }},
  DynComRawCleanup: {{
    safeArrayDestroy() {{ safeArrayDestroyed++; }},
    coTaskMemFree() {{}},
    sysFreeString() {{}},
    localFree() {{}},
    globalFree() {{}},
    closeHandle() {{}},
    destroyIcon() {{}},
    deleteObject() {{ deleteObjectCount++; }},
  }},
  DynComRawMemory: FakeMemory,
  DynComRawOwnedComPointer: FakeOwnedCom,
  DynComRawPointer: FakePointer,
}};

const rt = {{}};
new Function('exports', 'require', {runtime_js})(rt, () => fakeRawModule);

function loadCompanion(code) {{
  const mod = {{}};
  new Function('exports', 'require', code)(
    mod,
    (spec) => spec.endsWith('runtime.js') ? rt : fakeRawModule,
  );
  return mod;
}}

const fakeNativeObj = {{ cast() {{ return fakeNativeObj; }}, release() {{}} }};
const {{ IXmlReaderUnsafe }} = loadCompanion({reader_js});
const {{ ID2D1GdiInteropRenderTargetUnsafe }} = loadCompanion({gdi_js});
const {{ ID2D1HwndRenderTargetUnsafe }} = loadCompanion({hwnd_js});
const {{ ID3DBlobUnsafe }} = loadCompanion({blob_js});
const {{ ICOMAdminCatalogUnsafe }} = loadCompanion({catalog_js});
const {{ IExtractImageUnsafe }} = loadCompanion({extract_js});

// --- Verify support.json allowedModes only advertise modes implemented in runtime.js ---
const supportDoc = JSON.parse({support_json});
const implementedPointerModes = new Set([
  'raw', 'unclassified', 'borrowed', 'coTaskMem', 'bstr',
  'localAlloc', 'globalAlloc', 'safeArray', 'com',
]);
const implementedHandleModes = new Set([
  'borrowed', 'raw', 'closeHandle', 'destroyIcon', 'deleteObject',
]);
for (const iface of supportDoc.interfaces) {{
  for (const method of iface.methods) {{
    for (const req of method.strategyRequirements) {{
      if (req.strategy === 'UnsafePointerOutput') {{
        assert.ok(Array.isArray(req.allowedModes) && req.allowedModes.length > 0);
        for (const mode of req.allowedModes) {{
          assert.ok(implementedPointerModes.has(mode), `unimplemented pointer mode: ${{mode}}`);
        }}
      }} else if (req.strategy === 'UnsafeHandleOutput') {{
        assert.ok(Array.isArray(req.allowedModes) && req.allowedModes.length > 0);
        for (const mode of req.allowedModes) {{
          assert.ok(implementedHandleModes.has(mode), `unimplemented handle mode: ${{mode}}`);
        }}
      }}
    }}
  }}
}}

// --- Pre-dispatch enforcement tests on real generated companions ---

// Case 0a: IXmlReaderUnsafe.getValue() (PCWSTR*) has allowedModes == ['borrowed', 'raw'] and rejects allocator modes BEFORE dispatch.
const xmlReader = IXmlReaderUnsafe.from(fakeNativeObj);
const xmlGetValueSupport = IXmlReaderUnsafe.support.methods.find(m => m.name === 'GetValue');
assert.deepEqual(xmlGetValueSupport.strategyRequirements[0].allowedModes, ['borrowed', 'raw']);
const lenMem = FakeMemory.allocate(4, 4);
invokeCount = 0;
for (const disallowed of [
  rt.UnsafePointerOutput.coTaskMem(),
  rt.UnsafePointerOutput.localAlloc(),
  rt.UnsafePointerOutput.globalAlloc(),
  rt.UnsafePointerOutput.bstr(),
  rt.UnsafePointerOutput.safeArray(),
  rt.UnsafePointerOutput.comOwned('00000000-0000-0000-c000-000000000046'),
  rt.UnsafePointerOutput.unclassified(),
]) {{
  assert.throws(() => xmlReader.getValue(disallowed, lenMem), TypeError);
  assert.equal(invokeCount, 0, 'const PCWSTR* output must reject allocator modes before native dispatch');
}}
slotWriteBackValue = 0x1111n;
assert.equal(xmlReader.getValue(rt.UnsafePointerOutput.borrowed(), lenMem).address, 0x1111n);
assert.equal(xmlReader.getValue(rt.UnsafePointerOutput.rawResponsibility(), lenMem).address, 0x1111n);
assert.equal(invokeCount, 2);
lenMem.release();

// Case 0b: ID2D1GdiInteropRenderTargetUnsafe.getDC() (HDC*) has allowedModes == ['borrowed', 'raw'] (no deleteDC) and rejects all destructors BEFORE dispatch.
const gdiTarget = ID2D1GdiInteropRenderTargetUnsafe.from(fakeNativeObj);
const getDcSupport = ID2D1GdiInteropRenderTargetUnsafe.support.methods.find(m => m.name === 'GetDC');
assert.deepEqual(getDcSupport.strategyRequirements[0].allowedModes, ['borrowed', 'raw']);
invokeCount = 0;
for (const disallowed of [
  rt.UnsafeHandleOutput.closeHandle(),
  rt.UnsafeHandleOutput.deleteObject(),
  rt.UnsafeHandleOutput.destroyIcon(),
]) {{
  assert.throws(() => gdiTarget.getDC(0, disallowed), TypeError);
  assert.equal(invokeCount, 0, 'HDC* output must reject all destructors before native dispatch');
}}
slotWriteBackValue = 0x1212n;
assert.equal(gdiTarget.getDC(0, rt.UnsafeHandleOutput.borrowed()).address, 0x1212n);
assert.equal(gdiTarget.getDC(0, rt.UnsafeHandleOutput.rawResponsibility()).address, 0x1212n);
assert.equal(invokeCount, 2);

// Case 1: ID2D1HwndRenderTargetUnsafe.getHwnd() rejects CloseHandle / DestroyIcon / DeleteObject BEFORE dispatch.
const hwndTarget = ID2D1HwndRenderTargetUnsafe.from(fakeNativeObj);
invokeCount = 0;
for (const disallowed of [
  rt.UnsafeHandleOutput.closeHandle(),
  rt.UnsafeHandleOutput.destroyIcon(),
  rt.UnsafeHandleOutput.deleteObject(),
]) {{
  assert.throws(() => hwndTarget.getHwnd(disallowed), TypeError);
  assert.equal(invokeCount, 0, 'disallowed handle cleanup must reject before native dispatch');
}}
nextDirectReturn = 0x1010n;
assert.equal(hwndTarget.getHwnd(rt.UnsafeHandleOutput.borrowed()).address, 0x1010n);
assert.equal(hwndTarget.getHwnd(rt.UnsafeHandleOutput.rawResponsibility()).address, 0x1010n);
assert.equal(invokeCount, 2);

// Case 2: ID3DBlobUnsafe.getBufferPointer() rejects CoTaskMem / Bstr / Local / Global / SafeArray / Com / Unclassified BEFORE dispatch.
const blob = ID3DBlobUnsafe.from(fakeNativeObj);
invokeCount = 0;
for (const disallowed of [
  rt.UnsafePointerOutput.coTaskMem(),
  rt.UnsafePointerOutput.bstr(),
  rt.UnsafePointerOutput.localAlloc(),
  rt.UnsafePointerOutput.globalAlloc(),
  rt.UnsafePointerOutput.safeArray(),
  rt.UnsafePointerOutput.comOwned('00000000-0000-0000-c000-000000000046'),
  rt.UnsafePointerOutput.unclassified(),
]) {{
  assert.throws(() => blob.getBufferPointer(disallowed), TypeError);
  assert.equal(invokeCount, 0, 'disallowed direct-return ownership must reject before native dispatch');
}}
nextDirectReturn = 0x2020n;
assert.equal(blob.getBufferPointer(rt.UnsafePointerOutput.borrowed()).address, 0x2020n);
assert.equal(blob.getBufferPointer(rt.UnsafePointerOutput.rawResponsibility()).address, 0x2020n);
assert.equal(invokeCount, 2);

// Case 3: ICOMAdminCatalogUnsafe.getMultipleComponentsInfo() (VT_VARIANT SAFEARRAY**) rejects CoTaskMem / Bstr / Local / Global / Com / Unclassified BEFORE dispatch.
const catalog = ICOMAdminCatalogUnsafe.from(fakeNativeObj);
const inputSa = FakeMemory.allocate(16, 8);
invokeCount = 0;
for (const disallowed of [
  rt.UnsafePointerOutput.coTaskMem(),
  rt.UnsafePointerOutput.bstr(),
  rt.UnsafePointerOutput.localAlloc(),
  rt.UnsafePointerOutput.globalAlloc(),
  rt.UnsafePointerOutput.comOwned('00000000-0000-0000-c000-000000000046'),
  rt.UnsafePointerOutput.unclassified(),
]) {{
  assert.throws(
    () => catalog.getMultipleComponentsInfo(
      'app',
      inputSa,
      disallowed,
      rt.UnsafePointerOutput.safeArray(),
      rt.UnsafePointerOutput.safeArray(),
      rt.UnsafePointerOutput.safeArray(),
    ),
    TypeError,
  );
  assert.equal(invokeCount, 0, 'disallowed SAFEARRAY** ownership must reject before native dispatch');
}}
slotWriteBackValue = 0x3030n;
const [sa0, sa1, sa2, sa3] = catalog.getMultipleComponentsInfo(
  'app',
  inputSa,
  rt.UnsafePointerOutput.safeArray(),
  rt.UnsafePointerOutput.borrowed(),
  rt.UnsafePointerOutput.rawResponsibility(),
  rt.UnsafePointerOutput.safeArray(),
);
assert.equal(invokeCount, 1);
assert.equal(sa1.address, 0x3030n);
assert.equal(sa2.address, 0x3030n);
sa0.release();
sa3.release();
assert.equal(safeArrayDestroyed, 2);
inputSa.release();

// Case 4: IExtractImageUnsafe.extract() (Out HBITMAP*) rejects CloseHandle / DestroyIcon BEFORE dispatch, accepts DeleteObject / Borrowed / Raw.
const extractImage = IExtractImageUnsafe.from(fakeNativeObj);
invokeCount = 0;
for (const disallowed of [
  rt.UnsafeHandleOutput.closeHandle(),
  rt.UnsafeHandleOutput.destroyIcon(),
]) {{
  assert.throws(() => extractImage.extract(disallowed), TypeError);
  assert.equal(invokeCount, 0, 'disallowed HBITMAP cleanup must reject before native dispatch');
}}
slotWriteBackValue = 0x4040n;
const bmpOwned = extractImage.extract(rt.UnsafeHandleOutput.deleteObject());
assert.equal(bmpOwned.pointer.address, 0x4040n);
bmpOwned.release();
assert.equal(deleteObjectCount, 1);
assert.equal(extractImage.extract(rt.UnsafeHandleOutput.borrowed()).address, 0x4040n);
assert.equal(extractImage.extract(rt.UnsafeHandleOutput.rawResponsibility()).address, 0x4040n);
assert.equal(invokeCount, 3);

// --- Low-level DirectReturn & SafeArray runtime helper checks ---
const slotsBeforeLowLevel = slotsAllocated;
const releasedBeforeLowLevel = slotsReleased;

// 1. DirectReturn rejects mismatched strategy class and caller-supplied slot.
const explicitSlot = FakeMemory.allocate(8, 8);
assert.throws(
  () => rt.__prepareDirectOutput(rt.UnsafeHandleOutput.borrowed(), 'UnsafePointerOutput', 'returnOutput'),
  /exact generated UnsafePointerOutput/,
);
assert.throws(
  () => rt.__prepareDirectOutput(rt.UnsafePointerOutput.borrowed(), 'UnsafeHandleOutput', 'returnOutput'),
  /exact generated UnsafeHandleOutput/,
);
assert.throws(
  () => rt.__prepareDirectOutput(rt.UnsafePointerOutput.borrowed(explicitSlot), 'UnsafePointerOutput', 'returnOutput'),
  /does not accept a caller-supplied output slot/,
);
explicitSlot.release();

// 2. DirectReturn borrowed / null / nullable / SafeArray cleanup.
const borrowed = rt.UnsafePointerOutput.borrowed();
const borrowedRec = rt.__prepareDirectOutput(borrowed, 'UnsafePointerOutput', 'returnOutput');
rt.__activateStrategies([borrowedRec]);
const borrowedPtr = rt.__finishDirectOutput(borrowedRec, new FakePointer(0x42n));
assert.equal(borrowedPtr.address, 0x42n);
assert.throws(() => rt.__prepareDirectOutput(borrowed, 'UnsafePointerOutput', 'returnOutput'), /finished/);

const reqNull = rt.__prepareDirectOutput(rt.UnsafePointerOutput.borrowed(), 'UnsafePointerOutput', 'returnOutput');
rt.__activateStrategies([reqNull]);
assert.throws(() => rt.__finishDirectOutput(reqNull, FakePointer.null()), /Required pointer output was null/);

const optNull = rt.__prepareDirectOutput(rt.UnsafeHandleOutput.borrowed(null, true), 'UnsafeHandleOutput', 'returnOutput');
rt.__activateStrategies([optNull]);
assert.equal(rt.__finishDirectOutput(optNull, FakePointer.null()), null);

const saOut = rt.__prepareDirectOutput(rt.UnsafePointerOutput.safeArray(), 'UnsafePointerOutput', 'returnOutput');
rt.__activateStrategies([saOut]);
const ownedSa = rt.__finishDirectOutput(saOut, new FakePointer(0x88n));
assert.equal(ownedSa.pointer.address, 0x88n);
ownedSa.release();
assert.equal(safeArrayDestroyed, 3);

// 3. DirectReturn COM output releases transferred +1 even when borrowComPointer throws.
borrowThrows = true;
comReleased = 0;
const badCom = rt.__prepareDirectOutput(rt.UnsafePointerOutput.comOwned('iid-1'), 'UnsafePointerOutput', 'returnOutput');
rt.__activateStrategies([badCom]);
assert.throws(() => rt.__finishDirectOutput(badCom, new FakePointer(0x99n)), /E_NOINTERFACE/);
assert.equal(comReleased, 1);

// 4. DirectReturn pre-finish failure (__failStrategy) also releases its temporary slot.
const failDirectRec = rt.__prepareDirectOutput(rt.UnsafePointerOutput.borrowed(), 'UnsafePointerOutput', 'returnOutput');
rt.__activateStrategies([failDirectRec]);
assert.equal(rt.__failStrategy(failDirectRec), null);

// 5. Parameter-slot SafeArray cleanup on failure.
const saSlot = FakeMemory.allocate(8, 8);
const saParam = rt.__prepareStrategy(rt.UnsafePointerOutput.safeArray(saSlot), 'UnsafePointerOutput', 'ppsa');
rt.__activateStrategies([saParam]);
saSlot.writePointer(0, new FakePointer(0x123n));
rt.__failStrategy(saParam);
assert.equal(safeArrayDestroyed, 4);
saSlot.release();

// Every dispatched or explicit slot in the low-level probe (excluding the 2 rejected-at-prepare probes) is released.
assert.equal(
  slotsReleased - releasedBeforeLowLevel,
  slotsAllocated - slotsBeforeLowLevel - 2,
  'all dispatched temporary output slots must be released',
);
"#,
        runtime_js = serde_json::to_string(&runtime_js).unwrap(),
        support_json = serde_json::to_string(&support_json).unwrap(),
        reader_js = serde_json::to_string(&reader_js).unwrap(),
        gdi_js = serde_json::to_string(&gdi_js).unwrap(),
        blob_js = serde_json::to_string(&blob_js).unwrap(),
        hwnd_js = serde_json::to_string(&hwnd_js).unwrap(),
        catalog_js = serde_json::to_string(&catalog_js).unwrap(),
        extract_js = serde_json::to_string(&extract_js).unwrap(),
    );
    let mut child = Command::new("node")
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn node runtime probe");
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(probe.as_bytes())
        .unwrap();
    let probe_out = child.wait_with_output().unwrap();
    assert!(
        probe_out.status.success(),
        "runtime probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&probe_out.stdout),
        String::from_utf8_lossy(&probe_out.stderr)
    );
}
