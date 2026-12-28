// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { watchDiagnostics } from "../runtime_diagnostics.cjs";
import {
  DynComPropVariant,
  DynComSafeArray,
  DynComVariant,
  WinGuid,
  enterComApartment,
} from "../../../../bindings/js/dist/com.js";
import { DynComUnsafe } from "../../../../bindings/js/dist/com-unsafe.js";
import { IWbemContext } from "../../e2e_generated/com/automation/com/windows/win32/system/wmi/IWbemContext.js";

using diagnostics = watchDiagnostics("com");
using apartment = enterComApartment(1);

// In-memory WbemContext: no WMI service connection or provider required.
const raw = DynComUnsafe.coCreateInstance(
  "674b6698-ee92-11d0-ad71-00c04fd8fdff",
  IWbemContext.IID,
);
const context = IWbemContext._fromNative(raw);
raw.release();
try {
  for (const [input, extract, expected] of [
    [DynComVariant.date(-2.75), "toDate", -2.75],
    [DynComVariant.currency(-9007199254740993n), "toCurrency", -9007199254740993n],
    [DynComVariant.decimal(28, true, 42, 1n), "toDecimal", { scale: 28, sign: true, hi32: 42, lo64: 1n }],
    [DynComVariant.error(-1), "toError", -1],
    [DynComVariant.missing(), "toError", -2147352572],
  ]) {
    const vt = input.vt;
    try {
      context.setValue("sample", 0, input);
    } finally {
      input.release();
    }
    context.beginEnumeration(0);
    try {
      const [name, output] = context.next(0);
      try {
        assert.equal(name, "sample");
        assert.equal(output.vt, vt);
        assert.deepEqual(output[extract](), expected);
      } finally {
        output.release();
      }
    } finally {
      context.endEnumeration();
    }
  }
} finally {
  context.release();
}

const variant = DynComVariant.bstr("embedded\0automation");
const array = DynComSafeArray.variant(
  [DynComVariant.i32(7), variant],
  [{ lowerBound: -1, length: 2 }],
);
const property = DynComPropVariant.guid(
  WinGuid.parse("00000000-0000-0000-c000-000000000046"),
);

try {
  assert.equal(variant.kind, "bstr");
  assert.equal(variant.toStringValue(), "embedded\0automation");
  assert.equal(array.elementType, "variant");
  assert.deepEqual(array.bounds, [{ lowerBound: -1, length: 2 }]);
  const values = array.toVariants();
  try {
    assert.equal(values[0].toNumber(), 7);
    assert.equal(values[1].toStringValue(), "embedded\0automation");
  } finally {
    for (const value of values) value.release();
  }
  assert.equal(property.kind, "guid");
} finally {
  property.release();
  array.release();
  variant.release();
}

console.log("automation-values ok");
