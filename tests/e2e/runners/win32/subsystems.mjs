// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { watchDiagnostics } from "../runtime_diagnostics.cjs";
import { createRequire } from "node:module";
import { isMissingMediaFoundation } from "../../../../bindings/js/__test__/helpers/optional-media-foundation.mjs";

const require = createRequire(import.meta.url);
const native = require("../../../../bindings/js/dist/index.js");
const originalRuntime = native.DynWin32;
const originalBind = native.win32Bind;
const initializers = new Set([
  "initializeWinsock",
  "initializeGdiPlus",
  "initializeMediaFoundation",
  "initializeMapiUtilities",
]);
let importing = true;

// Native static methods are immutable. Forward through a guarded class before
// the JS facades capture them; forbidden import-time calls fail, never fake success.
class ImportGuard {}
for (const name of Object.getOwnPropertyNames(originalRuntime)) {
  if (["name", "length", "prototype"].includes(name)) continue;
  const method = Object.getOwnPropertyDescriptor(originalRuntime, name).value;
  if (typeof method !== "function") continue;
  Object.defineProperty(ImportGuard, name, {
    value: (...args) => {
      if (initializers.has(name)) {
        assert(!importing, `Namespace import must not call ${name}`);
      }
      return Reflect.apply(method, originalRuntime, args);
    },
  });
}
native.DynWin32 = ImportGuard;
native.win32Bind = (...args) => {
  assert(!importing, "Namespace import must not bind Win32 exports");
  return Reflect.apply(originalBind, native, args);
};
let namespaces;
try {
  namespaces = await Promise.all([
    import("../../e2e_generated/win32/win32/windows/win32/networking/win-sock/Apis.js"),
    import("../../e2e_generated/win32/win32/windows/win32/graphics/gdi-plus/Apis.js"),
    import("../../e2e_generated/win32/win32/windows/win32/media/media-foundation/Apis.js"),
    import("../../../../bindings/js/dist/winrt.js"),
    import("../../../../bindings/js/dist/com.js"),
  ]);
} finally {
  importing = false;
  native.DynWin32 = originalRuntime;
  native.win32Bind = originalBind;
}
const [
  { initializeWinsock, wsaGetLastError, wsaSetLastError },
  {
    gdipAddPathLine,
    gdipCreateBitmapFromScan0,
    gdipCreateFontFamilyFromName,
    gdipCreateMatrix,
    gdipCreatePath,
    gdipCreatePen1,
    gdipCreateSolidFill,
    gdipDeleteBrush,
    gdipDeletePath,
    gdipGetImageDecodersSize,
    gdipGetImageHeight,
    gdipGetImageWidth,
    gdipGetPointCount,
    gdipGetSolidFillColor,
    gdipIsMatrixIdentity,
    initializeGdiPlus,
  },
  { initializeMediaFoundation, mfGetTimerPeriodicity },
  winrt,
  com,
] = namespaces;
assert.equal(typeof winrt.WinGuid.parse, "function");
assert.equal(typeof com.initializeCom, "function");
console.log(
  "PASS namespace and WinRT/COM imports without Win32 binding or subsystem startup",
);

using diagnostics = watchDiagnostics("win32");
const winsock = initializeWinsock();
assert.equal(winsock.subsystem, "winsock");
wsaSetLastError(winsock, 12345);
assert.equal(wsaGetLastError().result, 12345);
winsock.close();
assert.throws(() => wsaSetLastError(winsock, 0), /context is closed/);

const gdiplus = initializeGdiPlus();
assert.equal(gdiplus.subsystem, "gdiplus");
const decoders = gdipGetImageDecodersSize(gdiplus);
assert.equal(decoders.status, 0);
assert(decoders.numDecoders > 0);
assert(decoders.size > 0);

// Live GDI+ opaque marker-struct pointer handles: Matrix, Path, SolidFill, Bitmap + Graphics
const matrixCall = gdipCreateMatrix(gdiplus);
assert.equal(matrixCall.status, 0);
assert(matrixCall.matrix);
{
  using matrix = matrixCall.matrix;
  const isIdentity = gdipIsMatrixIdentity(gdiplus, matrix, false);
  assert.equal(isIdentity.status, 0);
  assert.equal(isIdentity.value, true);
}
assert.equal(matrixCall.matrix.closed, true);

const pathCall = gdipCreatePath(gdiplus, 0);
assert.equal(pathCall.status, 0);
assert(pathCall.path);
assert.equal(gdipAddPathLine(gdiplus, pathCall.path, 0, 0, 10, 20).status, 0);
const points = gdipGetPointCount(gdiplus, pathCall.path, 0);
assert.equal(points.status, 0);
assert.equal(points.count, 2);
assert.equal(gdipDeletePath(gdiplus, pathCall.path).status, 0);
assert.equal(pathCall.path.closed, true);

const fillCall = gdipCreateSolidFill(gdiplus, 0xff112233);
assert.equal(fillCall.status, 0);
assert(fillCall.brush);
const fillColor = gdipGetSolidFillColor(gdiplus, fillCall.brush, 0);
assert.equal(fillColor.status, 0);
assert.equal(fillColor.color, 0xff112233);
assert.equal(gdipDeleteBrush(gdiplus, fillCall.brush).status, 0);
assert.equal(fillCall.brush.closed, true);

