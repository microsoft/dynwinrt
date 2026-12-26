// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { watchDiagnostics } from "../runtime_diagnostics.cjs";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { readFileSync, rmSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { readBitmapBgra, selectBitmap } from "../../../../bindings/js/dist/win32.js";
import * as gdi from "../../e2e_generated/win32/win32/windows/win32/graphics/gdi/Apis.js";
import * as plus from "../../e2e_generated/win32/win32/windows/win32/graphics/gdi-plus/Apis.js";

using diagnostics = watchDiagnostics("win32");
const SRCCOPY = 0x00cc0020;
// {557CF406-1A04-11D3-9A73-0000F81EF32E} in native GUID layout.
const pngEncoder = Buffer.from("06f47c55041ad3119a730000f81ef32e", "hex");

function ok(call) {
  assert.equal(call.status, 0);
  return call;
}

function roundTrip(ctx, image, colors) {
  const path = fileURLToPath(new URL(`../../e2e_generated/${randomUUID()}.png`, import.meta.url));
  try {
    ok(plus.gdipSaveImageToFile(ctx, image, path, pngEncoder));
    assert.equal(readFileSync(path).subarray(0, 8).toString("hex"), "89504e470d0a1a0a");
    const loaded = ok(plus.gdipLoadImageFromFile(ctx, path)).image;
    assert.ok(loaded);
    try {
      assert.equal(ok(plus.gdipGetImageWidth(ctx, loaded, 0)).width, 2);
      assert.equal(ok(plus.gdipGetImageHeight(ctx, loaded, 0)).height, 2);
      colors.forEach((color, i) => {
        const pixel = ok(plus.gdipBitmapGetPixel(ctx, loaded, i % 2, i >> 1, 0));
        assert.ok(pixel.color === color, `PNG pixel ${i} changed`);
      });
    } finally {
      loaded.close();
    }
  } finally {
    rmSync(path, { force: true });
  }
}

function run(screen) {
  const resources = [];
  function own(resource) {
    assert.ok(resource);
    resources.push(resource);
    return resource;
  }
  try {
    const ctx = own(plus.initializeGdiPlus());
    const dc = own(gdi.createCompatibleDC(screen));
    const src = own(gdi.createCompatibleDC(screen));
    const bitmap = own(gdi.createCompatibleBitmap(screen, 2, 2));
    const source = own(gdi.createCompatibleBitmap(screen, 2, 2));
    const region = own(gdi.createRectRgn(0, 0, 2, 2));
    assert.throws(() => selectBitmap(screen, bitmap));
    assert.throws(() => selectBitmap(dc, region), /OBJ_BITMAP/);
    assert.throws(() => plus.gdipCreateBitmapFromHBITMAP(ctx, region), /OBJ_BITMAP/);
    const level = gdi.saveDC(dc);
    assert.ok(level > 0);
    const selection = selectBitmap(dc, bitmap);
    try {
      assert.equal(selection.restored, false);
      for (const operation of [
        () => gdi.saveDC(dc), () => gdi.restoreDC(dc, level),
        () => dc.close(), () => bitmap.close(),
        () => gdi.deleteDC(dc), () => gdi.deleteObject(bitmap),
        () => selectBitmap(src, bitmap), () => selectBitmap(dc, source),
        () => readBitmapBgra(screen, bitmap),
        () => plus.gdipCreateBitmapFromHBITMAP(ctx, bitmap),
      ]) assert.throws(operation, /in use/i);
      const selectedSource = selectBitmap(src, source);
      try {
        // COLORREF: red/green above blue/white, distinguishing row and channel order.
        [0xff, 0xff00, 0xff0000, 0xffffff].forEach((color, i) => {
          assert.ok(gdi.setPixelV(src, i % 2, i >> 1, color));
        });
        assert.ok(gdi.bitBlt(dc, 0, 0, 2, 2, src, 0, 0, SRCCOPY).result);
      } finally {
        selectedSource.close();
      }
    } finally {
      selection.restore();
    }
    selection.close();
    assert.equal(selection.restored, true);
    assert.equal(gdi.restoreDC(dc, level), true);
    assert.throws(() => plus.gdipCreateBitmapFromHBITMAP(ctx, bitmap), /never selected/i);
    const drawn = readBitmapBgra(dc, bitmap);
    assert.deepEqual([drawn.width, drawn.height, drawn.stride], [2, 2, 8]);
    assert.deepEqual(drawn.pixels, Buffer.from("0000ff0000ff0000ff000000ffffff00", "hex"));

    const capture = selectBitmap(dc, bitmap);
    let desktop;
    try {
      desktop = gdi.bitBlt(dc, 0, 0, 2, 2, screen, 0, 0, SRCCOPY);
    } finally {
      capture.restore();
    }
    if (!desktop.result) {
      assert.equal(desktop.lastError, 6);
      const probe = fileURLToPath(new URL("../probe-desktop.ps1", import.meta.url));
      execFileSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-File", probe], { timeout: 30000 });
      console.log("SKIP desktop capture: native BitBlt also returned ERROR_INVALID_HANDLE; exporting offscreen pixels");
    }
    const { pixels, width, height, stride } = desktop.result ? readBitmapBgra(screen, bitmap) : drawn;
    assert.deepEqual([width, height, stride, pixels.length], [2, 2, 8, 16]);
    const colors = [0, 4, 8, 12].map(offset => 0xff000000 + pixels.readUIntLE(offset, 3));
    // FromHBITMAP requires a never-selected bitmap. Copy the capture into a fresh 32-bit DDB.
    const fresh = own(gdi.createBitmap(2, 2, 1, 32));
    assert.equal(gdi.setBitmapBits(fresh, pixels), pixels.length);
    const image = ok(plus.gdipCreateBitmapFromHBITMAP(ctx, fresh)).bitmap;
    assert.ok(image);
    try {
      assert.throws(() => fresh.close(), /dependent resources/);
      assert.throws(() => gdi.deleteObject(fresh), /dependent resources/);
      assert.throws(() => selectBitmap(dc, fresh), /in use/);
      assert.equal(fresh.closed, false);
      roundTrip(ctx, image, colors);
    } finally {
      image.close();
    }
    fresh.close();
    assert.equal(fresh.closed, true);

    const canvas = own(ok(plus.gdipCreateBitmapFromScan0(ctx, 2, 2, 8, 0x0026200a)).bitmap);
    const graphics = ok(plus.gdipGetImageGraphicsContext(ctx, canvas)).graphics;
    assert.ok(graphics);
    try {
      ok(plus.gdipGraphicsClear(ctx, graphics, 0xff123456));
    } finally {
      graphics.close();
    }
    roundTrip(ctx, canvas, Array(4).fill(0xff123456));
  } finally {
    for (const resource of resources.reverse()) resource.close();
  }
}

const screen = gdi.getDC(null);
assert.ok(screen);
try {
  run(screen);
} finally {
  assert.ok(gdi.releaseDC(null, screen));
}
console.log("PASS scoped GDI selection, top-down BGRA and PNG round trips");
