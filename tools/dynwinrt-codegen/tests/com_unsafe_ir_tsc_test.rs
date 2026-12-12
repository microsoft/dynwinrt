// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Strict `tsc --noEmit --strict` (`skipLibCheck: false`) and Node runtime
//! verification of generated JS/TS `*Unsafe` v2 companions across all manual
//! contract shapes: direct pointees, `CountConst` counted buffers, required
//! trailing options (`ownership` / `cleanup`), multi-output `{ outputs }`,
//! inline `InOut IFoo**` interface replacement, `{ ownership: 'com', as }`,
//! direct-return pointer/handle outputs, prototype pollution / plain-object
//! hardening, one-shot `takeFailurePointer()`, and `Symbol.dispose`.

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

    let tmp = support::TempDir::new("unsafe-ir-v2-tsc");
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--class-name",
            "Windows.Win32.Data.Xml.XmlLite.IXmlReader,\
             Windows.Win32.AI.MachineLearning.WinML.IWinMLModel,\
             Windows.Win32.AI.MachineLearning.WinML.IWinMLEvaluationContext,\
             Windows.Win32.Graphics.Direct2D.ID2D1GdiInteropRenderTarget,\
             Windows.Win32.Graphics.Direct3D.ID3DBlob,\
             Windows.Win32.Graphics.Direct2D.ID2D1HwndRenderTarget,\
             Windows.Win32.System.ComponentServices.ICOMAdminCatalog,\
             Windows.Win32.UI.Shell.IExtractImage,\
             Windows.Win32.Graphics.DirectWrite.IDWriteFontFace,\
             Windows.Win32.System.Mmc.IExtendPropertySheet2,\
             Windows.Win32.System.ClrHosting.IHostMalloc,\
             Windows.Win32.Graphics.Dxgi.IDXGIObject,\
             Windows.Win32.Graphics.Imaging.IWICBitmapEncoder,\
             Windows.Win32.NetworkManagement.NetworkPolicyServer.ISdoMachine2,\
             Windows.Win32.Devices.Fax.IStillImageW",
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
  IWinMLEvaluationContextUnsafe,
  ID2D1GdiInteropRenderTargetUnsafe,
  ID3DBlobUnsafe,
  ID2D1HwndRenderTargetUnsafe,
  ICOMAdminCatalogUnsafe,
  IExtractImageUnsafe,
  IDWriteFontFaceUnsafe,
  IExtendPropertySheet2Unsafe,
  IHostMallocUnsafe,
  IDXGIObjectUnsafe,
  IWICBitmapEncoderUnsafe,
  ISdoMachine2Unsafe,
  IStillImageWUnsafe,
  UnsafeOwnedPointer,
  UnsafeOwnedHandle,
  UnsafeInterfaceReplacementResult,
} from './com/unsafe/index.js';
import type {
  ComProjectionConstructor,
  DynComUnsafeError,
  PointerOutputResult,
  HandleOutputResult,
} from './com/unsafe/index.js';
import type {
  DynComRawMemory,
  DynComRawOwnedComPointer,
  DynComRawPointer,
  DynWinRtValue,
  WinGuid,
} from '@microsoft/dynwinrt/com/unsafe';

declare const native: DynWinRtValue;
declare const mem: DynComRawMemory;
declare const ptr: DynComRawPointer;
declare const comOwner: DynComRawOwnedComPointer;
declare const guid: WinGuid;
declare const dynamicNullable: boolean;
declare const branchFlag: boolean;

interface FakeSafeFactory {
  readonly isFakeFactory: true;
  release(): void;
}
interface FakeSafeSecondary {
  readonly isFakeSecondary: true;
  release(): void;
}
declare const FakeSafeFactoryClass: ComProjectionConstructor<FakeSafeFactory>;
declare const FakeSafeSecondaryClass: ComProjectionConstructor<FakeSafeSecondary>;

// 1. Direct In pointee + single general pointer output (non-null by default, nullable when requested)
const ctx = IWinMLEvaluationContextUnsafe.from(native);
ctx.bindValue(mem);
ctx.bindValue(ptr);
// @ts-expect-error required In pointee rejects null
ctx.bindValue(null);

const rawCtxVal: DynComRawPointer = ctx.getValueByName(mem, { ownership: 'raw' });
const ownedCtxVal: UnsafeOwnedPointer = ctx.getValueByName(mem, { ownership: 'coTaskMem' });
const nullableCtxVal: UnsafeOwnedPointer | null = ctx.getValueByName(mem, { ownership: 'coTaskMem', nullable: true });
const dynamicCtxVal: UnsafeOwnedPointer | null = ctx.getValueByName(mem, { ownership: 'coTaskMem', nullable: dynamicNullable });
const comRawCtxVal: DynWinRtValue = ctx.getValueByName(mem, { ownership: 'com', iid: guid });
const projectedCtxVal: FakeSafeFactory = ctx.getValueByName(mem, { ownership: 'com', as: FakeSafeFactoryClass });
void [rawCtxVal, ownedCtxVal, nullableCtxVal, dynamicCtxVal, comRawCtxVal, projectedCtxVal];
// @ts-expect-error non-null coTaskMem output cannot be assigned null without nullable: true
const strictNonNullCheck: null = ctx.getValueByName(mem, { ownership: 'coTaskMem' });
void strictNonNullCheck;
// @ts-expect-error missing required trailing options object
ctx.getValueByName(mem);
// @ts-expect-error unknown ownership literal rejected
ctx.getValueByName(mem, { ownership: 'unclassified' });
// @ts-expect-error com ownership requires iid or as
ctx.getValueByName(mem, { ownership: 'com' });
// @ts-expect-error com ownership rejects supplying both iid and as
ctx.getValueByName(mem, { ownership: 'com', iid: guid, as: FakeSafeFactoryClass });
// @ts-expect-error non-com ownership rejects iid
ctx.getValueByName(mem, { ownership: 'raw', iid: guid });

// 2. IHostMalloc: alloc + direct free
const hostMalloc = IHostMallocUnsafe.from(native);
const allocBlock: DynComRawPointer = hostMalloc.alloc(256n, 0, { ownership: 'raw' });
hostMalloc.free(allocBlock);
hostMalloc.free(mem);
// @ts-expect-error missing required trailing options
hostMalloc.alloc(256n, 0);

// 3. IDXGIObject: setPrivateData + getParent with `as`
const dxgi = IDXGIObjectUnsafe.from(native);
dxgi.setPrivateData(mem, 16, mem);
dxgi.setPrivateData(mem, 16, ptr);
const parentFactory: FakeSafeFactory = dxgi.getParent(mem, { ownership: 'com', as: FakeSafeFactoryClass });
void parentFactory;

// 4. IXmlReader::GetValue (PCWSTR*) allows ONLY borrowed | raw, and optional pcwchValue accepts null
const reader = IXmlReaderUnsafe.from(native);
const xmlVal: DynComRawPointer = reader.getValue(mem, { ownership: 'borrowed' });
const xmlValNullLen: DynComRawPointer = reader.getValue(null, { ownership: 'raw' });
void [xmlVal, xmlValNullLen];
// @ts-expect-error const PCWSTR* rejects coTaskMem
reader.getValue(mem, { ownership: 'coTaskMem' });
// @ts-expect-error const PCWSTR* rejects bstr
reader.getValue(mem, { ownership: 'bstr' });
// @ts-expect-error const PCWSTR* rejects com
reader.getValue(mem, { ownership: 'com', iid: guid });
// @ts-expect-error missing trailing options
reader.getValue(mem);

// 5. Multi-output pointer methods: IWinMLModel & IDWriteFontFace
const model = IWinMLModelUnsafe.from(native);
const metaRes = model.enumerateMetadata(0, {
  outputs: {
    pKey: { ownership: 'borrowed' },
    pValue: { ownership: 'raw', nullable: true },
  },
});
const metaKey: DynComRawPointer = metaRes.pKey;
const metaVal: DynComRawPointer | null = metaRes.pValue;
void [metaKey, metaVal];
// @ts-expect-error missing required output key pValue
model.enumerateMetadata(0, { outputs: { pKey: { ownership: 'borrowed' } } });

