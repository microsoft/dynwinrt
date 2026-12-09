// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/**
 * E2E test runner for TypeScript generated bindings.
 *
 * Reads e2e_specs.json, imports generated TypeScript modules,
 * and executes checks against real WinRT APIs.
 *
 * Usage:
 *   npx tsx tests/e2e/runners/ts_runner.ts --specs tests/e2e/e2e_specs.json --generated tests/e2e/e2e_generated/ts --runtime bindings/js/dist/winrt.js [--output results.json]
 */

import { strict as assert } from "node:assert";
import { spawn } from "node:child_process";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { fileURLToPath } from "node:url";
import * as vm from "node:vm";

interface Instantiate {
  kind: "activate" | "static_factory" | "constructor" | "none";
  method?: string;
  args?: any[];
}

interface ArgsFactory {
  class: string;
  method: string;
  args?: any[];
}

interface Check {
  kind: string;
  member: string;
  langs?: string[];
  args?: any[];
  args_factory?: ArgsFactory;
  expected?: any;
  contains?: string;
  min?: number;
  max?: number;
  struct_class?: string;
  struct_args?: Record<string, any>;
  element_type?: string;
  values?: any[];
}

interface Spec {
  namespace: string;
  class: string;
  id?: string;
  langs?: string[];
  skip_reason?: string;
  instantiate: Instantiate;
  checks: Check[];
}

interface SpecFile {
  specs: Spec[];
}

interface CheckResult {
  kind: string;
  member: string;
  pass: boolean;
  error: string | null;
}

interface SpecResult {
  id: string;
  namespace: string;
  class: string;
  language: string;
  checks: CheckResult[];
  pass: boolean;
  error: string | null;
}

const require = createRequire(import.meta.url);
const generatedRoots = new Map<string, any>();

function generatedRoot(generatedDir: string): any {
  let root = generatedRoots.get(generatedDir);
  if (!root) {
    root = require(path.resolve(generatedDir, "index.js"));
    generatedRoots.set(generatedDir, root);
  }
  return root;
}

function toSnakeCase(name: string): string {
  return name
    .replace(/([A-Z])/g, "_$1")
    .replace(/^_/, "")
    .toLowerCase();
}

function toCamelCase(name: string): string {
  return name.replace(/_([a-z])/g, (_, c) => c.toUpperCase());
}

function toPascalCase(name: string): string {
  const camel = toCamelCase(name);
  return camel.charAt(0).toUpperCase() + camel.slice(1);
}

export function instantiateClass(
  className: string,
  instantiate: Instantiate,
  cls: any,
): any {
  const instKind = instantiate.kind;

  if (instKind === "activate") {
    // Generated code provides create() or createDefault() for default constructors
    if (typeof cls.create === "function") {
      return cls.create();
    }
    if (typeof cls.createDefault === "function") {
      return cls.createDefault();
    }
    throw new Error(
      `${className} has no create() or createDefault() method for activate`,
    );
  }

  if (instKind === "static_factory") {
    const methodName = toCamelCase(instantiate.method!);
    const args = instantiate.args || [];
    if (
      className === "NotificationData" &&
      args[0] != null &&
      !Array.isArray(args[0]) &&
      typeof args[0] === "object"
    ) {
      const obj = cls.createDefault();
      for (const [key, value] of Object.entries(args[0])) {
        obj.values.set(key, value);
      }
      if (args[1] !== undefined) obj.sequenceNumber = args[1];
      return obj;
    }

    const overloadName = methodName.split("With")[0];
    const factory = cls[methodName] ?? cls[overloadName];
    if (typeof factory !== "function") {
      throw new Error(`${className} has no static factory ${methodName}`);
    }
    return factory.call(cls, ...args);
  }

  if (instKind === "constructor") {
    return new cls(...(instantiate.args || []));
  }

  if (instKind === "none") {
    return null;
  }

  throw new Error(`Unknown instantiate kind: ${String(instKind)}`);
}

async function runSpec(
  spec: Spec,
  generatedDir: string,
  runtime: any,
  runtimePath: string,
): Promise<SpecResult> {
  const specId = spec.id || `${spec.namespace}.${spec.class}`;
  const result: SpecResult = {
    id: specId,
    namespace: spec.namespace,
    class: spec.class,
    language: "ts",
    checks: [],
    pass: true,
    error: null,
  };

  try {
    const modulePath = path.resolve(generatedDir, "index.js");
    const mod = generatedRoot(generatedDir);
    const cls = mod[spec.class];
    if (!cls && !(spec.instantiate.kind === "none" && mod[`pack${spec.class}`])) {
      throw new Error(`Class ${spec.class} not found in ${modulePath}`);
    }

    const obj = instantiateClass(spec.class, spec.instantiate, cls);

    // Run checks
    for (const check of spec.checks) {
      if (!(check.langs || ["py", "ts"]).includes("ts")) continue;
      const cr = await runCheck(
        check,
        cls,
        spec.class,
        obj,
        generatedDir,
        runtime,
        runtimePath,
      );
      result.checks.push(cr);
      if (!cr.pass) result.pass = false;
    }
  } catch (e: any) {
    result.pass = false;
    result.error = e.message || String(e);
  }

  return result;
}

async function importClass(
  generatedDir: string,
  className: string,
): Promise<any> {
  const root = generatedRoot(generatedDir);
  const cls = root[className] ?? root[toPascalCase(className)];
  if (cls) return cls;
  throw new Error(`Class ${className} not found in generated root`);
}

async function runIssueRegression(
  name: string,
  generatedDir: string,
  runtimePath: string,
): Promise<{
  code: number | null;
  stdout: string;
  stderr: string;
  timedOut: boolean;
}> {
  const childPath = fileURLToPath(
    new URL(
      name === "async_progress_promise" || name === "async_progress_cancel_error"
        ? "./ts_progress_promise_child.mjs"
        : "./ts_issue_regression_child.mjs",
      import.meta.url,
    ),
  );
  const child = spawn(
    process.execPath,
    [childPath, name, generatedDir, runtimePath],
    {
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
    },
  );
  let stdout = "";
  let stderr = "";
  let timedOut = false;
  child.stdout.setEncoding("utf8");
  child.stderr.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    stdout += chunk;
  });
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });

  const timeout = setTimeout(() => {
    timedOut = true;
    child.kill();
  }, 30_000);

  return new Promise((resolve, reject) => {
    child.once("error", (error) => {
      clearTimeout(timeout);
      reject(error);
    });
    child.once("close", (code) => {
      clearTimeout(timeout);
      resolve({ code, stdout, stderr, timedOut });
    });
  });
}

