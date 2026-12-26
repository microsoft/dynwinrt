// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { watchDiagnostics } from "../runtime_diagnostics.cjs";
import { DynComDispatch, DynComVariant, enterComApartment } from "../../../../bindings/js/dist/com.js";
import { DynCom } from "../../../../bindings/js/dist/com-abi.js";
import { IDispatch } from "../../e2e_generated/com/automation/com/windows/win32/system/com/IDispatch.js";

const DICTIONARY = "ee09b103-97e0-11cf-978f-00a02463e06f";
const DOCUMENT = "88d96a05-f192-11d4-a65f-0040963251e5";

function activate(clsid) {
  const raw = DynCom.coCreateInstance(clsid, IDispatch.IID);
  try {
    if (clsid === DICTIONARY) return new DynComDispatch(raw);
    using doc = IDispatch._fromNative(raw);
    return new DynComDispatch(doc);
  } finally {
    raw.release();
  }
}

function child(value) {
  using variant = value;
  const obj = variant.toInterface();
  try {
    return new DynComDispatch(obj);
  } finally {
    obj.release();
  }
}

using diagnostics = watchDiagnostics("com", { includeComValues: true });
using apartment = enterComApartment(1);
using dict = activate(DICTIONARY);
assert.equal(dict.getDispId("Item"), 0);
dict.call("Add", "key", "first")?.release();
using exists = dict.call("Exists", "key");
assert.equal(exists.toBool(), true);
using count = dict.get("Count");
assert.equal(count.toNumber(), 1);
using first = dict.get("Item", "key");
assert.equal(first.toStringValue(), "first");
dict.put("Item", "second", "key");
using second = dict.get("Item", "key");
assert.equal(second.toStringValue(), "second");
using keys = dict.call("Keys");
using array = keys.toSafeArray();
const values = array.toVariants();
try {
  assert.deepEqual(values.map(v => v.toStringValue()), ["key"]);
} finally {
  for (const v of values) v.release();
}
for (const [make, read] of [
  [() => DynComVariant.missing(), "toError"],
  [() => DynComVariant.date(-2.75), "toDate"],
  [() => DynComVariant.currency(-9007199254740993n), "toCurrency"],
  [() => DynComVariant.decimal(28, true, 42, 1n), "toDecimal"],
]) {
  using input = make();
  dict.put("Item", input, "key");
  using copy = dict.get("Item", "key");
  assert.equal(copy.vt, input.vt);
  assert.deepEqual(copy[read](), input[read]());
}

using xml = activate(DOCUMENT);
xml.put("async", false);
using loaded = xml.call("loadXML", "<root id='1'>hello</root>");
assert.equal(loaded.toBool(), true);
using element = child(xml.get("documentElement"));
using text = element.get("text");
assert.equal(text.toStringValue(), "hello");
dict.putRef("Item", element, "key");
using stored = child(dict.get("Item", "key"));
using storedText = stored.get("text");
assert.equal(storedText.toStringValue(), "hello");
dict.call("Remove", "key")?.release();
using empty = dict.get("Count");
assert.equal(empty.toNumber(), 0);
console.log("automation-scripting ok");