const fontFace = IDWriteFontFaceUnsafe.from(native);
const { tableData, tableContext } = fontFace.tryGetFontTable(0, mem, mem, {
  outputs: {
    tableData: { ownership: 'borrowed' },
    tableContext: { ownership: 'coTaskMem' },
  },
});
const td: DynComRawPointer = tableData;
const tc: UnsafeOwnedPointer = tableContext;
void [td, tc];
// @ts-expect-error multi-output requires { outputs: ... } wrapper
fontFace.tryGetFontTable(0, mem, mem, { tableData: { ownership: 'borrowed' }, tableContext: { ownership: 'raw' } });

// 6. Handle outputs: GetDC (HDC* -> borrowed | raw), Extract (HBITMAP* -> deleteObject | borrowed | raw), GetWatermarks (3x HBITMAP*)
const gdi = ID2D1GdiInteropRenderTargetUnsafe.from(native);
const dc: DynComRawPointer = gdi.getDC(0, { cleanup: 'borrowed' });
void dc;
// @ts-expect-error HDC* rejects deleteDC
gdi.getDC(0, { cleanup: 'deleteDC' });
// @ts-expect-error HDC* rejects deleteObject
gdi.getDC(0, { cleanup: 'deleteObject' });
// @ts-expect-error handle output requires cleanup, not ownership
gdi.getDC(0, { ownership: 'borrowed' });

const extractImg = IExtractImageUnsafe.from(native);
const bmpOwned: UnsafeOwnedHandle = extractImg.extract({ cleanup: 'deleteObject' });
const bmpVal: bigint = bmpOwned.value;
const bmpCleanup: 'closeHandle' | 'destroyIcon' | 'deleteObject' | 'regCloseKey' | 'deleteDC' | 'destroyMenu' = bmpOwned.cleanup;
const bmpRaw: DynComRawPointer = extractImg.extract({ cleanup: 'raw' });
void [bmpOwned, bmpVal, bmpCleanup, bmpRaw];
// @ts-expect-error UnsafeOwnedHandle must NOT expose .view() memory dereferencing
bmpOwned.view(16, 4);
// @ts-expect-error owned handle output returns UnsafeOwnedHandle, not UnsafeOwnedPointer
const wrongHandleAsPointer: UnsafeOwnedPointer = extractImg.extract({ cleanup: 'deleteObject' });
void wrongHandleAsPointer;
// @ts-expect-error HBITMAP* rejects closeHandle
extractImg.extract({ cleanup: 'closeHandle' });
// @ts-expect-error HBITMAP* rejects destroyIcon
extractImg.extract({ cleanup: 'destroyIcon' });

const propSheet = IExtendPropertySheet2Unsafe.from(native);
const watermarks = propSheet.getWatermarks(native, mem, {
  outputs: {
    lphWatermark: { cleanup: 'deleteObject' },
    lphHeader: { cleanup: 'borrowed' },
    lphPalette: { cleanup: 'raw', nullable: true },
  },
});
const wm: UnsafeOwnedHandle = watermarks.lphWatermark;
const hdr: DynComRawPointer = watermarks.lphHeader;
const pal: DynComRawPointer | null = watermarks.lphPalette;
void [wm, hdr, pal];
// @ts-expect-error HBITMAP* in multi-output rejects closeHandle
propSheet.getWatermarks(native, mem, { outputs: { lphWatermark: { cleanup: 'closeHandle' }, lphHeader: { cleanup: 'borrowed' }, lphPalette: { cleanup: 'raw' } } });

// 7. VT_VARIANT SAFEARRAY** multi-output (ICOMAdminCatalog)
const catalog = ICOMAdminCatalogUnsafe.from(native);
const compInfo = catalog.getMultipleComponentsInfo('app', mem, {
  outputs: {
    ppsaVarCLSIDs: { ownership: 'safeArray' },
    ppsaVarClassNames: { ownership: 'borrowed' },
    ppsaVarFileFlags: { ownership: 'raw' },
    ppsaVarComponentFlags: { ownership: 'safeArray', nullable: true },
  },
});
const sa0: UnsafeOwnedPointer = compInfo.ppsaVarCLSIDs;
const sa1: DynComRawPointer = compInfo.ppsaVarClassNames;
const sa2: DynComRawPointer = compInfo.ppsaVarFileFlags;
const sa3: UnsafeOwnedPointer | null = compInfo.ppsaVarComponentFlags;
void [sa0, sa1, sa2, sa3];
// @ts-expect-error SAFEARRAY** rejects coTaskMem
catalog.getMultipleComponentsInfo('app', mem, { outputs: { ppsaVarCLSIDs: { ownership: 'coTaskMem' }, ppsaVarClassNames: { ownership: 'safeArray' }, ppsaVarFileFlags: { ownership: 'safeArray' }, ppsaVarComponentFlags: { ownership: 'safeArray' } } });

// 8. Direct-return pointer & handle (ID3DBlob, ID2D1HwndRenderTarget)
const blob = ID3DBlobUnsafe.from(native);
const bufPtr: DynComRawPointer = blob.getBufferPointer({ ownership: 'borrowed' });
void bufPtr;
// @ts-expect-error direct-return pointer rejects coTaskMem
blob.getBufferPointer({ ownership: 'coTaskMem' });
// @ts-expect-error direct-return pointer rejects slot
blob.getBufferPointer({ ownership: 'borrowed', slot: mem });
// @ts-expect-error direct-return pointer requires options
blob.getBufferPointer();

const hwndTarget = ID2D1HwndRenderTargetUnsafe.from(native);
const hwnd: DynComRawPointer = hwndTarget.getHwnd({ cleanup: 'borrowed' });
void hwnd;
// @ts-expect-error direct-return HWND rejects closeHandle
hwndTarget.getHwnd({ cleanup: 'closeHandle' });
// @ts-expect-error direct-return HWND rejects slot
hwndTarget.getHwnd({ cleanup: 'borrowed', slot: mem });
// @ts-expect-error direct-return HWND requires cleanup, not ownership
hwndTarget.getHwnd({ ownership: 'borrowed' });

// 9. Inline InOut IFoo** replacement (IWICBitmapEncoder, ISdoMachine2)
const encoder = IWICBitmapEncoderUnsafe.from(native);
const repRes: UnsafeInterfaceReplacementResult = encoder.createNewFrame(mem, {
  owner: comOwner,
  mode: 'preservesOld',
});
const repWithIid: UnsafeInterfaceReplacementResult = encoder.createNewFrame(mem, {
  owner: comOwner,
  mode: 'consumesOld',
  iid: guid,
  slot: mem,
});
void [repRes, repWithIid];
// @ts-expect-error invalid replacement mode rejected
encoder.createNewFrame(mem, { owner: comOwner, mode: 'invalid' });
// @ts-expect-error missing owner rejected
encoder.createNewFrame(mem, { mode: 'preservesOld' });

const sdo = ISdoMachine2Unsafe.from(native);
const dualRep = sdo.syncConfigAgainstTemplates(
  'svc',
  { owner: comOwner, mode: 'preservesOld' },
  { owner: comOwner, mode: 'unchanged' },
  0,
);
const cfgRep: UnsafeInterfaceReplacementResult = dualRep.ppConfigRoot;
const tplRep: UnsafeInterfaceReplacementResult = dualRep.ppTemplatesRoot;
void [cfgRep, tplRep];

// 10. CountConst counted buffer (IStillImageW)
const sti = IStillImageWUnsafe.from(native);
sti.getSTILaunchInformation(mem, mem, mem);
sti.getSTILaunchInformation(mem, null, mem);
// @ts-expect-error writable CountedBuffer requires DynComRawMemory, not raw pointer
sti.getSTILaunchInformation(ptr, mem, mem);
// @ts-expect-error required CountedBuffer rejects null
sti.getSTILaunchInformation(null, mem, mem);