async function runCheck(
  check: Check,
  cls: any,
  clsName: string,
  obj: any,
  generatedDir: string,
  runtime: any,
  runtimePath: string,
): Promise<CheckResult> {
  const kind = check.kind;
  const member = check.member ? toCamelCase(check.member) : "";
  const cr: CheckResult = { kind, member, pass: false, error: null };

  try {
    if (kind === "property_equals") {
      const actual = obj[member];
      if (actual !== check.expected) {
        cr.error = `expected ${JSON.stringify(check.expected)}, got ${JSON.stringify(actual)}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "ibuffer_copied_roundtrip") {
      const empty = cls.fromBuffer(Buffer.alloc(0));
      if (
        empty.capacity !== 0 ||
        empty.length !== 0 ||
        !empty.toBuffer().equals(Buffer.alloc(0))
      ) {
        cr.error = "empty IBuffer copy round-trip failed";
        return cr;
      }

      const mutable = Uint8Array.from([0, 1, 2, 0, 255, 128]);
      const buffer = cls.fromBuffer(mutable);
      mutable.fill(9);
      const copied = buffer.toBuffer();
      if (buffer.capacity !== 6 || buffer.length !== 6) {
        cr.error = `expected Length/Capacity 6, got ${buffer.length}/${buffer.capacity}`;
        return cr;
      }
      buffer._obj.release();
      if (!copied.equals(Buffer.from([0, 1, 2, 0, 255, 128]))) {
        cr.error = `copied bytes changed after owner release: ${copied.toString("hex")}`;
        return cr;
      }

      // Scoped zero-copy withByteView on Buffer and IBuffer.
      assert.equal(empty.withByteView((view: Uint8Array) => view.byteLength), 0);
      const mod = generatedRoot(generatedDir);
      const scoped = cls.fromBuffer(Uint8Array.from([10, 20, 30, 40]));
      let leakedView: Uint8Array | undefined;
      try {
        const sum = scoped.withByteView((view: Uint8Array) => {
          leakedView = view;
          view[1] = 77;
          return view[0] + view[1] + view[2] + view[3];
        });
        assert.equal(sum, 157);
        assert.equal(leakedView!.buffer.detached, true);
        assert.deepEqual([...scoped.toBuffer()], [10, 77, 30, 40]);

        const ibuf = mod.projectAs(scoped, mod.IBuffer);
        try {
          let leakedIbuf: Uint8Array | undefined;
          const first = ibuf.withByteView((view: Uint8Array) => {
            leakedIbuf = view;
            return view[0];
          });
          assert.equal(first, 10);
          assert.equal(leakedIbuf!.buffer.detached, true);
        } finally {
          mod.releaseProjected(ibuf);
        }

        // C06: Direct Uint8Array / subarray / Node Buffer / cross-realm Uint8Array -> IBuffer
        const CryptoBuf = mod.CryptographicBuffer;
        const backing = new Uint8Array([0x00, 0xde, 0xad, 0xbe, 0xef, 0xff]);
        assert.equal(
          CryptoBuf.encodeToHexString(backing.subarray(1, 5)),
          "deadbeef",
        );
        assert.equal(
          CryptoBuf.encodeToHexString(Buffer.from([0xaa, 0xbb, 0xcc]).subarray(1, 3)),
          "bbcc",
        );
        const crossRealm = vm.runInNewContext("new Uint8Array([0xca, 0xfe])");
        assert.equal(CryptoBuf.encodeToHexString(crossRealm), "cafe");
        assert.equal(
          CryptoBuf.compare(new Uint8Array([1, 2, 3]), Buffer.from([1, 2, 3])),
          true,
        );
        const mbOver = cls.createMemoryBufferOverIBuffer(new Uint8Array([7, 8, 9]));
        try {
          assert.deepEqual(
            mbOver.withByteView((v: Uint8Array) => [...v]),
            [7, 8, 9],
          );
          mbOver[Symbol.dispose]();
        } finally {
          mod.releaseProjected(mbOver);
        }
      } finally {
        mod.releaseProjected(scoped);
      }
      empty._obj.release();
      cr.pass = true;
    } else if (kind === "memory_buffer_memoryview") {
      const mod = generatedRoot(generatedDir);
      const mb = new cls(16);
      const ref = mb.createReference();
      const imb = mod.IMemoryBuffer.from(mb);
      try {
        let leakedMb: Uint8Array | undefined;
        const total = mb.withByteView((view: Uint8Array) => {
          leakedMb = view;
          assert.equal(view.byteLength, 16);
          view.set([10, 20, 30, 40], 0);
          assert.throws(() => mb.close(), /active|in use|memory buffer/i);
          assert.throws(() => mb[Symbol.dispose](), /active|in use|memory buffer/i);
          assert.throws(() => imb.close(), /active|in use|memory buffer/i);
          return view[0] + view[1] + view[2] + view[3];
        });
        assert.equal(total, 100);
        assert.equal((leakedMb!.buffer as ArrayBuffer).detached, true);

        let leakedRef: Uint8Array | undefined;
        const readBack = ref.withByteView((view: Uint8Array) => {
          leakedRef = view;
          assert.deepEqual([...view.subarray(0, 4)], [10, 20, 30, 40]);
          view[4] = 99;
          assert.throws(() => ref.close(), /active|in use|memory buffer/i);
          assert.throws(() => ref[Symbol.dispose](), /active|in use|memory buffer/i);
          assert.throws(() => mb.close(), /active|in use|memory buffer/i);
          assert.throws(() => mb[Symbol.dispose](), /active|in use|memory buffer/i);
          return view[4];
        });
        assert.equal(readBack, 99);
        assert.equal((leakedRef!.buffer as ArrayBuffer).detached, true);
        assert.equal(imb.withByteView((v: Uint8Array) => v[4]), 99);

        ref[Symbol.dispose]();
        mb[Symbol.dispose]();
      } finally {
        mod.releaseProjected(imb);
        mod.releaseProjected(ref);
        mod.releaseProjected(mb);
      }
      cr.pass = true;
    } else if (kind === "standalone_struct_roundtrip") {
      const mod = generatedRoot(generatedDir);
      const packedV3 = mod.packVector3({ x: 1.5, y: -2.25, z: 3.75 });
      const v3Val = packedV3.toValue();
      try {
        assert.deepEqual(mod.unpackVector3(v3Val), { x: 1.5, y: -2.25, z: 3.75 });
      } finally {
        v3Val.release();
        packedV3.release();
      }
      const packedPlane = mod.packPlane({ normal: { x: 0, y: 1, z: 0 }, d: 4.5 });
      const planeVal = packedPlane.toValue();
      try {
        assert.deepEqual(mod.unpackPlane(planeVal), {
          normal: { x: 0, y: 1, z: 0 },
          d: 4.5,
        });
      } finally {
        planeVal.release();
        packedPlane.release();
      }
      cr.pass = true;
    } else if (kind === "property_exists") {
      const _ = obj[member]; // should not throw
      cr.pass = true;
    } else if (kind === "method_equals") {
      const method = obj[member].bind(obj);
      let args: any[] = [];
      if (check.args) {
        args = check.args;
      } else if (check.args_factory) {
        const af = check.args_factory!;
        const afCls =
          af.class === clsName
            ? cls
            : await importClass(generatedDir, af.class);
        const afMethod = toCamelCase(af.method);
        const afArgs = af.args || [];
        args = [afCls[afMethod](...afArgs)];
      }
      const actual = method(...args);
      if (actual !== check.expected) {
        cr.error = `expected ${JSON.stringify(check.expected)}, got ${JSON.stringify(actual)}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "method_result_contains") {
      const method = obj[member].bind(obj);
      const args = check.args || [];
      const resultObj = method(...args);
      let actual: string;
      if (resultObj && resultObj.absoluteUri !== undefined) {
        actual = resultObj.absoluteUri;
      } else if (resultObj && typeof resultObj.toString === "function") {
        actual = resultObj.toString();
      } else {
        actual = String(resultObj);
      }
      if (!actual.includes(check.contains!)) {
        cr.error = `"${check.contains}" not in "${actual}"`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "static_equals") {
      const method = cls[member].bind(cls);
      const args = check.args || [];
      const actual = method(...args);
      if (actual !== check.expected) {
        cr.error = `expected ${JSON.stringify(check.expected)}, got ${JSON.stringify(actual)}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "static_not_null") {
      const method = cls[member].bind(cls);
      const args = check.args || [];
      const actual = method(...args);
      if (actual == null) {
        cr.error = "returned null";
      } else {
        cr.pass = true;
      }
    } else if (kind === "property_in_range") {
      const actual = obj[member];
      const val =
        typeof actual === "object" && actual !== null && "value" in actual
          ? actual.value
          : actual;
      const min = check.min ?? -Infinity;
      const max = check.max ?? Infinity;
      if (val < min || val > max) {
        cr.error = `value ${val} not in [${min}, ${max}]`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "interface_cast") {
      const ifaceClsName = (check as any).interface_class as string;
      const methodName = toCamelCase((check as any).method as string);

      const mod = generatedRoot(generatedDir);
      const ifaceCls = await importClass(generatedDir, ifaceClsName);
      const casted = ifaceCls.from(obj._obj);
      const resultVal = casted[methodName];
      const actual = String(
        typeof resultVal === "function" ? resultVal.call(casted) : resultVal,
      );

      // Also verify projectAs() on standalone interfaces with ProjectedLifetimeScope.
      const scope = mod.createProjectedLifetimeScope();
      try {
        const projected = mod.projectAs(obj, ifaceCls);
        const projectedVal = projected[methodName];
        const projectedActual = String(
          typeof projectedVal === "function"
            ? projectedVal.call(projected)
            : projectedVal,
        );
        assert.equal(projectedActual, actual);
        assert.equal(scope.disposed, false);
      } finally {
        scope.dispose();
      }
      assert.equal(scope.disposed, true);
      mod.releaseProjected(casted);

      if (
        (check as any).contains &&
        !actual.includes((check as any).contains)
      ) {
        cr.error = `"${(check as any).contains}" not in "${actual}"`;
      } else if (
        check.expected !== undefined &&
        actual !== String(check.expected)
      ) {
        cr.error = `expected ${JSON.stringify(check.expected)}, got ${JSON.stringify(actual)}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "property_set_equals") {
      const setValue = (check as any).set_value;
      obj[member] = setValue;
      const actual = obj[member];
      if (actual !== check.expected) {
        cr.error = `expected ${JSON.stringify(check.expected)}, got ${JSON.stringify(actual)}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "method_then_property_equals") {
      let target = obj;
      const interfaceClass = (check as any).interface_class as
        | string
        | undefined;
      if (interfaceClass) {
        const iface = await importClass(generatedDir, interfaceClass);
        target = iface.from(obj._obj);
      }
      target[member](...((check as any).args || []));
      let actual = obj;
      for (const segment of (check as any).property_path || []) {
        actual = actual[toCamelCase(segment)];
      }
      if (actual !== check.expected) {
        cr.error = `expected ${JSON.stringify(check.expected)}, got ${JSON.stringify(actual)}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "vector_view_access") {
      const vec = obj[member];
      const minSize = (check as any).min_size ?? 1;
      const size = vec.size;
      if (size < minSize) {
        cr.error = `vector size ${size} < ${minSize}`;
      } else {
        const first = vec.getAt(0);
        if (first == null) {
          cr.error = "getAt(0) returned null";
        } else {
          cr.pass = true;
        }
      }
    } else if (kind === "vector_index_of") {
      const vec = obj[member];
      let searchValue = (check as any).search_value;
      const expectedIndex = (check as any).expected_index;
      // If search_value is null, use getAt(0) as the search value (tests "found" path)
      if (searchValue === null) {
        searchValue = vec.getAt(0);
      }
      const result = vec.indexOf(searchValue);
      if (result !== expectedIndex) {
        cr.error = `indexOf returned ${result}, expected ${expectedIndex}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "vector_get_many") {
      const vec = obj[member];
      const capacity = Math.min((check as any).capacity ?? 4, vec.size);
      const atEnd = (check as any).at_end ?? false;
      const items = vec.getMany(atEnd ? vec.size : 0, capacity);
      if (atEnd && items.length !== 0) {
        cr.error = `getMany at Size returned ${items.length} items`;
      } else if (!atEnd && items.length === 0) {
        cr.error = "getMany returned no items";
      } else if (!atEnd && items[0] !== vec.getAt(0)) {
        cr.error = `first item ${JSON.stringify(items[0])} does not match getAt(0)`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "ireference_roundtrip") {
      const value = (check as any).value;
      obj[member] = value;
      if (obj[member] !== value) {
        cr.error = `native IReference roundtrip returned ${obj[member]}, expected ${value}`;
        return cr;
      }

      obj[member] = null;
      if (obj[member] !== null) {
        cr.error = "setting nullable value to null did not clear it";
        return cr;
      }

      const propertyValueMod = generatedRoot(generatedDir);
      const referenceModule = (check as any).reference_class;
      const referenceMod = generatedRoot(generatedDir);
      const factory =
        propertyValueMod.PropertyValue[
          (check as any).factory.replace(/_([a-z])/g, (_: string, c: string) =>
            c.toUpperCase(),
          )
        ];
      const boxed = factory((check as any).compatibility_value);
      const referenceClass = referenceMod[(check as any).reference_class];
      obj[member] = referenceClass.from(boxed);
      if (obj[member] !== (check as any).compatibility_value) {
        cr.error = `wrapper IReference roundtrip returned ${obj[member]}, expected ${(check as any).compatibility_value}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "sequence_protocol") {
      const sequence = member === "self" ? obj : obj[member];
      const expectedSize = (check as any).expected_size;
      const values = sequence.toArray();
      if (sequence.length !== expectedSize || values.length !== expectedSize) {
        cr.error = `expected sequence size ${expectedSize}, got length=${sequence.length}, array=${values.length}`;
      } else if (
        expectedSize > 0 &&
        sequence.at(-1) !== values[values.length - 1]
      ) {
        cr.error = "negative sequence indexing returned a different value";
      } else {
        cr.pass = true;
      }
    } else if (kind === "mapping_protocol") {
      const mapping = obj[member];
      const expectedSize = (check as any).expected_size;
      if (mapping.length !== expectedSize) {
        cr.error = `expected mapping size ${expectedSize}, got ${mapping.length}`;
        return cr;
      }
      const setKey = (check as any).set_key;
      if (setKey !== undefined) {
        const setValue = (check as any).set_value;
        if (mapping.set(setKey, setValue) !== mapping) {
          cr.error = "mapping set() did not return this for chaining";
          return cr;
        }
        if (!mapping.has(setKey) || mapping.get(setKey) !== setValue) {
          cr.error = "mapping set/get/has did not round-trip";
          return cr;
        }
        const entries = [...mapping];
        const mapEntries = [...mapping.entries()];
        const keys = [...mapping.keys()];
        const vals = [...mapping.values()];
        const forEachEntries: Array<[any, any]> = [];
        mapping.forEach((v: any, k: any, m: any) => {
          if (m !== mapping) throw new Error("mapping forEach passed wrong map");
          forEachEntries.push([k, v]);
        });
        if (
          !entries.some(([k, v]) => k === setKey && v === setValue) ||
          entries.length !== mapEntries.length ||
          !keys.includes(setKey) ||
          !vals.includes(setValue) ||
          forEachEntries.length !== entries.length
        ) {
          cr.error = "mapping iteration protocol (entries/keys/values/forEach) failed";
          return cr;
        }
        const view = mapping.getView();
        if (
          !view.has(setKey) ||
          view.get(setKey) !== setValue ||
          ![...view].some(([k, v]) => k === setKey && v === setValue)
        ) {
          cr.error = "mapping view did not preserve or iterate the new entry";
          return cr;
        }
        if (mapping.delete("__dynwinrt_missing_key__") !== false) {
          cr.error = "mapping delete(missing) must return false";
          return cr;
        }
        if (mapping.delete(setKey) !== true) {
          cr.error = "mapping delete(existing) must return true";
          return cr;
        }
        if (mapping.delete(setKey) !== false) {
          cr.error = "mapping delete(already-removed) must return false";
          return cr;
        }
        if (mapping.has(setKey) || mapping.get(setKey) !== undefined) {
          cr.error = "mapping delete did not remove the entry";
          return cr;
        }
      }
      if (clsName === "NotificationData") {
        const mod = generatedRoot(generatedDir);
        const fromMap1 = new cls(new Map([["k1", "v1"], ["k2", "v2"]]));
        const fromMap2 = new cls(new Map([["step", "ok"]]), 9);
        const mapFromJs = mod.IMap_String_String.create(
          new Map([["a", "1"], ["b", "2"]]),
        );
        const mapFromArr = mod.IMap_String_String.create(["x"], ["9"]);
        try {
          assert.equal(fromMap1.values.get("k1"), "v1");
          assert.equal(fromMap1.values.get("k2"), "v2");
          assert.equal(fromMap2.values.get("step"), "ok");
          assert.equal(fromMap2.sequenceNumber, 9);
          assert.equal(mapFromJs.size, 2);
          assert.equal(mapFromJs.get("a"), "1");
          assert.equal(mapFromArr.get("x"), "9");
        } finally {
          mod.releaseProjected(mapFromArr);
          mod.releaseProjected(mapFromJs);
          mod.releaseProjected(fromMap2);
          mod.releaseProjected(fromMap1);
        }
      }
      cr.pass = true;
    } else if (kind === "value_set_mapping") {
      const mod = generatedRoot(generatedDir);
      const PropertyValue = await importClass(generatedDir, "PropertyValue");
      const first = PropertyValue.createString("first");
      const second = PropertyValue.createInt32(2);
      if (obj.length !== 0 || obj.size !== 0) {
        cr.error = "new ValueSet was not empty";
        return cr;
      }
      if (obj.insert("first", first)) {
        cr.error = "first ValueSet insert reported replacement";
        return cr;
      }
      if (obj.set("second", second) !== obj) {
        cr.error = "ValueSet set() did not return this";
        return cr;
      }
      if (
        obj.length !== 2 ||
        !obj.has("first") ||
        obj.get("first") == null ||
        obj.get("second") == null
      ) {
        cr.error = "ValueSet insertion or lookup failed";
        return cr;
      }
      const iteratedKeys = [...obj].map(([k]) => k).sort();
      const directKeys = [...obj.keys()].sort();
      const directVals = [...obj.values()];
      if (
        iteratedKeys.join(",") !== "first,second" ||
        directKeys.join(",") !== "first,second" ||
        directVals.length !== 2
      ) {
        cr.error = `ValueSet iteration failed: ${JSON.stringify(iteratedKeys)}`;
        return cr;
      }
      const view = obj.getView();
      if (
        view.length !== 2 ||
        !view.has("first") ||
        !view.has("second") ||
        [...view.keys()].sort().join(",") !== "first,second"
      ) {
        cr.error = "ValueSet view did not preserve or iterate entries";
        return cr;
      }
      if (obj.delete("missing") !== false) {
        cr.error = "ValueSet delete(missing) must return false";
        return cr;
      }
      if (obj.delete("first") !== true) {
        cr.error = "ValueSet delete(first) must return true";
        return cr;
      }
      if (obj.has("first") || obj.length !== 1) {
        cr.error = "ValueSet deletion failed";
        return cr;
      }
      obj.clear();
      if (obj.length !== 0) {
        cr.error = "ValueSet clear failed";
        return cr;
      }

      // C13 + B17 + C10: Exercise flattened IPropertySet, objectValueView (mutable +
      // read-only + preserveType), and IMap_String_Object.create(Map / parallel arrays).
      const {
        PropertyType,
        objectValueView,
        toWinrtObject,
        typedPropertyValue,
        isTypedPropertyValue,
        unboxObject,
      } = runtime;
      const ips = mod.projectAs(obj, mod.IPropertySet);
      const events: unknown[] = [];
      const unsub = ips.onMapChanged((_sender: unknown, args: unknown) => {
        events.push(args);
      });
      try {
        const objView = objectValueView(ips);
        assert.equal(objView.raw, ips);
        assert.equal(objView.preserveType, false);
        assert.equal(objView.set("label", "dynwinrt"), objView);
        assert.equal(objView.insert("count", 42, PropertyType.Int32), false);
        assert.equal(
          objView.insert("count", typedPropertyValue(PropertyType.UInt32, 99)),
          true,
        );
        assert.equal(objView.set("flag", true), objView);
        assert.equal(objView.set("empty", null), objView);
        assert.equal(objView.size, 4);
        assert.equal(objView.length, 4);
        assert.equal(objView.has("label"), true);
        assert.equal(objView.hasKey("count"), true);
        assert.equal(objView.get("label"), "dynwinrt");
        assert.equal(objView.lookup("count"), 99);
        assert.equal(objView.get("flag"), true);
        assert.equal(objView.get("empty"), null);
        assert.equal(objView.get("missing"), undefined);
        assert.deepEqual(
          [...objView.keys()].sort(),
          ["count", "empty", "flag", "label"],
        );
        assert.equal([...objView.values()].length, 4);
        assert.equal([...objView.entries()].length, 4);
        assert.equal([...objView].length, 4);
        const seen: string[] = [];
        objView.forEach((_v: unknown, k: string) => seen.push(k));
        assert.deepEqual(seen.sort(), ["count", "empty", "flag", "label"]);

        // Direct flattened IPropertySet iteration & forEach
        assert.deepEqual(
          [...ips.keys()].sort(),
          ["count", "empty", "flag", "label"],
        );
        assert.equal([...ips.entries()].length, 4);
        assert.equal([...ips.values()].length, 4);
        assert.equal([...ips].length, 4);
        let ipsCount = 0;
        ips.forEach(() => {
          ipsCount += 1;
        });
        assert.equal(ipsCount, 4);

        // preserveType + read-only view
        const preservedView = objectValueView(ips, { preserveType: true });
        assert.equal(preservedView.preserveType, true);
        const preservedCount = preservedView.get("count");
        assert.equal(isTypedPropertyValue(preservedCount), true);
        assert.equal(preservedCount.propertyType, PropertyType.UInt32);
        assert.equal(preservedCount.value, 99);

        const roMap = ips.getView();
        assert.ok(roMap);
        const roView = objectValueView(roMap);
        assert.equal(roView.raw, roMap);
        assert.equal(roView.size, 4);
        assert.equal(roView.length, 4);
        assert.equal(roView.has("label"), true);
        assert.equal(roView.hasKey("label"), true);
        assert.equal(roView.get("label"), "dynwinrt");
        assert.equal(roView.lookup("count"), 99);
        assert.equal([...roView.keys()].length, 4);
        assert.equal([...roView.values()].length, 4);
        assert.equal([...roView.entries()].length, 4);
        assert.equal(typeof (roView as any).set, "undefined");
        mod.releaseProjected(roMap);

        assert.equal(objView.delete("missing"), false);
        assert.equal(objView.delete("empty"), true);
        objView.remove("flag");
        assert.equal(objView.size, 2);
        objView.clear();
        assert.equal(objView.size, 0);

        // W6-1 ergonomics: direct WinRtAutoBoxable inputs on ValueSet/IPropertySet,
        // auto-projected runtime class returns on IMap<String, Object>, .unbox(),
        // variadic null-safe releaseProjected(), and non-flag enum reverse lookup.
        ips.set("directStr", "hello-w6");
        ips.set("directBool", true);
        const gotStrRaw = ips.get("directStr");
        assert.equal(gotStrRaw.unbox(), "hello-w6");
        const gotBoolRaw = ips.get("directBool");
        assert.equal(gotBoolRaw.unbox(), true);
        mod.releaseProjected(gotStrRaw, null, undefined, gotBoolRaw);
        ips.clear();

        const UriClass = await importClass(generatedDir, "Uri");
        const directUri = new UriClass("https://example.com/w6-1");
        const objMapAuto = mod.IMap_String_Object.create(new Map([["uri", directUri]]));
        try {
          const gotAutoUri = objMapAuto.get("uri");
          assert.ok(gotAutoUri instanceof UriClass);
          assert.equal(gotAutoUri.host, "example.com");
          assert.equal(unboxObject(gotAutoUri), gotAutoUri);
          const fromUri = UriClass.from(gotAutoUri);
          assert.equal(fromUri.host, "example.com");
          mod.releaseProjected(fromUri, null, undefined, gotAutoUri);
        } finally {
          mod.releaseProjected(objMapAuto, directUri);
        }
        const DayOfWeekEnum = mod.DayOfWeek;
        if (DayOfWeekEnum) {
          assert.equal(DayOfWeekEnum[DayOfWeekEnum.Monday], "Monday");
          assert.equal(Object.keys(DayOfWeekEnum).includes("1"), false);
        }

        // Validation error paths on objectValueView
        assert.throws(() => objectValueView(null as any), TypeError);
        assert.throws(
          () => objectValueView(ips, { preserveType: "yes" as any }),
          TypeError,
        );
        const strMap = mod.IMap_String_String.create(new Map([["k", "v"]]));
        try {
          assert.throws(
            () => objectValueView(strMap),
            /not a map with Object values/,
          );
        } finally {
          mod.releaseProjected(strMap);
        }

        // IMap_String_Object.create(Map) + IMap_String_Object.create(keys, values)
        const boxed1 = toWinrtObject(123, PropertyType.Int32);
        const boxed2 = toWinrtObject("hi");
        const objMap1 = mod.IMap_String_Object.create(
          new Map([
            ["n", boxed1],
            ["s", boxed2],
          ]),
        );
        const objMap2 = mod.IMap_String_Object.create(["only"], [boxed1]);
        try {
          assert.equal(objMap1.size, 2);
          assert.equal(objMap1.length, 2);
          assert.equal(objMap1.has("n"), true);
          assert.equal(objMap1.hasKey("s"), true);
          assert.equal(unboxObject(objMap1.get("n")), 123);
          assert.equal(unboxObject(objMap1.lookup("s")), "hi");
          assert.deepEqual([...objMap1.keys()].sort(), ["n", "s"]);
          assert.equal([...objMap1.values()].length, 2);
          assert.equal([...objMap1.entries()].length, 2);
          assert.equal([...objMap1].length, 2);
          objMap1.set("added", boxed2);
          assert.equal(objMap1.delete("added"), true);
          objMap1.insert("tmp", boxed1);
          objMap1.remove("tmp");
          const mView = objMap1.getView();
          assert.ok(mView);
          assert.equal(mView.size, 2);
          mod.releaseProjected(mView);
          let objMapIter = 0;
          objMap1.forEach(() => {
            objMapIter += 1;
          });
          assert.equal(objMapIter, 2);
          objMap1.clear();
          assert.equal(objMap1.size, 0);
          assert.equal(objMap2.size, 1);
          assert.equal(unboxObject(objMap2.get("only")), 123);
        } finally {
          mod.releaseProjected(objMap2);
          mod.releaseProjected(objMap1);
          boxed2.release();
          boxed1.release();
        }
      } finally {
        ips.offMapChanged(unsub);
        mod.releaseProjected(ips);
      }
      cr.pass = true;
    } else if (kind === "object_value_roundtrip") {
      const mod = generatedRoot(generatedDir);
      const {
        PropertyType,
        dateToWinrtDateTime,
        msToWinrtTimeSpan,
        toWinrtObject,
        unboxObject,
        typedPropertyValue,
        isTypedPropertyValue,
      } = runtime;
      const IPropertyValue = mod.IPropertyValue;
      const dt = dateToWinrtDateTime(new Date("2026-01-02T03:04:05.678Z"));
      const ts = msToWinrtTimeSpan(1250);
      const guid = "9e365e57-48b2-4160-956f-c7385120bbfc";
      const pt = { x: 1.5, y: 2.5 };
      const sz = { width: 10.0, height: 20.0 };
      const rc = { x: 1.0, y: 2.0, width: 3.0, height: 4.0 };
      const scope = mod.createProjectedLifetimeScope();
      const rawOwned: any[] = [];
      const trackRaw = (v: any) => {
        if (v && typeof v.release === "function") rawOwned.push(v);
        return v;
      };
      try {
        assert.equal(cls.createEmpty(), null);
        const checkPv = (
          raw: any,
          expectedType: number,
          expectPreservedTag: boolean,
          verify: (ipv: any, unboxed: any, preserved: any) => void,
        ) => {
          trackRaw(raw);
          assert.ok(raw);
          const ipv = mod.projectAs(raw, IPropertyValue);
          assert.equal(ipv.type, expectedType);
          assert.equal(typeof ipv.isNumericScalar, "boolean");
          const unboxed = unboxObject(raw);
          const preserved = unboxObject(raw, { preserveType: true });
          assert.equal(isTypedPropertyValue(preserved), expectPreservedTag);
          if (expectPreservedTag) {
            assert.equal(preserved.propertyType, expectedType);
          }
          verify(ipv, unboxed, preserved);
        };

        checkPv(cls.createUInt8(200), PropertyType.UInt8, true, (ipv, u) => {
          assert.equal(ipv.getUInt8(), 200);
          assert.equal(u, 200);
        });
        checkPv(cls.createInt16(-1234), PropertyType.Int16, true, (ipv, u) => {
          assert.equal(ipv.getInt16(), -1234);
          assert.equal(u, -1234);
        });
        checkPv(cls.createUInt16(54321), PropertyType.UInt16, true, (ipv, u) => {
          assert.equal(ipv.getUInt16(), 54321);
          assert.equal(u, 54321);
        });
        checkPv(cls.createInt32(-42), PropertyType.Int32, true, (ipv, u) => {
          assert.equal(ipv.getInt32(), -42);
          assert.equal(u, -42);
        });
        checkPv(cls.createUInt32(3000000000), PropertyType.UInt32, true, (ipv, u) => {
          assert.equal(ipv.getUInt32(), 3000000000);
          assert.equal(u, 3000000000);
        });
        checkPv(cls.createInt64(-(1n << 55n)), PropertyType.Int64, true, (ipv, u) => {
          assert.equal(ipv.getInt64(), -(1n << 55n));
          assert.equal(u, -(1n << 55n));
        });
        checkPv(cls.createUInt64(1n << 60n), PropertyType.UInt64, true, (ipv, u) => {
          assert.equal(ipv.getUInt64(), 1n << 60n);
          assert.equal(u, 1n << 60n);
        });
        checkPv(cls.createSingle(1.5), PropertyType.Single, true, (ipv, u) => {
          assert.equal(ipv.getSingle(), 1.5);
          assert.equal(u, 1.5);
        });
        checkPv(cls.createDouble(3.25), PropertyType.Double, true, (ipv, u) => {
          assert.equal(ipv.getDouble(), 3.25);
          assert.equal(u, 3.25);
        });
        checkPv(cls.createChar16(65), PropertyType.Char16, true, (ipv, u) => {
          assert.equal(ipv.getChar16(), 65);
          assert.equal(u, "A");
        });
        checkPv(cls.createBoolean(true), PropertyType.Boolean, false, (ipv, u) => {
          assert.equal(ipv.getBoolean(), true);
          assert.equal(u, true);
        });
        checkPv(cls.createString("hello"), PropertyType.String, false, (ipv, u) => {
          assert.equal(ipv.getString(), "hello");
          assert.equal(u, "hello");
        });
        checkPv(cls.createGuid(guid), PropertyType.Guid, true, (ipv, u) => {
          assert.equal(ipv.getGuid(), guid);
          assert.equal(u, guid);
        });
        checkPv(cls.createDateTime(dt), PropertyType.DateTime, true, (ipv, u) => {
          assert.deepEqual(ipv.getDateTime(), dt);
          assert.deepEqual(u, dt);
        });
        checkPv(cls.createTimeSpan(ts), PropertyType.TimeSpan, true, (ipv, u) => {
          assert.deepEqual(ipv.getTimeSpan(), ts);
          assert.deepEqual(u, ts);
        });
        checkPv(cls.createPoint(pt), PropertyType.Point, true, (ipv, u) => {
          assert.deepEqual(ipv.getPoint(), pt);
          assert.deepEqual(u, pt);
        });
        checkPv(cls.createSize(sz), PropertyType.Size, true, (ipv, u) => {
          assert.deepEqual(ipv.getSize(), sz);
          assert.deepEqual(u, sz);
        });
        checkPv(cls.createRect(rc), PropertyType.Rect, true, (ipv, u) => {
          assert.deepEqual(ipv.getRect(), rc);
          assert.deepEqual(u, rc);
        });

        // Scalar TypedArrays + struct/string/inspectable arrays through PropertyValue + IPropertyValue.
        checkPv(
          cls.createUInt8Array(new Uint8Array([1, 2, 255])),
          PropertyType.UInt8Array,
          false,
          (ipv, u) => {
            assert.deepEqual([...ipv.getUInt8Array()], [1, 2, 255]);
            assert.deepEqual([...u], [1, 2, 255]);
          },
        );
        checkPv(
          cls.createInt16Array(new Int16Array([-5, 6])),
          PropertyType.Int16Array,
          false,
          (ipv, u, p) => {
            assert.deepEqual(ipv.getInt16Array(), [-5, 6]);
            assert.deepEqual(u, [-5, 6]);
            assert.ok(p instanceof Int16Array);
          },
        );
        checkPv(
          cls.createUInt16Array(new Uint16Array([7, 8])),
          PropertyType.UInt16Array,
          false,
          (ipv, u, p) => {
            assert.deepEqual(ipv.getUInt16Array(), [7, 8]);
            assert.deepEqual(u, [7, 8]);
            assert.ok(p instanceof Uint16Array);
          },
        );
        checkPv(
          cls.createInt32Array(new Int32Array([-9, 42])),
          PropertyType.Int32Array,
          false,
          (ipv, u, p) => {
            assert.deepEqual(ipv.getInt32Array(), [-9, 42]);
            assert.deepEqual(u, [-9, 42]);
            assert.ok(p instanceof Int32Array);
          },
        );
        checkPv(
          cls.createUInt32Array(new Uint32Array([10, 20])),
          PropertyType.UInt32Array,
          false,
          (ipv, u, p) => {
            assert.deepEqual(ipv.getUInt32Array(), [10, 20]);
            assert.deepEqual(u, [10, 20]);
            assert.ok(p instanceof Uint32Array);
          },
        );
        checkPv(
          cls.createInt64Array(new BigInt64Array([-100n, 200n])),
          PropertyType.Int64Array,
          false,
          (ipv, u, p) => {
            assert.deepEqual(ipv.getInt64Array(), [-100n, 200n]);
            assert.deepEqual(u, [-100n, 200n]);
            assert.ok(p instanceof BigInt64Array);
          },
        );
        checkPv(
          cls.createUInt64Array(new BigUint64Array([100n, 200n])),
          PropertyType.UInt64Array,
          false,
          (ipv, u, p) => {
            assert.deepEqual(ipv.getUInt64Array(), [100n, 200n]);
            assert.deepEqual(u, [100n, 200n]);
            assert.ok(p instanceof BigUint64Array);
          },
        );
        checkPv(
          cls.createSingleArray(new Float32Array([0.5, -1.25])),
          PropertyType.SingleArray,
          false,
          (ipv, u, p) => {
            assert.deepEqual(ipv.getSingleArray(), [0.5, -1.25]);
            assert.deepEqual(u, [0.5, -1.25]);
            assert.ok(p instanceof Float32Array);
          },
        );
        checkPv(
          cls.createDoubleArray(new Float64Array([1.25, 2.5])),
          PropertyType.DoubleArray,
          false,
          (ipv, u, p) => {
            assert.deepEqual(ipv.getDoubleArray(), [1.25, 2.5]);
            assert.deepEqual(u, [1.25, 2.5]);
            assert.ok(p instanceof Float64Array);
          },
        );
        checkPv(
          cls.createChar16Array([65, 66]),
          PropertyType.Char16Array,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getChar16Array(), [65, 66]);
            assert.deepEqual(u, ["A", "B"]);
          },
        );
        checkPv(
          cls.createBooleanArray([true, false]),
          PropertyType.BooleanArray,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getBooleanArray(), [true, false]);
            assert.deepEqual(u, [true, false]);
          },
        );
        checkPv(
          cls.createStringArray(["a", "b"]),
          PropertyType.StringArray,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getStringArray(), ["a", "b"]);
            assert.deepEqual(u, ["a", "b"]);
          },
        );
        checkPv(
          cls.createGuidArray([guid]),
          PropertyType.GuidArray,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getGuidArray(), [guid]);
            assert.deepEqual(u, [guid]);
          },
        );
        checkPv(
          cls.createDateTimeArray([dt]),
          PropertyType.DateTimeArray,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getDateTimeArray(), [dt]);
            assert.deepEqual(u, [dt]);
          },
        );
        checkPv(
          cls.createTimeSpanArray([ts]),
          PropertyType.TimeSpanArray,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getTimeSpanArray(), [ts]);
            assert.deepEqual(u, [ts]);
          },
        );
        checkPv(
          cls.createPointArray([pt]),
          PropertyType.PointArray,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getPointArray(), [pt]);
            assert.deepEqual(u, [pt]);
          },
        );
        checkPv(
          cls.createSizeArray([sz]),
          PropertyType.SizeArray,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getSizeArray(), [sz]);
            assert.deepEqual(u, [sz]);
          },
        );
        checkPv(
          cls.createRectArray([rc]),
          PropertyType.RectArray,
          true,
          (ipv, u) => {
            assert.deepEqual(ipv.getRectArray(), [rc]);
            assert.deepEqual(u, [rc]);
          },
        );

        const boxedA = trackRaw(toWinrtObject("nested"));
        const boxedB = trackRaw(toWinrtObject(typedPropertyValue(PropertyType.Int32, 7)));
        checkPv(
          cls.createInspectableArray([boxedA, boxedB, null]),
          PropertyType.InspectableArray,
          true,
          (ipv, u) => {
            const arr = ipv.getInspectableArray();
            assert.equal(arr.length, 3);
            for (const item of arr) {
              if (item) item.release();
            }
            assert.deepEqual(u, ["nested", 7, null]);
          },
        );
      } finally {
        scope.dispose();
        for (const v of rawOwned.reverse()) v.release();
      }
      cr.pass = true;
    } else if (kind === "datetime_roundtrip") {
      const {
        WINRT_TICKS_PER_MILLISECOND,
        WINRT_TICKS_PER_SECOND,
        WINRT_EPOCH_OFFSET_TICKS,
        dateToWinrtDateTime,
        winrtDateTimeToDate,
        winrtDateTimeToEpochMs,
        msToWinrtTimeSpan,
        winrtTimeSpanToMs,
      } = runtime;
      assert.equal(WINRT_TICKS_PER_MILLISECOND, 10_000n);
      assert.equal(WINRT_TICKS_PER_SECOND, 10_000_000n);
      assert.equal(WINRT_EPOCH_OFFSET_TICKS, 116_444_736_000_000_000n);

      const target = new Date("2026-06-15T12:34:56.789Z");
      const dt = dateToWinrtDateTime(target);
      obj.setDateTime(dt);
      const roundTripped = obj.getDateTime();
      assert.equal(roundTripped.universalTime, dt.universalTime);
      assert.equal(
        winrtDateTimeToDate(roundTripped).toISOString(),
        target.toISOString(),
      );
      assert.equal(winrtDateTimeToEpochMs(roundTripped), target.getTime());

      const ts = msToWinrtTimeSpan(2500);
      assert.equal(ts.duration, 25_000_000n);
      assert.equal(winrtTimeSpanToMs(ts), 2500);
      cr.pass = true;
    } else if (kind === "mutable_sequence_protocol") {
      const sequence = obj[member];
      const values = (check as any).set_value as any[];
      sequence.replaceAll(values);
      sequence.setAt(0, values[values.length - 1]);
      sequence.insertAt(0, values[0]);
      sequence.removeAt(2);
      sequence.append(".bmp");
      sequence.removeAtEnd();
      sequence.removeAtEnd();
      const actual = sequence.toArray();
      if (actual.length !== 2 || actual[0] !== values[0]) {
        cr.error = `mutable vector operations failed: ${JSON.stringify(actual)}`;
        return cr;
      }
      if (sequence.at(-1) !== actual[actual.length - 1]) {
        cr.error = "negative vector indexing failed";
        return cr;
      }
      sequence.clear();
      if (sequence.length !== 0) {
        cr.error = "mutable vector clear failed";
      } else {
        cr.pass = true;
      }
    } else if (kind === "calendar_comprehensive") {
      obj.year = 2024;
      obj.month = 1;
      obj.day = 2;
      obj.hour = 3;
      obj.minute = 4;
      obj.second = 5;
      obj.nanosecond = 0;
      const numericProperties = [
        "firstEra",
        "lastEra",
        "numberOfEras",
        "era",
        "firstYearInThisEra",
        "lastYearInThisEra",
        "numberOfYearsInThisEra",
        "firstMonthInThisYear",
        "lastMonthInThisYear",
        "numberOfMonthsInThisYear",
        "firstDayInThisMonth",
        "lastDayInThisMonth",
        "numberOfDaysInThisMonth",
        "nanosecond",
      ];
      if (!numericProperties.every((name) => typeof obj[name] === "number")) {
        cr.error = "Calendar numeric metadata returned a non-number";
        return cr;
      }
      const original = obj.clone();
      if (original == null || obj.compare(original) !== 0) {
        cr.error = "Calendar clone or comparison failed";
        return cr;
      }
      for (const [method, amount] of [
        ["addYears", 1],
        ["addMonths", 1],
        ["addWeeks", 1],
        ["addDays", 1],
        ["addHours", 1],
        ["addMinutes", 1],
        ["addSeconds", 1],
        ["addNanoseconds", 10_000],
      ] as const) {
        obj[method](amount);
        if (obj.compare(original) === 0) {
          cr.error = `Calendar ${method} did not change the value`;
          return cr;
        }
        obj[method](-amount);
        if (obj.compare(original) !== 0) {
          cr.error = `Calendar ${method} did not round-trip`;
          return cr;
        }
      }
      const calendarSystem = obj.getCalendarSystem();
      const clock = obj.getClock();
      const timeZone = obj.getTimeZone();
      obj.changeCalendarSystem(calendarSystem);
      obj.changeClock(clock);
      obj.changeTimeZone(timeZone);
      const formatted = [
        obj.eraAsString(),
        obj.yearAsString(),
        obj.monthAsString(),
        obj.dayAsString(),
        obj.dayOfWeekAsString(),
        obj.periodAsString(),
        obj.hourAsString(),
        obj.minuteAsString(),
        obj.secondAsString(),
        obj.timeZoneAsString(),
      ];
      if (!formatted.every((value) => typeof value === "string")) {
        cr.error = "Calendar formatting returned a non-string";
        return cr;
      }
      const minimum = obj.clone();
      const maximum = obj.clone();
      minimum.setToMin();
      maximum.setToMax();
      if (minimum.compare(maximum) >= 0) {
        cr.error = "Calendar min/max ordering was invalid";
      } else {
        obj.setToNow();
        cr.pass = true;
      }
    } else if (kind === "pod_point_input") {
      const mod = generatedRoot(generatedDir);
      const points = [
        { x: 1.25, y: 2.5 },
        { x: 3.5, y: 4.75 },
      ];
      const owned: any[] = [];
      try {
        const stroke = obj.createStroke(points);
        assert.ok(stroke);
        owned.push(stroke);
        const view = stroke.getInkPoints();
        assert.ok(view);
        owned.push(view);
        const output = view.toArray();
        owned.push(...output);
        assert.deepEqual(
          output.map((point: any) => point.position),
          points,
        );
        cr.pass = true;
      } finally {
        for (const value of owned.reverse()) mod.releaseProjected(value);
      }
    } else if (kind === "pod_geoposition_input") {
      const mod = generatedRoot(generatedDir);
      const positions = [
        { latitude: 10, longitude: 20, altitude: 30 },
        { latitude: 11, longitude: 21, altitude: 40 },
      ];
      const reference = mod.AltitudeReferenceSystem.Ellipsoid;
      for (const args of [[], [reference], [reference, 4326]]) {
        const owned: any[] = [];
        try {
          const path =
            args.length === 0
              ? cls.create(positions)
              : args.length === 1
                ? cls.createWithAltitudeReference(positions, ...args)
                : cls.createWithAltitudeReferenceAndSpatialReference(
                    positions,
                    ...args,
                  );
          owned.push(path);
          const view = path.positions;
          assert.ok(view);
          owned.push(view);
          assert.deepEqual(view.toArray(), positions);
          assert.equal(view.indexOf(positions[1]), 1);
          const bounds = mod.GeoboundingBox.tryCompute(positions, ...args);
          assert.ok(bounds);
          owned.push(bounds);
          assert.deepEqual(bounds.northwestCorner, {
            latitude: 11,
            longitude: 20,
            altitude: 40,
          });
          assert.deepEqual(bounds.southeastCorner, {
            latitude: 10,
            longitude: 21,
            altitude: 30,
          });
          assert.equal(bounds.minAltitude, 30);
          assert.equal(bounds.maxAltitude, 40);
          assert.equal(mod.GeoboundingBox.tryCompute([], ...args), null);
        } finally {
          for (const value of owned.reverse()) mod.releaseProjected(value);
        }
      }
      cr.pass = true;
    } else if (kind === "scalar_and_struct_collections") {
      const {
        DynWinRtMethodSig,
        DynWinRtStruct,
        DynWinRtType,
        DynWinRtValue,
        WinGuid,
      } = runtime;
      const geoType = DynWinRtType.structType(
        "Windows.Devices.Geolocation.BasicGeoposition",
        [DynWinRtType.f64(), DynWinRtType.f64(), DynWinRtType.f64()],
      );
      const pos = DynWinRtStruct.create(geoType);
      pos.setF64(0, 47.64);
      pos.setF64(1, -122.13);
      pos.setF64(2, 50.0);
      const guidVal = DynWinRtValue.guid(
        WinGuid.parse("9e365e57-48b2-4160-956f-c7385120bbfc"),
      );
      const owned: any[] = [];
      try {
        const m = DynWinRtValue.createMap(
          [guidVal],
          [pos.toValue()],
          DynWinRtType.guidType(),
          geoType,
        );
        owned.push(m);
        const mapIid = DynWinRtType.parameterized(
          WinGuid.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
          [DynWinRtType.guidType(), geoType],
        ).iid();
        const mapIface = DynWinRtType.registerInterface(
          `E2E.GuidGeoMap.${mapIid.toString()}`,
          mapIid,
        ).addMethod(
          "Lookup",
          new DynWinRtMethodSig()
            .addIn(DynWinRtType.guidType())
            .addOut(geoType),
        );
        const typedMap = m.cast(mapIid);
        owned.push(typedMap);
        const looked = mapIface.method(6).invoke(typedMap, [guidVal]);
        owned.push(looked);
        assert.equal(looked.asStruct().getF64(0), 47.64);
        assert.equal(looked.asStruct().getF64(2), 50.0);

        const fv = DynWinRtValue.createVector(
          [DynWinRtValue.f64(-0.0), DynWinRtValue.f64(3.5)],
          DynWinRtType.f64(),
        );
        owned.push(fv);
        const vecIid = DynWinRtType.parameterized(
          WinGuid.parse("913337e9-11a1-4345-a3a2-4e7f956e222d"),
          [DynWinRtType.f64()],
        ).iid();
        const vecIface = DynWinRtType.registerInterface(
          `E2E.F64Vec.${vecIid.toString()}`,
          vecIid,
        )
          .addMethod(
            "GetAt",
            new DynWinRtMethodSig()
              .addIn(DynWinRtType.u32())
              .addOut(DynWinRtType.f64()),
          )
          .addMethod(
            "get_Size",
            new DynWinRtMethodSig().addOut(DynWinRtType.u32()),
          )
          .addMethod(
            "GetView",
            new DynWinRtMethodSig().addOut(DynWinRtType.object()),
          )
          .addMethod(
            "IndexOf",
            new DynWinRtMethodSig()
              .addIn(DynWinRtType.f64())
              .addOut(DynWinRtType.u32())
              .addOut(DynWinRtType.boolType()),
          );
        const typedVec = fv.cast(vecIid);
        owned.push(typedVec);
        const [idxOut, foundOut] = vecIface
          .method(9)
          .invokeAll(typedVec, [DynWinRtValue.f64(0.0)]);
        assert.equal(foundOut.toBool(), true);
        assert.equal(idxOut.toNumber(), 0);
        assert.equal(
          vecIface
            .method(6)
            .invoke(typedVec, [DynWinRtValue.u32(1)])
            .toF64(),
          3.5,
        );

        // Non-POD struct collections: SortEntry (HSTRING + bool) with content equality
        const sortType = DynWinRtType.structType(
          "Windows.Storage.Search.SortEntry",
          [DynWinRtType.hstring(), DynWinRtType.boolType()],
        );
        const se1 = DynWinRtStruct.create(sortType);
        se1.setHstring(0, "System.ItemName");
        se1.setU8(1, 1);
        const se2 = DynWinRtStruct.create(sortType);
        se2.setHstring(0, "System.ItemName");
        se2.setU8(1, 1);
        const sortMap = DynWinRtValue.createMap(
          [se1.toValue()],
          [DynWinRtValue.i32(77)],
          sortType,
          DynWinRtType.i32(),
        );
        owned.push(sortMap);
        const sortMapIid = DynWinRtType.parameterized(
          WinGuid.parse("3c2925fe-8519-45c1-aa79-197b6718c1c1"),
          [sortType, DynWinRtType.i32()],
        ).iid();
        const sortMapIface = DynWinRtType.registerInterface(
          `E2E.SortMap.${sortMapIid.toString()}`,
          sortMapIid,
        ).addMethod(
          "Lookup",
          new DynWinRtMethodSig().addIn(sortType).addOut(DynWinRtType.i32()),
        );
        const typedSortMap = sortMap.cast(sortMapIid);
        owned.push(typedSortMap);
        assert.equal(
          sortMapIface
            .method(6)
            .invoke(typedSortMap, [se2.toValue()])
            .toNumber(),
          77,
        );
        cr.pass = true;
      } finally {
        for (const value of owned.reverse()) value.release();
      }
    } else if (kind === "nested_struct_runtime") {
      const mod = generatedRoot(generatedDir);
      const DirectXPixelFormat = await importClass(
        generatedDir,
        "DirectXPixelFormat",
      );
      const descriptor = {
        width: 1920,
        height: 1080,
        format: DirectXPixelFormat.R32G32B32A32Typeless,
        multisampleDescription: { count: 4, quality: 7 },
      };
      const packed = mod.packDirect3DSurfaceDescription(descriptor);
      const roundtrip = mod.unpackDirect3DSurfaceDescription(packed.toValue());
      if (
        roundtrip.width !== descriptor.width ||
        roundtrip.height !== descriptor.height ||
        roundtrip.format !== descriptor.format ||
        roundtrip.multisampleDescription.count !== 4 ||
        roundtrip.multisampleDescription.quality !== 7
      ) {
        cr.error = `nested struct roundtrip failed: ${JSON.stringify(roundtrip)}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "storage_query_temp_folder") {
      const mod = generatedRoot(generatedDir);
      const tempDir = fs.realpathSync.native(
        fs.mkdtempSync(path.join(os.tmpdir(), "dynwinrt-query-")),
      );
      const retained = new Set<unknown>();
      const keep = <T>(value: T | null | undefined): T => {
        assert.ok(value != null, "Storage API returned null");
        retained.add(value);
        return value;
      };
      const names = (
        view: { toArray(): { name: string }[] } | null | undefined,
      ): string[] =>
        keep(view)
          .toArray()
          .map((item) => keep(item).name)
          .sort();
      try {
        fs.writeFileSync(path.join(tempDir, "alpha.txt"), "alpha");
        fs.writeFileSync(path.join(tempDir, "beta.txt"), "beta");
        const folder = keep(await cls.getFolderFromPathAsync(tempDir));
        const directNames = names(await folder.getFilesAsync());
        const query = keep(folder.createFileQuery());
        const count = await query.getItemCountAsync();
        const queryNames = names(await query.getFilesAsync());
        const missing = await folder.tryGetItemAsync("missing.file");
        const alpha = keep(await folder.getFileAsync("alpha.txt"));
        assert.deepEqual(directNames, ["alpha.txt", "beta.txt"]);
        assert.deepEqual(queryNames, directNames);
        assert.equal(count, 2);
        assert.equal(missing, null);
        assert.equal(alpha.name, "alpha.txt");
        assert.equal(keep(query.folder).isEqual(folder), true);

        const signal = new AbortController().signal;
        const child = keep(
          await folder.createFolderAsyncOverloadDefaultOptions("child", signal),
        );
        assert.equal(
          fs.realpathSync.native(child.path),
          fs.realpathSync.native(path.join(tempDir, "child")),
        );
        assert.equal(
          keep(await folder.getFolderAsync("child")).isEqual(child),
          true,
        );
        assert.deepEqual(
          names(
            await folder.getFilesAsyncOverloadDefaultOptionsStartAndCount(signal),
          ),
          directNames,
        );
        assert.deepEqual(
          names(
            await folder.getFilesAsyncOverloadDefaultStartAndCount(
              mod.CommonFileQuery.DefaultQuery,
              signal,
            ),
          ),
          directNames,
        );
        assert.deepEqual(
          names(
            await folder.getFilesAsync(mod.CommonFileQuery.DefaultQuery, signal),
          ),
          directNames,
        );
        assert.deepEqual(names(await folder.getFoldersAsync(signal)), ["child"]);
        assert.deepEqual(
          names(
            await folder.getFoldersAsyncOverloadDefaultOptionsStartAndCount(
              signal,
            ),
          ),
          ["child"],
        );
        assert.deepEqual(
          names(
            await folder.getFoldersAsyncOverloadDefaultStartAndCount(
              mod.CommonFolderQuery.DefaultQuery,
              signal,
            ),
          ),
          ["child"],
        );
        assert.deepEqual(
          names(
            await folder.getFoldersAsync(
              mod.CommonFolderQuery.DefaultQuery,
              signal,
            ),
          ),
          ["child"],
        );
        const itemNames = [...directNames, "child"].sort();
        assert.deepEqual(names(await folder.getItemsAsync(signal)), itemNames);
        assert.deepEqual(
          names(await folder.getItemsAsyncOverloadDefaultStartAndCount(signal)),
          itemNames,
        );

        const aliasQuery = keep(folder.createFileQueryOverloadDefault());
        assert.equal(await aliasQuery.getItemCountAsync(signal), count);
        assert.equal(keep(aliasQuery.folder).isEqual(folder), true);
        assert.deepEqual(
          names(await aliasQuery.getFilesAsyncDefaultStartAndCount(signal)),
          directNames,
        );
        const first = names(await query.getFilesAsync(0, 1, signal));
        const second = names(await query.getFilesAsync(1, 1, signal));
        assert.equal(first.length, 1);
        assert.equal(second.length, 1);
        assert.deepEqual([...first, ...second].sort(), directNames);
        assert.deepEqual(names(await query.getFilesAsync(2, 1, signal)), []);
        assert.deepEqual(
          names(
            await folder.getFilesAsync(
              mod.CommonFileQuery.DefaultQuery,
              0,
              2,
              signal,
            ),
          ),
          directNames,
        );
        assert.deepEqual(
          names(
            await folder.getFilesAsync(
              mod.CommonFileQuery.DefaultQuery,
              2,
              1,
              signal,
            ),
          ),
          [],
        );
        assert.deepEqual(
          names(
            await folder.getFoldersAsync(
              mod.CommonFolderQuery.DefaultQuery,
              0,
              1,
              signal,
            ),
          ),
          ["child"],
        );
        assert.deepEqual(
          names(
            await folder.getFoldersAsync(
              mod.CommonFolderQuery.DefaultQuery,
              1,
              1,
              signal,
            ),
          ),
          [],
        );
        const aborted = new AbortController();
        const reason = new Error("storage enumeration aborted before dispatch");
        aborted.abort(reason);
        await assert.rejects(
          folder.getFilesAsyncOverloadDefaultOptionsStartAndCount(aborted.signal),
          (error) => error === reason,
        );
        cr.pass = true;
      } finally {
        try {
          for (const value of [...retained].reverse()) mod.releaseProjected(value);
        } finally {
          fs.rmSync(tempDir, { recursive: true, force: true });
        }
      }
    } else if (kind === "struct_roundtrip") {
      const structClass = check.struct_class as string;
      const structMod = generatedRoot(generatedDir);

      // TS structs are plain objects (interfaces), create one directly
      const structArgs = check.struct_args as Record<string, any>;
      const structObj: Record<string, any> = {};
      for (const [k, v] of Object.entries(structArgs)) {
        structObj[toCamelCase(k)] = v;
      }

      const methodName = toCamelCase(member);
      const staticMethod = cls[methodName].bind(cls);
      const result = staticMethod(structObj);
      if (result == null) {
        cr.error = "static method returned null after struct pack";
      } else {
        cr.pass = true;
      }
    } else if (kind === "array_roundtrip") {
      // Use the runtime already imported and passed to runCheck
      const elemType = check.element_type as string;
      const values = check.values as any[];

      let arr: any;
      if (elemType === "i32") arr = runtime.DynWinRtArray.fromI32Values(values);
      else if (elemType === "string")
        arr = runtime.DynWinRtArray.fromStringValues(values);
      else if (elemType === "f64")
        arr = runtime.DynWinRtArray.fromF64Values(values);
      else if (elemType === "u8")
        arr = runtime.DynWinRtArray.fromU8Values(values);
      else if (elemType === "i64")
        arr = runtime.DynWinRtArray.fromI64Values(values);
      else if (elemType === "f32")
        arr = runtime.DynWinRtArray.fromF32Values(values);
      else {
        cr.error = `unsupported element_type: ${elemType}`;
        return cr;
      }

      const methodName = toCamelCase(member);
      // Find method: try exact, then case-insensitive match
      let staticMethod = cls[methodName];
      if (!staticMethod) {
        const lowerTarget = methodName.toLowerCase();
        const found = Object.getOwnPropertyNames(cls).find(
          (k) => k.toLowerCase() === lowerTarget,
        );
        if (found) staticMethod = cls[found];
      }
      if (!staticMethod) {
        cr.error = `method ${methodName} not found on ${clsName}`;
        return cr;
      }
      const result = staticMethod.bind(cls)(arr);
      if (result == null) {
        cr.error = "static method returned null for array";
      } else {
        cr.pass = true;
      }
    } else if (kind === "async_memory_roundtrip") {
      const writeVal = (check as any).write_value ?? 42;
      const stream =
        typeof cls.create === "function" ? cls.create() : cls.createDefault();

      const writerMod = generatedRoot(generatedDir);
      const readerMod = generatedRoot(generatedDir);
      const DataWriter = writerMod.DataWriter;
      const DataReader = readerMod.DataReader;

      const writer = DataWriter.createDataWriter(stream.getOutputStreamAt(0));
      writer.writeInt32(writeVal);
      const stored = await writer.storeAsync();

      stream.seek(0);
      const reader = DataReader.createDataReader(stream.getInputStreamAt(0));
      const loaded = await reader.loadAsync(4);
      const readVal = reader.readInt32();

      if (stored < 4 || loaded < 4 || readVal !== writeVal) {
        cr.error = `async roundtrip failed: stored=${stored}, loaded=${loaded}, wrote ${writeVal}, read ${readVal}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "event_callback") {
      const sourceMethod = obj[member].bind(obj);
      const source = sourceMethod();
      const eventName = (check as any).event_name as string;
      const triggerMethod = toCamelCase((check as any).trigger as string);

      let fired = false;
      const onMethod = `on${eventName}`;
      source[onMethod]((..._args: any[]) => {
        fired = true;
      });

      // Try direct method, fall back to IClosable cast for close()
      if (typeof source[triggerMethod] === "function") {
        source[triggerMethod]();
      } else {
        const IClosable = await importClass(generatedDir, "IClosable");
        const closable = IClosable.from(source._obj);
        closable[triggerMethod]();
      }

      // NonBlocking TSFN: callback is queued on event loop, await a tick
      await new Promise((r) => setTimeout(r, 100));

      if (!fired) {
        cr.error = `event ${eventName} was not fired after ${triggerMethod}()`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "static_string_length") {
      const method =
        cls[member]?.bind(cls) ??
        cls[
          Object.getOwnPropertyNames(cls).find(
            (k) => k.toLowerCase() === member.toLowerCase(),
          )!
        ]?.bind(cls);
      if (!method) {
        cr.error = `method ${member} not found`;
        return cr;
      }
      const args = check.args || [];
      const actual = String(method(...args));
      const minLen = (check as any).min_length ?? 0;
      if (actual.length < minLen) {
        cr.error = `string length ${actual.length} < ${minLen}`;
      } else {
        cr.pass = true;
      }
    } else if (kind === "static_expect_error") {
      const method =
        cls[member]?.bind(cls) ??
        cls[
          Object.getOwnPropertyNames(cls).find(
            (k) => k.toLowerCase() === member.toLowerCase(),
          )!
        ]?.bind(cls);
      if (!method) {
        cr.error = `method ${member} not found`;
        return cr;
      }
      const args = check.args || [];
      try {
        method(...args);
        cr.error = "expected error but call succeeded";
      } catch {
        cr.pass = true;
      }
    } else if (kind === "cross_class_chain") {
      const saved: Record<string, any> = {};
      let chainOk = true;
      for (const step of (check as any).steps) {
        const stepClsName = step.class;
        const stepMod = generatedRoot(generatedDir);
        const stepCls = stepMod[stepClsName];
        const stepMethodName = toCamelCase(step.method);
        const stepMethod =
          stepCls[stepMethodName]?.bind(stepCls) ??
          stepCls[
            Object.getOwnPropertyNames(stepCls).find(
              (k: string) => k.toLowerCase() === stepMethodName.toLowerCase(),
            )!
          ]?.bind(stepCls);
        if (!stepMethod) {
          cr.error = `method ${stepMethodName} not found on ${stepClsName}`;
          chainOk = false;
          break;
        }

        const stepArgs: any[] = [...(step.args || [])];
        for (const ref of step.args_refs || []) {
          stepArgs.push(saved[ref]);
        }
        const result = stepMethod(...stepArgs);
        if (step.save_as) saved[step.save_as] = result;
        if (step.expected !== undefined) {
          const actual = typeof result === "object" ? String(result) : result;
          if (actual !== step.expected) {
            cr.error = `${step.method}: expected ${JSON.stringify(step.expected)}, got ${JSON.stringify(actual)}`;
            chainOk = false;
            break;
          }
        }
      }
      if (chainOk) cr.pass = true;
    } else if (
      kind === "device_information_async_collection" ||
      kind === "bitmap_encoder_async_create" ||
      kind === "async_progress_promise" ||
      kind === "async_progress_cancel_error"
    ) {
      const child = await runIssueRegression(kind, generatedDir, runtimePath);
      if (child.timedOut) {
        cr.error = `${kind} child timed out`;
      } else if (child.code !== 0) {
        cr.error = `${kind} child exited with ${child.code}: ${child.stderr || child.stdout}`;
      } else {
        cr.pass = true;
      }
    } else {
      cr.error = `unknown check kind: ${kind}`;
    }
  } catch (e: any) {
    cr.error = e.message || String(e);
  }

  return cr;
}

