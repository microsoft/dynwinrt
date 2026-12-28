// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fs;
use std::process::Command;

use crate::support;

#[test]
fn generated_com_sink_dts_passes_tsc_no_emit() {
    let Some(winmd) = support::resolve_win32_winmd() else {
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");
    let tmp = support::TempDir::new("com-sink-tsc");
    let status = Command::new(exe)
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Win32.UI.Shell",
            "--class-name",
            "FileOpenDialog,IFileDialogEvents,TaskbarList,ShellLink",
            "--output",
        ])
        .arg(tmp.path())
        .status()
        .expect("spawn COM sink codegen");
    assert!(status.success(), "COM sink codegen failed: {status:?}");
    let status = Command::new(exe)
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            concat!(
                "Windows.Win32.System.Ole.IDropTarget,Windows.Win32.Graphics.Imaging.IWICBitmapFrameEncode,Windows.Win32.Media.DirectShow.IMediaSeeking,",
                "Windows.Win32.Graphics.Direct2D.ID2D1SvgStrokeDashArray,Windows.Win32.Graphics.Imaging.IWICPalette,",
                "Windows.Win32.System.Wmi.IEnumWbemClassObject,Windows.Win32.Devices.Tapi.IEnumAddress,",
                "Windows.Win32.Graphics.Imaging.IWICMetadataWriter,Windows.Win32.System.Com.StructuredStorage.IPropertyBag"
            ),
            "--output",
        ])
        .arg(tmp.path())
        .status()
        .expect("spawn COM sink and InOut codegen");
    assert!(status.success(), "COM codegen failed: {status:?}");

    let com_dir = tmp.path().join("com");
    fs::write(
        com_dir.join("sink-usage.ts"),
        r#"import { FileOpenDialog } from "./windows/win32/ui/shell/FileOpenDialog.js";
import { ShellLink } from "./windows/win32/ui/shell/ShellLink.js";
import { TaskbarList } from "./windows/win32/ui/shell/TaskbarList.js";
import {
          DROPEFFECT,
          FDE_OVERWRITE_RESPONSE,
          FDE_SHAREVIOLATION_RESPONSE,
          IFileDialogEvents,
          IMediaSeeking,
          IWICBitmapFrameEncode,
          ID2D1SvgStrokeDashArray, D2D1_SVG_LENGTH, IWICPalette,
          IEnumWbemClassObject, IWbemClassObject, IEnumAddress, ITAddress, IWICMetadataWriter, IPropertyBag,
          MODIFIERKEYS_FLAGS,
} from "./index.js";
import type { IFileDialogEventsImplementation } from "./windows/win32/ui/shell/IFileDialogEvents.js";
import {
  createPOINTL,
  IDropTarget,
  type IDropTargetImplementation,
  type POINTL,
} from "./windows/win32/system/ole/IDropTarget.js";

declare const frame: IWICBitmapFrameEncode;
declare const dashes: ID2D1SvgStrokeDashArray;
declare const palette: IWICPalette;
declare const rows: IEnumWbemClassObject;
declare const addresses: IEnumAddress;
const lengths: D2D1_SVG_LENGTH[] = dashes.getDashesAtSlot9(3, 0);
const floats: number[] = dashes.getDashesAtSlot10(3, 0);
const colors: number[] = palette.getColors(4);
const batch: [number, IWbemClassObject[]] = rows.next(-1, 2);
const row = batch[1][0];
const [caption, cim, flavor] = row.get("Caption", 0);
row.put("Caption", 0, null, 0);
row.getNames(null, 0, null).release();
const next = row.next(0);
if (next[0] === 0) next[2].release();
else {
  // @ts-expect-error exhaustion has no name or variant
  next[2].release();
}
const different: number = row.inheritsFrom("Base");
declare const writer: IWICMetadataWriter;
const [schema, id, value] = writer.getValueByIndex(0);
writer.setValue(null, id, writer.getValue(schema, id));
// @ts-expect-error WIC requires PROPVARIANT, not VARIANT
writer.setValue(null, id, caption);
declare const bag: IPropertyBag;
bag.write("Caption", bag.read("Caption", null));
// @ts-expect-error property identifiers are required
writer.getValue(null, null);
// @ts-expect-error native-type Read does not accept caller-owned replacement storage
bag.read("Caption", caption, null);
const items: ITAddress[] = addresses.next(2);
const skipped: number = addresses.skip(1);
// @ts-expect-error WMI requires both timeout and count
rows.next(1);
// @ts-expect-error capacity is not external storage
palette.getColors(new Uint32Array(2));
// @ts-expect-error the POD overload does not return scalar dashes
const wrong: number[] = dashes.getDashesAtSlot9(3, 0);
declare const seeking: IMediaSeeking;
const format: typeof IWICBitmapFrameEncode.IID = frame.setPixelFormat("6fddc324-4e03-4bfe-b185-3d77768dc90f");
frame.setPixelFormat(format);
const supported: number = seeking.isFormatSupported(format.toString());
const active: number = seeking.isUsingTimeFormat(format.toString());
const capabilities: [number, number] = seeking.checkCapabilities(1);
// @ts-expect-error a required mutable GUID pointer cannot be null
frame.setPixelFormat(null);
const positions: [number, bigint | null, bigint | null] = seeking.setPositions(null, 0, undefined, 0);
seeking.setPositions(0n, 1, positions[2], 0);
// @ts-expect-error nullable positions do not remove arguments
seeking.setPositions(null, 0, 0);
// @ts-expect-error a skipped position is returned as null
const current: bigint = seeking.setPositions(null, 0, 42n, 1)[1];

new TaskbarList().release();
new TaskbarList(4).release();
// @ts-expect-error CLSCTX must be numeric
new TaskbarList("LocalServer");
const shellLink = new ShellLink();
shellLink.setPath("C:\\Windows\\notepad.exe");
shellLink.release();

const dialog = new FileOpenDialog();
const eventHandlers: IFileDialogEventsImplementation = {
  onFileOk(fileDialog) {
    fileDialog.isNull();
    return 0;
  },
  onFolderChanging() {},
  onFolderChange() {},
  onSelectionChange() {},
  onShareViolation(fileDialog, item) {
    fileDialog.isNull();
    item.isNull();
    return FDE_SHAREVIOLATION_RESPONSE.FDESVR_REFUSE;
  },
  onTypeChange() {},
  onOverwrite() {
    return FDE_OVERWRITE_RESPONSE.FDEOR_DEFAULT;
  },
};
const events = IFileDialogEvents.implement(eventHandlers);
const cookie = dialog.advise(events.nativeValue);
dialog.unadvise(cookie);
events.release();
dialog.release();

const dropHandlers: IDropTargetImplementation = {
  dragEnter(dataObject, keyState, point, effect) {
    dataObject.isNull();
    const values: [MODIFIERKEYS_FLAGS, POINTL, DROPEFFECT] = [keyState, point, effect];
    return values[2];
  },
  dragOver(keyState, point, effect) {
    const values: [MODIFIERKEYS_FLAGS, POINTL, DROPEFFECT] = [keyState, point, effect];
    return values[2];
  },
  dragLeave() {},
  drop(dataObject, keyState, point, effect) {
    dataObject.isNull();
    const values: [MODIFIERKEYS_FLAGS, POINTL, DROPEFFECT] = [keyState, point, effect];
    return values[2];
  },
};
const dropTarget = IDropTarget.implement(dropHandlers);
declare const point: ReturnType<typeof createPOINTL>;
const effect = dropTarget.dragOver(
  MODIFIERKEYS_FLAGS.MK_CONTROL,
  point,
  DROPEFFECT.DROPEFFECT_COPY,
);
effect satisfies DROPEFFECT;
dropTarget.release();
const composed = IDropTarget.implement(
  dropHandlers,
  IFileDialogEvents.implementation(eventHandlers),
);
const composedEvents = composed.as(IFileDialogEvents);
composedEvents.release();
composed.release();

// @ts-expect-error Implementation handler return values remain strictly typed.
IDropTarget.implementation({ ...dropHandlers, dragOver: () => "invalid" });
// @ts-expect-error Raw numbers do not satisfy COM interface implementation contracts.
IFileDialogEvents.implement(42);
"#,
    )
    .expect("write COM sink usage");
    support::write_com_runtime_stub(tmp.path());
    support::run_strict_tsc(&tsc, tmp.path());

    // Also verify ESNext.Disposable (`using`) compatibility on generated COM interfaces & coclasses.
    fs::write(
        com_dir.join("disposable-usage.ts"),
        r#"import { FileOpenDialog } from "./windows/win32/ui/shell/FileOpenDialog.js";
import { ShellLink } from "./windows/win32/ui/shell/ShellLink.js";
import { IDropTarget } from "./windows/win32/system/ole/IDropTarget.js";

declare const dropTarget: IDropTarget;
const disposableIface: Disposable = dropTarget;
const disposableCoclass: Disposable = new FileOpenDialog();
const disposableShellLink: Disposable = new ShellLink();
disposableIface[Symbol.dispose]();
disposableCoclass[Symbol.dispose]();
disposableShellLink[Symbol.dispose]();
"#,
    )
    .expect("write COM disposable usage");
    let disposable_tsconfig = tmp.path().join("tsconfig.disposable.json");
    fs::write(
        &disposable_tsconfig,
        serde_json::to_vec_pretty(&serde_json::json!({
            "compilerOptions": {
                "target": "ES2022",
                "lib": ["ES2022", "ESNext.Disposable"],
                "module": "Node16",
                "moduleResolution": "Node16",
                "strict": true,
                "noEmit": true,
                "skipLibCheck": false,
                "types": []
            },
            "include": ["**/*.d.ts", "**/*.ts"],
            "exclude": ["node_modules"]
        }))
        .unwrap(),
    )
    .expect("write disposable tsconfig");
    let output = support::tsc_command(&tsc)
        .args(["--noEmit", "-p"])
        .arg(&disposable_tsconfig)
        .current_dir(tmp.path())
        .output()
        .expect("spawn tsc with ESNext.Disposable");
    assert!(
        output.status.success(),
        "tsc --noEmit --strict with ESNext.Disposable failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