// 11. Widened discriminator union variable tests (must distribute over ownership/cleanup/as!)
declare const widenedPtrMode: 'raw' | 'coTaskMem';
const widenedPtrOpts: { readonly ownership: 'raw' | 'coTaskMem' } = { ownership: widenedPtrMode };
const widenedPtrRes: DynComRawPointer | UnsafeOwnedPointer = ctx.getValueByName(mem, widenedPtrOpts);
void widenedPtrRes;
// @ts-expect-error widened { ownership: 'raw' | 'coTaskMem' } cannot be assigned to DynComRawPointer alone
const widenedPtrNarrowRaw: DynComRawPointer = ctx.getValueByName(mem, widenedPtrOpts);
// @ts-expect-error widened { ownership: 'raw' | 'coTaskMem' } cannot be assigned to UnsafeOwnedPointer alone
const widenedPtrNarrowOwned: UnsafeOwnedPointer = ctx.getValueByName(mem, widenedPtrOpts);
void [widenedPtrNarrowRaw, widenedPtrNarrowOwned];

declare const widenedHandleMode: 'raw' | 'deleteObject';
const widenedHandleOpts: { readonly cleanup: 'raw' | 'deleteObject' } = { cleanup: widenedHandleMode };
const widenedHandleRes: DynComRawPointer | UnsafeOwnedHandle = extractImg.extract(widenedHandleOpts);
void widenedHandleRes;
// @ts-expect-error widened { cleanup: 'raw' | 'deleteObject' } cannot be assigned to DynComRawPointer alone
const widenedHandleNarrowRaw: DynComRawPointer = extractImg.extract(widenedHandleOpts);
// @ts-expect-error widened { cleanup: 'raw' | 'deleteObject' } cannot be assigned to UnsafeOwnedHandle alone
const widenedHandleNarrowOwned: UnsafeOwnedHandle = extractImg.extract(widenedHandleOpts);
void [widenedHandleNarrowRaw, widenedHandleNarrowOwned];

const widenedComSpread = {
  ownership: 'com' as const,
  ...(branchFlag ? { as: FakeSafeFactoryClass } : { iid: guid }),
};
const widenedComSpreadRes: FakeSafeFactory | DynWinRtValue = ctx.getValueByName(mem, widenedComSpread);
void widenedComSpreadRes;
// @ts-expect-error widened COM spread cannot be assigned to DynWinRtValue alone
const widenedComSpreadOnlyRaw: DynWinRtValue = ctx.getValueByName(mem, widenedComSpread);
// @ts-expect-error widened COM spread cannot be assigned to FakeSafeFactory alone
const widenedComSpreadOnlyProjected: FakeSafeFactory = ctx.getValueByName(mem, widenedComSpread);
void [widenedComSpreadOnlyRaw, widenedComSpreadOnlyProjected];

const widenedComAsUnion: { readonly ownership: 'com'; readonly as: ComProjectionConstructor<FakeSafeFactory> | ComProjectionConstructor<FakeSafeSecondary> } = {
  ownership: 'com',
  as: branchFlag ? FakeSafeFactoryClass : FakeSafeSecondaryClass,
};
const widenedComAsUnionRes: FakeSafeFactory | FakeSafeSecondary = ctx.getValueByName(mem, widenedComAsUnion);
void widenedComAsUnionRes;
// @ts-expect-error union of constructors cannot narrow to FakeSafeFactory alone
const widenedComAsNarrow: FakeSafeFactory = ctx.getValueByName(mem, widenedComAsUnion);
void widenedComAsNarrow;

// Direct type-level utility checks for widened union options
type WidenedPtrUtil = PointerOutputResult<{ readonly ownership: 'raw' | 'coTaskMem' }>;
type WidenedHandleUtil = HandleOutputResult<{ readonly cleanup: 'raw' | 'closeHandle' }>;
declare const utilPtr: WidenedPtrUtil;
declare const utilHandle: WidenedHandleUtil;
const checkUtilPtr: DynComRawPointer | UnsafeOwnedPointer = utilPtr;
const checkUtilHandle: DynComRawPointer | UnsafeOwnedHandle = utilHandle;
// @ts-expect-error WidenedPtrUtil includes UnsafeOwnedPointer
const checkUtilPtrNarrow: DynComRawPointer = utilPtr;
// @ts-expect-error WidenedHandleUtil includes UnsafeOwnedHandle
const checkUtilHandleNarrow: DynComRawPointer = utilHandle;
void [checkUtilPtr, checkUtilHandle, checkUtilPtrNarrow, checkUtilHandleNarrow];

// Multi-output with widened discriminator variable
const widenedMultiRes = fontFace.tryGetFontTable(0, mem, mem, {
  outputs: {
    tableData: widenedPtrOpts,
    tableContext: { ownership: 'raw' },
  },
});
const widenedMultiTd: DynComRawPointer | UnsafeOwnedPointer = widenedMultiRes.tableData;
// @ts-expect-error widened multi-output field cannot narrow to DynComRawPointer alone
const widenedMultiTdNarrow: DynComRawPointer = widenedMultiRes.tableData;
void [widenedMultiTd, widenedMultiTdNarrow];