async function main() {
  const args = process.argv.slice(2);
  let specsPath = "";
  let generatedDir = "";
  let runtimePath = "";
  let outputPath = "";

  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--specs") specsPath = args[++i];
    else if (args[i] === "--generated") generatedDir = args[++i];
    else if (args[i] === "--runtime") runtimePath = args[++i];
    else if (args[i] === "--output") outputPath = args[++i];
  }

  if (!specsPath || !generatedDir || !runtimePath) {
    console.error(
      "Usage: ts_runner.ts --specs <path> --generated <dir> --runtime <index.js> [--output <path>]",
    );
    process.exit(2);
  }

  // Fix imports in generated files (both ESM `import ... from` and CJS `require`)
  const absRuntime = path.resolve(runtimePath).replace(/\\/g, "/");
  const generatedModules: string[] = [];
  const collectGeneratedModules = (directory: string): void => {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
      const entryPath = path.join(directory, entry.name);
      if (entry.isDirectory()) collectGeneratedModules(entryPath);
      else if (entry.name.endsWith(".js") || entry.name.endsWith(".mjs"))
        generatedModules.push(entryPath);
    }
  };
  collectGeneratedModules(generatedDir);
  for (const filePath of generatedModules) {
    let content = fs.readFileSync(filePath, "utf8");
    content = content.replace(
      /from '@microsoft\/dynwinrt'/g,
      `from 'file://${absRuntime}'`,
    );
    content = content.replace(
      /require\(['"]@microsoft\/dynwinrt['"]\)/g,
      `require('${absRuntime}')`,
    );
    fs.writeFileSync(filePath, content);
  }

  // Import runtime and init
  const runtime = await import(`file://${absRuntime}`);
  runtime.roInitialize(1);

  // Load specs
  const data: SpecFile = JSON.parse(fs.readFileSync(specsPath, "utf8"));
  const specs = data.specs.filter(
    (s) => (s.langs || ["py", "ts"]).includes("ts") && !s.skip_reason,
  );

  const results: SpecResult[] = [];
  let passed = 0;
  let failed = 0;

  for (const spec of specs) {
    const r = await runSpec(spec, generatedDir, runtime, absRuntime);
    results.push(r);
    if (r.pass) {
      passed++;
      console.log(`  PASS ${r.id}`);
    } else {
      failed++;
      const err =
        r.error ||
        r.checks
          .filter((c) => !c.pass)
          .map((c) => c.error)
          .join("; ");
      console.log(`  FAIL ${r.id}: ${err}`);
    }
  }

  console.log(`\n  TypeScript: ${passed} passed, ${failed} failed`);

  const output = {
    language: "ts",
    total: results.length,
    passed,
    failed,
    results,
  };

  if (outputPath) {
    fs.writeFileSync(outputPath, JSON.stringify(output, null, 2));
  }

  process.exit(failed > 0 ? 1 : 0);
}

if (
  process.argv[1] &&
  path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  main().catch((e) => {
    console.error("Runner error:", e);
    process.exit(2);
  });
}