const gdi = namespaces[1];
const { bitmap } = gdipCreateBitmapFromScan0(gdiplus, 32, 32, 128, 0x0026200a);
const { bitmap: src } = gdipCreateBitmapFromScan0(gdiplus, 4, 4, 16, 0x0026200a);
const { pen } = gdipCreatePen1(gdiplus, 0xff0000ff, 1, 2);
assert(bitmap && src && pen);
const ok = (result) => assert.equal(result.status, 0);
for (let y = 0; y < 4; y++) {
  for (let x = 0; x < 4; x++) {
    ok(gdi.gdipBitmapSetPixel(gdiplus, src, x, y, 0xff00ff00));
  }
}
const { graphics: g } = gdi.gdipGetImageGraphicsContext(gdiplus, bitmap);
assert(g);
assert.throws(() => bitmap.close(), /dependent resources/);
assert.throws(() => gdi.gdipDisposeImage(gdiplus, bitmap), /dependent resources/);
assert.equal(bitmap.closed, false);
assert.equal(gdipGetImageWidth(gdiplus, bitmap, 0).width, 32);
ok(gdi.gdipSetCompositingMode(gdiplus, g, 0));
ok(gdi.gdipSetCompositingQuality(gdiplus, g, 0));
ok(gdi.gdipSetSmoothingMode(gdiplus, g, 3));
ok(gdi.gdipSetPixelOffsetMode(gdiplus, g, 3));
ok(gdi.gdipSetInterpolationMode(gdiplus, g, 5));
ok(gdi.gdipGraphicsClear(gdiplus, g, 0xffff0000));
for (const suffix of ["", "I"]) {
  const x = suffix ? 16 : 2;
  ok(gdi[`gdipDrawLine${suffix}`](gdiplus, g, pen, x, 2, x + 10, 2));
  ok(gdi[`gdipDrawRectangle${suffix}`](gdiplus, g, pen, x, 5, 10, 4));
  ok(gdi[`gdipDrawEllipse${suffix}`](gdiplus, g, pen, x, 11, 4, 4));
  ok(gdi[`gdipDrawArc${suffix}`](gdiplus, g, pen, x + 6, 11, 4, 4, 0, 180));
  ok(gdi[`gdipDrawBezier${suffix}`](gdiplus, g, pen, x, 18, x, 20, x + 4, 20, x + 4, 18));
  ok(gdi[`gdipDrawPie${suffix}`](gdiplus, g, pen, x + 6, 18, 4, 4, 0, 90));
  ok(gdi[`gdipDrawImage${suffix}`](gdiplus, g, src, x, 25));
  ok(gdi[`gdipDrawImageRect${suffix}`](gdiplus, g, src, x + 5, 25, 4, 4));
  ok(gdi[`gdipDrawImagePointRect${suffix}`](gdiplus, g, src, x + 10, 25, 0, 0, 4, 4, 2));
}
src.close();
pen.close();
ok(gdi.gdipDeleteGraphics(gdiplus, g));
assert(g.closed);
for (const [x, y, expected] of [
  [31, 31, 0xffff0000],
  [21, 2, 0xff0000ff],
  [7, 5, 0xff0000ff],
  [3, 26, 0xff00ff00],
  [22, 26, 0xff00ff00],
  [27, 26, 0xff00ff00],
]) {
  const pixel = gdi.gdipBitmapGetPixel(gdiplus, bitmap, x, y, 0);
  ok(pixel);
  assert.equal(pixel.color, expected, `pixel (${x}, ${y})`);
}
bitmap.close();
assert.throws(() => gdi.gdipGetImageGraphicsContext(gdiplus, bitmap), /closed/i);
console.log("PASS offscreen drawing, exact ARGB pixels and parent retention");

// Subsystem retention check: close gdiplus context while self-contained Bitmap,
// Pen, and FontFamily handles are still live, then verify they close cleanly
// (GdiplusShutdown waits for all owned GDI+ resources!).
const bitmapCall = gdipCreateBitmapFromScan0(gdiplus, 16, 8, 64, 0x0026200a);
assert.equal(bitmapCall.status, 0);
assert(bitmapCall.bitmap);
assert.equal(gdipGetImageWidth(gdiplus, bitmapCall.bitmap, 0).width, 16);
assert.equal(gdipGetImageHeight(gdiplus, bitmapCall.bitmap, 0).height, 8);
const penCall = gdipCreatePen1(gdiplus, 0xff336699, 2.0, 2);
assert.equal(penCall.status, 0);
assert(penCall.pen);
const fontFamilyCall = gdipCreateFontFamilyFromName(gdiplus, "Segoe UI");
assert.equal(fontFamilyCall.status, 0);
assert(fontFamilyCall.fontFamily);

const retained = gdi.gdipGetImageGraphicsContext(gdiplus, bitmapCall.bitmap).graphics;
assert(retained);
gdiplus.close();
assert.throws(() => gdipGetImageDecodersSize(gdiplus), /context is closed/);
assert.throws(() => bitmapCall.bitmap.close(), /dependent resources/);
retained.close();
fontFamilyCall.fontFamily.close();
assert.equal(fontFamilyCall.fontFamily.closed, true);
penCall.pen.close();
assert.equal(penCall.pen.closed, true);
bitmapCall.bitmap.close();
assert.equal(bitmapCall.bitmap.closed, true);
console.log("PASS live GDI+ opaque handles, subclass inputs, and subsystem retention");

let mediaFoundation;
try {
  mediaFoundation = initializeMediaFoundation();
} catch (error) {
  if (!isMissingMediaFoundation(error)) throw error;
  console.log(
    `SKIP optional Media Foundation calls; initialization reported: ${error.message}`,
  );
}
if (mediaFoundation) {
  try {
    assert.equal(mediaFoundation.subsystem, "mediaFoundation");
    const timer = mfGetTimerPeriodicity(mediaFoundation);
    assert.equal(timer.status, 0);
    assert(timer.periodicity > 0);
  } finally {
    mediaFoundation.close();
  }
  assert.throws(
    () => mfGetTimerPeriodicity(mediaFoundation),
    /context is closed/,
  );
}

console.log("PASS");