// 12. Failure error shape (one-shot take(), address, claimed, NO .pointer!) & disposal methods
declare const unsafeErr: DynComUnsafeError;
const firstFail = unsafeErr.unsafeOutputs?.[0];
const firstFailAddr: bigint | undefined = firstFail?.address;
const firstFailClaimed: boolean | undefined = firstFail?.claimed;
const firstFailPtr: DynComRawPointer | undefined = firstFail?.take();
// @ts-expect-error UnsafeFailureOutput must NOT expose .pointer directly (prevents bypassing one-shot take())
const bypassedPtr = firstFail?.pointer;
void [firstFailAddr, firstFailClaimed, firstFailPtr, bypassedPtr];
ctx.dispose();
ownedCtxVal.dispose();
bmpOwned.dispose();
repRes.dispose();
"#,
    )
    .expect("write strict tsc consumer");

    support::run_strict_tsc(&tsc, tmp.path());

    // Verify all generated JS files parse cleanly with `node --check`.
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
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Graphics.DirectWrite",
                "IDWriteFontFaceUnsafe",
                "js",
            )
            .unwrap()
        ),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Devices.Fax",
                "IStillImageWUnsafe",
                "js",
            )
            .unwrap()
        ),
        format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(
                "Windows.Win32.Graphics.Imaging",
                "IWICBitmapEncoderUnsafe",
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

    let read_unsafe = |ns: &str, cls: &str| {
        fs::read_to_string(tmp.path().join(format!(
            "com/unsafe/{}",
            dynwinrt_codegen::codegen::com::canonical_module_file_path(ns, cls, "js").unwrap()
        )))
        .unwrap()
    };
    let runtime_js = fs::read_to_string(tmp.path().join("com/unsafe/runtime.js")).unwrap();
    let support_json = fs::read_to_string(tmp.path().join("com/unsafe/support.json")).unwrap();
    let reader_js = read_unsafe("Windows.Win32.Data.Xml.XmlLite", "IXmlReaderUnsafe");
    let gdi_js = read_unsafe(
        "Windows.Win32.Graphics.Direct2D",
        "ID2D1GdiInteropRenderTargetUnsafe",
    );
    let blob_js = read_unsafe("Windows.Win32.Graphics.Direct3D", "ID3DBlobUnsafe");
    let hwnd_js = read_unsafe(
        "Windows.Win32.Graphics.Direct2D",
        "ID2D1HwndRenderTargetUnsafe",
    );
    let catalog_js = read_unsafe(
        "Windows.Win32.System.ComponentServices",
        "ICOMAdminCatalogUnsafe",
    );
    let extract_js = read_unsafe("Windows.Win32.UI.Shell", "IExtractImageUnsafe");
    let prop_sheet_js = read_unsafe("Windows.Win32.System.Mmc", "IExtendPropertySheet2Unsafe");
    let font_face_js = read_unsafe(
        "Windows.Win32.Graphics.DirectWrite",
        "IDWriteFontFaceUnsafe",
    );
    let sti_js = read_unsafe("Windows.Win32.Devices.Fax", "IStillImageWUnsafe");
    let dxgi_js = read_unsafe("Windows.Win32.Graphics.Dxgi", "IDXGIObjectUnsafe");
    let encoder_js = read_unsafe("Windows.Win32.Graphics.Imaging", "IWICBitmapEncoderUnsafe");

    let probe = format!(
        r#"
const assert = require('node:assert/strict');

let safeArrayDestroyed = 0;
let deleteObjectCount = 0;
let deleteObjectThrows = false;
let viewReleaseThrows = false;
let coTaskMemFreed = 0;
let comReleased = 0;
let borrowedComReleased = 0;
let borrowThrows = false;
let projectAsThrows = false;
let slotsAllocated = 0;
let slotsReleased = 0;
let invokeCount = 0;
let invokeThrows = false;
let invokePreDispatchThrows = false;
let nextDirectReturn = 0x5555n;
let slotWriteBackValue = 0x7777n;
let slotWriteBackQueue = null;
let onCoTaskMemFree = null;
const viewEvents = [];
const memoryByAddr = new Map();

class FakePointer {{
  constructor(address, allocation = null) {{
    this._address = BigInt(address);
    this._allocation = allocation;
  }}
  get address() {{
    if (this._allocation && this._allocation.released) throw new Error('Raw COM memory has been released');
    return this._address;
  }}
  get isNull() {{ return this.address === 0n; }}
  toValue() {{ return {{ ptr: this.address }}; }}
  static null() {{ return new FakePointer(0n); }}
  static fromAddress(addr) {{ return new FakePointer(addr); }}
}}
class FakeMemory {{
  constructor(size, alignment, track = true) {{
    this.size = BigInt(size);
    this.alignment = BigInt(alignment);
    this._addr = 0x1000n + BigInt(slotsAllocated++) * 0x1000n;
    this._allocation = {{
      released: false,
      addr: this._addr,
      viewOf: undefined,
    }};
    this._stored = FakePointer.null();
    if (track) memoryByAddr.set(this._addr, this);
  }}
  get released() {{ return this._allocation.released; }}
  set released(v) {{ this._allocation.released = v; }}
  static allocate(size, alignment) {{ return new FakeMemory(size, alignment, true); }}
  static fromUnsafePointer(ptr, size, alignment) {{
    const m = new FakeMemory(size, alignment, false);
    m._allocation.viewOf = ptr.address;
    return m;
  }}
  __createInvalidator() {{
    const weakAlloc = new WeakRef(this._allocation);
    return {{
      invalidate() {{
        const alloc = weakAlloc.deref();
        if (!alloc) return;
        if (alloc.viewOf !== undefined && viewReleaseThrows) {{
          throw new Error('view-release-boom');
        }}
        if (!alloc.released) {{
          alloc.released = true;
          slotsReleased++;
          if (alloc.viewOf !== undefined) viewEvents.push(`release-view:${{alloc.viewOf.toString(16)}}`);
        }}
      }},
      isDead() {{
        return weakAlloc.deref() === undefined;
      }},
    }};
  }}
  pointer() {{
    if (this._allocation.released) throw new Error('Raw COM memory has been released');
    return new FakePointer(this._addr, this._allocation);
  }}
  readBytes() {{
    if (this._allocation.released) throw new Error('Raw COM memory has been released');
    return Buffer.alloc(4);
  }}
  readPointer() {{ return this._stored; }}
  writePointer(_off, p) {{ this._stored = p; }}
  release() {{
    if (this._allocation.viewOf !== undefined && viewReleaseThrows) {{
      throw new Error('view-release-boom');
    }}
    if (!this._allocation.released) {{
      this._allocation.released = true;
      slotsReleased++;
      if (this._allocation.viewOf !== undefined) viewEvents.push(`release-view:${{this._allocation.viewOf.toString(16)}}`);
    }}
  }}
}}
class FakeOwnedCom {{
  constructor(ptr) {{ this.ptr = ptr; this.address = ptr.address; this.released = false; }}
  static assumeTransferred(ptr) {{ return new FakeOwnedCom(ptr); }}
  pointer() {{ if (this.released) throw new Error('released'); return this.ptr; }}
  retain() {{ return new FakeOwnedCom(this.ptr); }}
  release() {{ if (!this.released) {{ this.released = true; comReleased++; }} }}
}}
class FakeProjectedClass {{
  constructor(nativeVal) {{ this._obj = nativeVal; this.released = false; }}
  release() {{ this.released = true; }}
}}
const registeredProjections = new Map([[FakeProjectedClass, {{ guid: 'registered-iid' }}]]);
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
  __comProjectionIid(cls) {{
    const iid = registeredProjections.get(cls);
    if (!iid) throw new TypeError('Expected a registered generated safe COM interface type');
    return iid;
  }},
  projectAs(val, cls) {{
    if (!registeredProjections.has(cls)) throw new TypeError('Unregistered projection');
    if (projectAsThrows) throw new Error('projectAs-boom');
    return new cls(val);
  }},
  DynComUnsafe: {{
    registerIUnknownInterface() {{ return makeFakeInterface(); }},
    registerIInspectableInterface() {{ return makeFakeInterface(); }},
    borrowComPointer(addr, iid) {{
      if (borrowThrows) throw new Error('E_NOINTERFACE');
      return {{ addr, iid, released: false, release() {{ if (!this.released) {{ this.released = true; borrowedComReleased++; }} }} }};
    }},
  }},
  DynComRaw: {{
    pointerSize() {{ return 8; }},
    __validateGuid(g) {{
      if (!g || typeof g.guid !== 'string') throw new TypeError('Expected WinGuid');
      return g;
    }},
    __createTransferDispatch() {{ return {{ phase: 'preparing', entered: false, receipts: [] }}; }},
    __transferDispatchEntered(d) {{ return d.entered; }},
    __transferForDispatch(d, owner, slot, offset) {{
      if (d.phase !== 'preparing') throw new Error('dispatch not preparing');
      if (owner.released) throw new Error('owner already released');
      const addr = owner.address;
      slot.writePointer(offset, new FakePointer(addr));
      owner.released = true;
      d.receipts.push({{ owner, slot, offset, addr, consumed: false }});
    }},
    __rollbackTransfer(d, owner, slot, offset) {{
      if (d.entered) throw new Error('cannot rollback after dispatch entered');
      const receipt = d.receipts.find(r => !r.consumed && r.owner === owner && r.slot === slot && r.offset === offset);
      if (!receipt) throw new Error('no matching transfer receipt');
      receipt.consumed = true;
      slot.writePointer(offset, FakePointer.null());
      owner.released = false;
    }},
    __invokeAllTrackedTransfer(_method, _obj, args, dispatch) {{
      if (dispatch.phase !== 'preparing') throw new Error('single-use dispatch');
      if (invokePreDispatchThrows) {{
        dispatch.phase = 'aborted';
        throw new Error('pre-dispatch validation failure');
      }}
      dispatch.phase = 'entered';
      dispatch.entered = true;
      invokeCount++;
      for (const arg of args) {{
        if (arg && typeof arg === 'object' && typeof arg.ptr === 'bigint') {{
          const mem = memoryByAddr.get(arg.ptr);
          if (mem && !mem.released) {{
            const nextVal = slotWriteBackQueue && slotWriteBackQueue.length > 0 ? slotWriteBackQueue.shift() : slotWriteBackValue;
            mem.writePointer(0, new FakePointer(nextVal));
          }}
        }}
      }}
      if (invokeThrows) throw new Error('E_FAIL');
      return [nextDirectReturn];
    }},
  }},
  DynComRawCleanup: {{
    safeArrayDestroy() {{ safeArrayDestroyed++; }},
    coTaskMemFree(ptr) {{
      if (onCoTaskMemFree) onCoTaskMemFree(ptr);
      coTaskMemFreed++;
      viewEvents.push(`free:${{ptr.address.toString(16)}}`);
    }},
    sysFreeString() {{}},
    localFree() {{}},
    globalFree() {{}},
    closeHandle() {{}},
    destroyIcon() {{}},
    deleteObject() {{ if (deleteObjectThrows) throw new Error('DeleteObject-boom'); deleteObjectCount++; }},
    regCloseKey() {{}},
    deleteDC() {{}},
    destroyMenu() {{}},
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

let nativeReleases = 0;
const fakeNativeObj = {{ cast() {{ return fakeNativeObj; }}, release() {{ nativeReleases++; }} }};
const {{ IXmlReaderUnsafe }} = loadCompanion({reader_js});
const {{ ID2D1GdiInteropRenderTargetUnsafe }} = loadCompanion({gdi_js});
const {{ ID2D1HwndRenderTargetUnsafe }} = loadCompanion({hwnd_js});
const {{ ID3DBlobUnsafe }} = loadCompanion({blob_js});
const {{ ICOMAdminCatalogUnsafe }} = loadCompanion({catalog_js});
const {{ IExtractImageUnsafe }} = loadCompanion({extract_js});
const {{ IExtendPropertySheet2Unsafe }} = loadCompanion({prop_sheet_js});
const {{ IDWriteFontFaceUnsafe }} = loadCompanion({font_face_js});
const {{ IStillImageWUnsafe }} = loadCompanion({sti_js});
const {{ IDXGIObjectUnsafe }} = loadCompanion({dxgi_js});
const {{ IWICBitmapEncoderUnsafe }} = loadCompanion({encoder_js});

// 0. Verify ZERO legacy strategy classes on runtime exports and support.json.
for (const legacy of ['UnsafePointee', 'UnsafeCountedBuffer', 'UnsafeRawCall', 'UnsafePointerOutput', 'UnsafeHandleOutput', 'UnsafeInterfaceReplacement']) {{
  assert.equal(legacy in rt, false, `legacy class ${{legacy}} must not exist on runtime`);
}}
const supportDoc = JSON.parse({support_json});
const implementedPointerModes = new Set(['raw', 'borrowed', 'coTaskMem', 'bstr', 'localAlloc', 'globalAlloc', 'safeArray', 'com']);
const implementedHandleModes = new Set(['borrowed', 'raw', 'closeHandle', 'destroyIcon', 'deleteObject', 'regCloseKey', 'deleteDC', 'destroyMenu']);
for (const iface of supportDoc.interfaces) {{
  for (const method of iface.methods) {{
    for (const req of method.strategyRequirements) {{
      assert.notEqual(req.strategy, 'UnsafeRawCall');
      assert.notEqual(req.strategy, 'unmodeledManualContract');
      if (req.strategy === 'pointerOutput') {{
        for (const mode of req.allowedModes) assert.ok(implementedPointerModes.has(mode));
      }} else if (req.strategy === 'handleOutput') {{
        for (const mode of req.allowedModes) assert.ok(implementedHandleModes.has(mode));
      }}
    }}
  }}
}}

// 1. IXmlReaderUnsafe.getValue() (PCWSTR*): enforces allowedModes, plain object, prototype pollution, throwing getter, and optional pcwchValue = null.
const xmlReader = IXmlReaderUnsafe.from(fakeNativeObj);
const lenMem = FakeMemory.allocate(4, 4);
invokeCount = 0;
for (const bad of [
  undefined, null, 'borrowed', 42, [], new Map(), {{}},
  {{ ownership: 'coTaskMem' }},
  {{ ownership: 'localAlloc' }},
  {{ ownership: 'globalAlloc' }},
  {{ ownership: 'bstr' }},
  {{ ownership: 'safeArray' }},
  {{ ownership: 'com', iid: {{ guid: 'x' }} }},
  {{ ownership: 'unclassified' }},
  {{ ownership: 'borrowed', extra: 1 }},
]) {{
  assert.throws(() => xmlReader.getValue(lenMem, bad), TypeError);
  assert.equal(invokeCount, 0, 'invalid/disallowed options must fail before dispatch');
}}
// Prototype pollution must NOT satisfy missing `ownership`
Object.prototype.ownership = 'borrowed';
try {{
  assert.throws(() => xmlReader.getValue(lenMem, {{}}), TypeError);
  assert.equal(invokeCount, 0);
}} finally {{
  delete Object.prototype.ownership;
}}
// Throwing getter must abort before dispatch
const throwingOpts = {{ get ownership() {{ throw new Error('getter-boom'); }} }};
assert.throws(() => xmlReader.getValue(lenMem, throwingOpts), /getter-boom/);
assert.equal(invokeCount, 0);
// TOCTOU getter must be read only once
let getterReads = 0;
const toctouOpts = {{ get ownership() {{ getterReads++; return getterReads === 1 ? 'borrowed' : 'coTaskMem'; }} }};
slotWriteBackValue = 0x1111n;
assert.equal(xmlReader.getValue(null, toctouOpts).address, 0x1111n);
assert.equal(getterReads, 1);
assert.equal(xmlReader.getValue(lenMem, {{ ownership: 'raw' }}).address, 0x1111n);
assert.equal(invokeCount, 2);
lenMem.release();

// 2. ID2D1GdiInteropRenderTargetUnsafe.getDC() & ID2D1HwndRenderTargetUnsafe.getHwnd()
const gdiTarget = ID2D1GdiInteropRenderTargetUnsafe.from(fakeNativeObj);
invokeCount = 0;
for (const bad of [{{ cleanup: 'closeHandle' }}, {{ cleanup: 'deleteObject' }}, {{ cleanup: 'deleteDC' }}, {{ ownership: 'borrowed' }}]) {{
  assert.throws(() => gdiTarget.getDC(0, bad), TypeError);
  assert.equal(invokeCount, 0);
}}
slotWriteBackValue = 0x1212n;
assert.equal(gdiTarget.getDC(0, {{ cleanup: 'borrowed' }}).address, 0x1212n);
assert.equal(gdiTarget.getDC(0, {{ cleanup: 'raw' }}).address, 0x1212n);
assert.equal(invokeCount, 2);

const hwndTarget = ID2D1HwndRenderTargetUnsafe.from(fakeNativeObj);
invokeCount = 0;
const extraSlot = FakeMemory.allocate(8, 8);
for (const bad of [{{ cleanup: 'closeHandle' }}, {{ cleanup: 'borrowed', slot: extraSlot }}, {{ ownership: 'borrowed' }}]) {{
  assert.throws(() => hwndTarget.getHwnd(bad), TypeError);
  assert.equal(invokeCount, 0);
}}
nextDirectReturn = 0x1010n;
assert.equal(hwndTarget.getHwnd({{ cleanup: 'borrowed' }}).address, 0x1010n);
assert.equal(hwndTarget.getHwnd({{ cleanup: 'raw' }}).address, 0x1010n);
assert.equal(invokeCount, 2);

// 3. ID3DBlobUnsafe.getBufferPointer()
const blob = ID3DBlobUnsafe.from(fakeNativeObj);
invokeCount = 0;
for (const bad of [{{ ownership: 'coTaskMem' }}, {{ ownership: 'borrowed', slot: extraSlot }}, undefined]) {{
  assert.throws(() => blob.getBufferPointer(bad), TypeError);
  assert.equal(invokeCount, 0);
}}
nextDirectReturn = 0x2020n;
assert.equal(blob.getBufferPointer({{ ownership: 'borrowed' }}).address, 0x2020n);
assert.equal(invokeCount, 1);
extraSlot.release();

// 4. ICOMAdminCatalogUnsafe & IDWriteFontFaceUnsafe multi-output {{ outputs: {{ ... }} }}
const catalog = ICOMAdminCatalogUnsafe.from(fakeNativeObj);
const inputSa = FakeMemory.allocate(16, 8);
invokeCount = 0;
assert.throws(() => catalog.getMultipleComponentsInfo('app', inputSa, {{ outputs: {{ ppsaVarCLSIDs: {{ ownership: 'coTaskMem' }}, ppsaVarClassNames: {{ ownership: 'safeArray' }}, ppsaVarFileFlags: {{ ownership: 'safeArray' }}, ppsaVarComponentFlags: {{ ownership: 'safeArray' }} }} }}), TypeError);
assert.equal(invokeCount, 0);
slotWriteBackValue = 0x3030n;
const compRes = catalog.getMultipleComponentsInfo('app', inputSa, {{
  outputs: {{
    ppsaVarCLSIDs: {{ ownership: 'safeArray' }},
    ppsaVarClassNames: {{ ownership: 'borrowed' }},
    ppsaVarFileFlags: {{ ownership: 'raw' }},
    ppsaVarComponentFlags: {{ ownership: 'safeArray' }},
  }},
}});
assert.equal(invokeCount, 1);
assert.equal(compRes.ppsaVarClassNames.address, 0x3030n);
assert.equal(compRes.ppsaVarFileFlags.address, 0x3030n);
compRes.ppsaVarCLSIDs[Symbol.dispose]();
compRes.ppsaVarComponentFlags.dispose();
assert.equal(safeArrayDestroyed, 2);
inputSa.release();

const fontFace = IDWriteFontFaceUnsafe.from(fakeNativeObj);
const sizeMem = FakeMemory.allocate(4, 4);
const existsMem = FakeMemory.allocate(4, 4);
const tableRes = fontFace.tryGetFontTable(0, sizeMem, existsMem, {{
  outputs: {{ tableData: {{ ownership: 'borrowed' }}, tableContext: {{ ownership: 'raw' }} }},
}});
assert.equal(tableRes.tableData.address, 0x3030n);
assert.equal(tableRes.tableContext.address, 0x3030n);
sizeMem.release();
existsMem.release();

// 5. IDXGIObjectUnsafe.getParent with `as: FakeProjectedClass`
const dxgi = IDXGIObjectUnsafe.from(fakeNativeObj);
const riidMem = FakeMemory.allocate(16, 4);
slotWriteBackValue = 0x4545n;
const projected = dxgi.getParent(riidMem, {{ ownership: 'com', as: FakeProjectedClass }});
assert.ok(projected instanceof FakeProjectedClass);
assert.equal(projected._obj.addr, 0x4545n);
assert.throws(() => dxgi.getParent(riidMem, {{ ownership: 'com', as: class FakeUnregistered {{}} }}), TypeError);
riidMem.release();

// 6. IExtractImageUnsafe.extract() (HBITMAP*) -> returns UnsafeOwnedHandle (NO .view()!)
const extractImage = IExtractImageUnsafe.from(fakeNativeObj);
invokeCount = 0;
assert.throws(() => extractImage.extract({{ cleanup: 'closeHandle' }}), TypeError);
assert.equal(invokeCount, 0);
slotWriteBackValue = 0x4040n;
const bmpOwned = extractImage.extract({{ cleanup: 'deleteObject' }});
assert.ok(bmpOwned instanceof rt.UnsafeOwnedHandle);
assert.equal(bmpOwned instanceof rt.UnsafeOwnedPointer, false);
assert.equal('view' in bmpOwned, false, 'UnsafeOwnedHandle must not expose .view()');
assert.equal(bmpOwned.cleanup, 'deleteObject');
assert.equal(bmpOwned.value, 0x4040n);
assert.equal(bmpOwned.pointer.address, 0x4040n);
bmpOwned[Symbol.dispose]();
assert.equal(bmpOwned.released, true);
assert.throws(() => bmpOwned.value, /released/);
assert.equal(deleteObjectCount, 1);

// 7. IStillImageWUnsafe.getSTILaunchInformation() CountConst = 128 -> minByteSize = 256 bytes, align = 2
const sti = IStillImageWUnsafe.from(fakeNativeObj);
const tooSmallStr = FakeMemory.allocate(128, 2);
const okStrA = FakeMemory.allocate(256, 2);
const okStrB = FakeMemory.allocate(256, 2);
const evtCode = FakeMemory.allocate(4, 4);
invokeCount = 0;
assert.throws(() => sti.getSTILaunchInformation(tooSmallStr, evtCode, okStrB), RangeError);
assert.equal(invokeCount, 0, 'undersized CountConst buffer must fail before dispatch');
sti.getSTILaunchInformation(okStrA, evtCode, okStrB);
assert.equal(invokeCount, 1);
tooSmallStr.release();
okStrA.release();
okStrB.release();
evtCode.release();

// 8. IWICBitmapEncoderUnsafe.createNewFrame consumesOld in-place rollback on pre-dispatch failure
const encoder = IWICBitmapEncoderUnsafe.from(fakeNativeObj);
const frameSlot = FakeMemory.allocate(8, 8);
const propBagOwner = new FakeOwnedCom(new FakePointer(0x6060n));
invokePreDispatchThrows = true;
assert.throws(() => encoder.createNewFrame(frameSlot, {{ owner: propBagOwner, mode: 'consumesOld' }}), /pre-dispatch/);
assert.equal(propBagOwner.released, false, 'consumesOld owner must be rolled back IN PLACE on pre-dispatch failure');
invokePreDispatchThrows = false;
frameSlot.release();

// 9. Failure dirty output with one-shot take(), address, claimed, and NO .pointer exposure
invokeThrows = true;
slotWriteBackValue = 0x9999n;
let failureErr;
try {{
  gdiTarget.getDC(0, {{ cleanup: 'raw' }});
}} catch (err) {{
  failureErr = err;
}}
invokeThrows = false;
assert.ok(failureErr);
assert.equal(failureErr.unsafeOutputs.length, 1);
assert.equal(failureErr.unsafeOutputs[0].parameter, 'hdc');
assert.equal(failureErr.unsafeOutputs[0].mode, 'raw');
assert.equal(failureErr.unsafeOutputs[0].address, 0x9999n);
assert.equal(failureErr.unsafeOutputs[0].claimed, false);
assert.equal('pointer' in failureErr.unsafeOutputs[0], false, 'UnsafeFailureOutput must not expose .pointer');
const taken = failureErr.unsafeOutputs[0].take();
assert.equal(taken.address, 0x9999n);
assert.equal(failureErr.unsafeOutputs[0].claimed, true);
assert.equal(failureErr.unsafeOutputs[0].address, 0x9999n);
assert.throws(() => failureErr.unsafeOutputs[0].take(), /already been claimed/);

// 10. Symbol.dispose on *Unsafe companion class
const beforeDispose = nativeReleases;
xmlReader[Symbol.dispose]();
assert.equal(nativeReleases, beforeDispose + 1);

// 11. Multi-output 3-slot extraction failure attaches ALL 3 raw outputs with one-shot take()
for (let failAt = 0; failAt < 3; failAt++) {{
  const slots = [0, 1, 2].map(() => FakeMemory.allocate(8, 8));
  const d = fakeRawModule.DynComRaw.__createTransferDispatch();
  const contract = {{ allowedModes: ['raw', 'borrowed'] }};
  const recs = slots.map((slot, i) => rt.__preparePointerOutput({{ ownership: 'raw', slot }}, `out${{i}}`, contract));
  rt.__validateStrategySpans(recs);
  rt.__activateStrategies(recs, d);
  d.phase = 'entered';
  d.entered = true;
  rt.__markDispatchEntered(recs, d);
  for (let i = 0; i < 3; i++) {{
    slots[i].writePointer(0, i === failAt ? FakePointer.null() : new FakePointer(BigInt(0x100 + i)));
  }}
  const extracted = [];
  let finishErr;
  try {{
    for (const r of recs) extracted.push([r, rt.__finishStrategy(r)]);
  }} catch (err) {{
    const outs = [];
    for (let i = recs.length - 1; i >= 0; i--) {{ const o = rt.__failStrategy(recs[i], d); if (o) outs.push(o); }}
    for (let i = extracted.length - 1; i >= 0; i--) {{ const o = rt.__releaseExtracted(extracted[i]); if (o) outs.push(o); }}
    finishErr = rt.__attachUnsafeOutputs(err, outs);
  }}
  assert.ok(finishErr);
  assert.equal(finishErr.unsafeOutputs.length, 3, `failAt=${{failAt}} must report all 3 raw outputs`);
  for (const out of finishErr.unsafeOutputs) {{
    assert.equal('pointer' in out, false);
    assert.equal(out.claimed, false);
    const p = out.take();
    assert.equal(out.claimed, true);
    assert.equal(p.address, out.address);
    assert.throws(() => out.take(), /already been claimed/);
  }}
  for (const slot of slots) slot.release();
}}

// 12. Direct-return COM output where projectAs throws must release BOTH borrowed and transferred +1 refs (zero leak!)
{{
  const comBefore = comReleased;
  const borrowedBefore = borrowedComReleased;
  const d = fakeRawModule.DynComRaw.__createTransferDispatch();
  const directRec = rt.__prepareDirectPointerOutput(
    {{ ownership: 'com', as: FakeProjectedClass }},
    'directCom',
    {{ allowedModes: ['com', 'borrowed', 'raw'] }},
  );
  rt.__activateStrategies([directRec], d);
  projectAsThrows = true;
  try {{
    assert.throws(
      () => rt.__finishDirectOutput(directRec, new FakePointer(0x7070n)),
      /projectAs-boom/,
    );
  }} finally {{
    projectAsThrows = false;
  }}
  assert.equal(comReleased, comBefore + 1, 'callee-transferred +1 must be released when projectAs throws on direct return');
  assert.equal(borrowedComReleased, borrowedBefore + 1, 'borrowed +1 must be released when projectAs throws on direct return');
}}

// 13. Slot-based COM output (IDXGIObjectUnsafe.getParent) where projectAs throws must release BOTH borrowed and transferred +1 refs
{{
  const comBefore = comReleased;
  const borrowedBefore = borrowedComReleased;
  const riidMem2 = FakeMemory.allocate(16, 4);
  slotWriteBackValue = 0x7171n;
  projectAsThrows = true;
  try {{
    assert.throws(
      () => dxgi.getParent(riidMem2, {{ ownership: 'com', as: FakeProjectedClass }}),
      /projectAs-boom/,
    );
  }} finally {{
    projectAsThrows = false;
    riidMem2.release();
  }}
  assert.equal(comReleased, comBefore + 1, 'callee-transferred +1 must be released when projectAs throws on slot output');
  assert.equal(borrowedComReleased, borrowedBefore + 1, 'borrowed +1 must be released when projectAs throws on slot output');
}}

// 14. cleanup-failed dirty pointer recovery: failOutput attaches one-shot take() recovery entry on AggregateError and direct failStrategy
{{
  invokeThrows = true;
  deleteObjectThrows = true;
  slotWriteBackValue = 0x8888n;
  let aggErr;
  try {{
    extractImage.extract({{ cleanup: 'deleteObject' }});
  }} catch (err) {{
    aggErr = err;
  }} finally {{
    invokeThrows = false;
    deleteObjectThrows = false;
  }}
  assert.ok(aggErr instanceof AggregateError);
  assert.equal(aggErr.unsafeOutputs.length, 1);
  assert.equal(aggErr.unsafeOutputs[0].parameter, 'phBmpThumbnail');
  assert.equal(aggErr.unsafeOutputs[0].mode, 'deleteObject');
  assert.equal(aggErr.unsafeOutputs[0].address, 0x8888n);
  assert.equal(aggErr.unsafeOutputs[0].claimed, false);
  assert.equal('pointer' in aggErr.unsafeOutputs[0], false);
  const recovered = aggErr.unsafeOutputs[0].take();
  assert.equal(recovered.address, 0x8888n);
  assert.equal(aggErr.unsafeOutputs[0].claimed, true);
  // Sharing exact recovery entry with cause ensures one-shot claim cannot be bypassed via aggErr.cause.unsafeOutputs[0]
  assert.equal(aggErr.cause.unsafeOutputs[0].claimed, true);
  assert.throws(() => aggErr.cause.unsafeOutputs[0].take(), /already been claimed/);

  // Direct __failStrategy call without an external unsafeOutputs array also attaches unsafeOutputs to the thrown cleanup error
  const failSlot = FakeMemory.allocate(8, 8);
  const d = fakeRawModule.DynComRaw.__createTransferDispatch();
  const rec = rt.__prepareHandleOutput({{ cleanup: 'deleteObject', slot: failSlot }}, 'directCleanupFail', {{ allowedModes: ['deleteObject', 'raw'] }});
  rt.__activateStrategies([rec], d);
  d.phase = 'entered';
  d.entered = true;
  rt.__markDispatchEntered([rec], d);
  failSlot.writePointer(0, new FakePointer(0x8989n));
  deleteObjectThrows = true;
  let directCleanupErr;
  try {{
    rt.__failStrategy(rec, d);
  }} catch (err) {{
    directCleanupErr = err;
  }} finally {{
    deleteObjectThrows = false;
    failSlot.release();
  }}
  assert.ok(directCleanupErr);
  assert.equal(directCleanupErr.unsafeOutputs.length, 1);
  assert.equal(directCleanupErr.unsafeOutputs[0].address, 0x8989n);
  assert.equal(directCleanupErr.unsafeOutputs[0].take().address, 0x8989n);
}}

// 15. UnsafeOwnedPointer.view() invalidation on release() + GC anchor survival while view is live
(async () => {{
  // 15a. Multiple views invalidated BEFORE native cleanup; already-released view skipped; throwing view.release() aborts native free
  {{
    const slot = FakeMemory.allocate(8, 8);
    const d = fakeRawModule.DynComRaw.__createTransferDispatch();
    const rec = rt.__preparePointerOutput({{ ownership: 'coTaskMem', slot }}, 'ownedBuf', {{ allowedModes: ['coTaskMem'] }});
    rt.__activateStrategies([rec], d);
    d.phase = 'entered';
    d.entered = true;
    rt.__markDispatchEntered([rec], d);
    slot.writePointer(0, new FakePointer(0xaaaa1n));
    const owned = rt.__finishStrategy(rec);
    slot.release();

    const v1 = owned.view(16, 4);
    const v2 = owned.view(32, 8);
    const v3 = owned.view(8, 4);
    v3.release(); // already released early
    viewEvents.length = 0;

    // If a live view fails to release, native cleanup must NOT run (fail closed)
    viewReleaseThrows = true;
    try {{
      assert.throws(() => owned.release(), /view-release-boom/);
    }} finally {{
      viewReleaseThrows = false;
    }}
    assert.equal(owned.released, false);
    assert.equal(viewEvents.length, 0);

    // Normal release invalidates remaining live views BEFORE freeing native allocation
    owned.release();
    assert.equal(owned.released, true);
    assert.equal(v1.released, true);
    assert.equal(v2.released, true);
    assert.throws(() => v1.readBytes(0, 4), /released/);
    assert.throws(() => v2.readBytes(0, 4), /released/);
    assert.deepEqual(viewEvents, ['release-view:aaaa1', 'release-view:aaaa1', 'free:aaaa1']);
  }}

  // 15b. GC anchor: retaining ONLY the returned view keeps UnsafeOwnedPointer alive so finalizer cannot UAF native memory
  if (typeof global.gc === 'function') {{
    const freedBefore = coTaskMemFreed;
    let heldView = (() => {{
      const slot = FakeMemory.allocate(8, 8);
      const d = fakeRawModule.DynComRaw.__createTransferDispatch();
      const rec = rt.__preparePointerOutput({{ ownership: 'coTaskMem', slot }}, 'gcOwnedBuf', {{ allowedModes: ['coTaskMem'] }});
      rt.__activateStrategies([rec], d);
      d.phase = 'entered';
      d.entered = true;
      rt.__markDispatchEntered([rec], d);
      slot.writePointer(0, new FakePointer(0xbbbb2n));
      const tempOwned = rt.__finishStrategy(rec);
      slot.release();
      return tempOwned.view(64, 8);
    }})();

    for (let i = 0; i < 4; i++) {{
      global.gc();
      await new Promise((resolve) => setTimeout(resolve, 10));
    }}
    assert.equal(coTaskMemFreed, freedBefore, 'finalizer must NOT free native memory while a view is still reachable');
    assert.equal(heldView.released, false);
    assert.equal(heldView.readBytes(0, 4).length, 4);

    // Dropping the last view lets GC collect both the view and its anchored UnsafeOwnedPointer
    heldView = null;
    for (let i = 0; i < 10 && coTaskMemFreed === freedBefore; i++) {{
      global.gc();
      await new Promise((resolve) => setTimeout(resolve, 15));
    }}
    assert.equal(coTaskMemFreed, freedBefore + 1, 'finalizer must run once both UnsafeOwnedPointer and its views become unreachable');

    // 15c. Derived pointer ONLY (const ptr = owned.view(...).pointer(0)): when temporary view & owned collect, finalizer invalidates ptr BEFORE freeing native memory
    const freedBeforeDerived = coTaskMemFreed;
    const derivedOnlyPtr = (() => {{
      const slot = FakeMemory.allocate(8, 8);
      const d = fakeRawModule.DynComRaw.__createTransferDispatch();
      const rec = rt.__preparePointerOutput({{ ownership: 'coTaskMem', slot }}, 'derivedGcBuf', {{ allowedModes: ['coTaskMem'] }});
      rt.__activateStrategies([rec], d);
      d.phase = 'entered';
      d.entered = true;
      rt.__markDispatchEntered([rec], d);
      slot.writePointer(0, new FakePointer(0xcccc3n));
      const tempOwned = rt.__finishStrategy(rec);
      slot.release();
      return tempOwned.view(64, 8).pointer(0);
    }})();
    assert.ok(derivedOnlyPtr.address > 0n);
    for (let i = 0; i < 12 && coTaskMemFreed === freedBeforeDerived; i++) {{
      global.gc();
      await new Promise((resolve) => setTimeout(resolve, 15));
    }}
    assert.equal(coTaskMemFreed, freedBeforeDerived + 1, 'finalizer must run when only derived pointer survives');
    assert.throws(() => derivedOnlyPtr.address, /released/, 'derived pointer must fail closed after finalizer invalidates shared allocation');
    assert.throws(() => derivedOnlyPtr.toValue(), /released/);
  }}

  // 15d. state.closing guard blocks re-entrant view()/pointer/release() during cleanup and resets cleanly if cleanup throws
  {{
    const slot = FakeMemory.allocate(8, 8);
    const d = fakeRawModule.DynComRaw.__createTransferDispatch();
    const rec = rt.__preparePointerOutput({{ ownership: 'coTaskMem', slot }}, 'closingBuf', {{ allowedModes: ['coTaskMem'] }});
    rt.__activateStrategies([rec], d);
    d.phase = 'entered';
    d.entered = true;
    rt.__markDispatchEntered([rec], d);
    slot.writePointer(0, new FakePointer(0xdddd4n));
    const closingOwned = rt.__finishStrategy(rec);
    slot.release();

    let sawReentryChecks = false;
    onCoTaskMemFree = () => {{
      assert.throws(() => closingOwned.view(16, 4), /released/);
      assert.throws(() => closingOwned.pointer, /released/);
      assert.throws(() => closingOwned.release(), /already in progress/);
      sawReentryChecks = true;
      throw new Error('transient-free-boom');
    }};
    try {{
      assert.throws(() => closingOwned.release(), /transient-free-boom/);
    }} finally {{
      onCoTaskMemFree = null;
    }}
    assert.equal(sawReentryChecks, true);
    assert.equal(closingOwned.released, false);
    // Retry succeeds after state.closing resets in finally
    closingOwned.release();
    assert.equal(closingOwned.released, true);
  }}

  // 16. Multi-output __releaseExtracted failure: output #1 extracted (UnsafeOwnedHandle), output #2 throws, rolling back output #1 throws -> recovery entry attached on AggregateError + primary cause, finalizer disarmed
  {{
    const propSheet = IExtendPropertySheet2Unsafe.from(fakeNativeObj);
    const hPalMem = FakeMemory.allocate(8, 8);
    const deleteBefore = deleteObjectCount;
    // IExtendPropertySheet2::GetWatermarks(lpIDataObject, lphWatermark, lphHeader, lphPalette, bStretch):
    // In JS, bStretch is an input/out? Wait: output slots are lphWatermark (1st), lphHeader (2nd), lphPalette (3rd).
    slotWriteBackQueue = [0x1111n, 0n, 0x3333n];
    deleteObjectThrows = true;
    let multiErr;
    try {{
      propSheet.getWatermarks(fakeNativeObj, hPalMem, {{
        outputs: {{
          lphWatermark: {{ cleanup: 'deleteObject' }},
          lphHeader: {{ cleanup: 'deleteObject' }},
          lphPalette: {{ cleanup: 'raw' }},
        }},
      }});
    }} catch (err) {{
      multiErr = err;
    }} finally {{
      slotWriteBackQueue = null;
      deleteObjectThrows = false;
      hPalMem.release();
    }}
    assert.ok(multiErr instanceof AggregateError);
    assert.equal(multiErr.unsafeOutputs.length, 2, 'must include both unextracted raw output and failed extracted cleanup output');
    const wmRecovery = multiErr.unsafeOutputs.find((o) => o.parameter === 'lphWatermark');
    const palRecovery = multiErr.unsafeOutputs.find((o) => o.parameter === 'lphPalette');
    assert.ok(wmRecovery);
    assert.ok(palRecovery);
    assert.equal(wmRecovery.mode, 'deleteObject');
    assert.equal(wmRecovery.address, 0x1111n);
    assert.equal(wmRecovery.claimed, false);
    assert.equal('pointer' in wmRecovery, false);
    assert.equal(wmRecovery.take().address, 0x1111n);
    assert.equal(wmRecovery.claimed, true);
    assert.throws(() => wmRecovery.take(), /already been claimed/);
    // Primary error shares the exact one-shot recovery entry
    const causeWm = multiErr.cause.unsafeOutputs.find((o) => o.parameter === 'lphWatermark');
    assert.equal(causeWm.claimed, true);
    assert.equal(palRecovery.mode, 'raw');
    assert.equal(palRecovery.address, 0x3333n);
    assert.equal(palRecovery.take().address, 0x3333n);

    // Finalizer must be disarmed so GC does not double-free lphWatermark after recovery handoff
    if (typeof global.gc === 'function') {{
      for (let i = 0; i < 4; i++) {{
        global.gc();
        await new Promise((resolve) => setTimeout(resolve, 10));
      }}
      assert.equal(deleteObjectCount, deleteBefore, 'disarmed finalizer must not double-free recovered extracted resource');
    }}
  }}
}})().catch((err) => {{
  console.error(err);
  process.exitCode = 1;
}});
"#,
        runtime_js = serde_json::to_string(&runtime_js).unwrap(),
        support_json = serde_json::to_string(&support_json).unwrap(),
        reader_js = serde_json::to_string(&reader_js).unwrap(),
        gdi_js = serde_json::to_string(&gdi_js).unwrap(),
        blob_js = serde_json::to_string(&blob_js).unwrap(),
        hwnd_js = serde_json::to_string(&hwnd_js).unwrap(),
        catalog_js = serde_json::to_string(&catalog_js).unwrap(),
        extract_js = serde_json::to_string(&extract_js).unwrap(),
        prop_sheet_js = serde_json::to_string(&prop_sheet_js).unwrap(),
        font_face_js = serde_json::to_string(&font_face_js).unwrap(),
        sti_js = serde_json::to_string(&sti_js).unwrap(),
        dxgi_js = serde_json::to_string(&dxgi_js).unwrap(),
        encoder_js = serde_json::to_string(&encoder_js).unwrap(),
    );
    let mut child = Command::new("node")
        .arg("--expose-gc")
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
