// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end codegen, strict TypeScript (`tsc --noEmit --strict`), and live
//! Windows runtime tests for W6-1 JS/TS High-Level WinRT Ergonomics:
//! 1. Dynamic runtime-class auto-projection (`Object` + unsealed base classes,
//!    `_runtime_classes.js`, multi-pass incremental + collisions, pruned-file
//!    fallback, `static from`, and `--raw-object-returns` opt-out)
//! 2. Unambiguous `WinRtAutoBoxable` on `Object` inputs with deterministic
//!    temporary cleanup and `(string)`/`(string[])`/`(number)` vs `(Object)`
//!    overload dispatch safety
//! 3. `.unbox(options?)` on `DynWinRtValue` and generated `IPropertyValue` +
//!    `unboxObject(WinRtObject)` identity preservation
//! 4. `WinRtObject` / `@deprecated DynWinRtObject` + variadic null-safe
//!    `releaseProjected(...values)`
//! 5. Flattened `IVector<T>` onto `IObservableVector<T>` and `IMap<K, V>` onto
//!    `IObservableMap<K, V>` (preserving `.asVector()` / `.asMap()`)
//! 6. Event registration overloads (`on<Event>` / `once<Event>`)
//! 7. Non-enumerable reverse name lookup on non-`[Flags]` enums (including
//!    duplicates and negative values) with closed literal-union `.d.ts`

use crate::support;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use dynwinrt_codegen::codegen::javascript::JavaScriptProjectionContext;
use dynwinrt_codegen::codegen::projected::{
    AsyncKind, JsArgumentKind, JsArrayElementKind, ProjectedClass, ProjectedFile,
    ProjectedIidConst, ProjectedImport, ProjectedMember, ProjectedMethod, ProjectedParam,
};
use dynwinrt_codegen::codegen::{project, render_dts, render_js};
use dynwinrt_codegen::meta::{
    InterfaceMeta, MethodMeta, PIID_IMAP, PIID_IOBSERVABLE_MAP, PIID_IOBSERVABLE_VECTOR,
    PIID_IVECTOR, ParamDirection, ParamMeta,
};
use dynwinrt_codegen::types::{EnumMember, TypeMeta};
use windows_metadata::{
    MethodAttributes, MethodCallAttributes, MethodImplAttributes, Signature, Type, TypeAttributes,
    Value, writer,
};

fn workspace_root() -> PathBuf {
    support::repo_root()
}

fn require_js_runtime() -> bool {
    std::env::var_os("DYNWINRT_REQUIRE_JS_RUNTIME")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn add_guid(file: &mut writer::File, target: writer::HasAttribute, id: u32) {
    let guid = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
    let ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![
                Type::U32,
                Type::U16,
                Type::U16,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
                Type::U8,
            ],
        },
        writer::MemberRefParent::TypeRef(guid),
    );
    file.Attribute(
        target,
        writer::AttributeType::MemberRef(ctor),
        &[
            Value::U32(id),
            Value::U16(0x6100),
            Value::U16(0x4000),
            Value::U8(0x80),
            Value::U8(0x10),
            Value::U8(0),
            Value::U8(0),
            Value::U8(0),
            Value::U8(0),
            Value::U8(0),
            Value::U8(1),
        ]
        .into_iter()
        .map(|v| (String::new(), v))
        .collect::<Vec<_>>(),
    );
}

pub(super) fn add_default_attr(file: &mut writer::File, target: writer::HasAttribute) {
    let attr = file.TypeRef("Windows.Foundation.Metadata", "DefaultAttribute");
    let ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![],
        },
        writer::MemberRefParent::TypeRef(attr),
    );
    file.Attribute(target, writer::AttributeType::MemberRef(ctor), &[]);
}

/// Build a synthetic WinMD with:
/// - `Contoso.Ui.BaseElement` (unsealed, default interface `IBaseElement`)
/// - `Contoso.Ui.DerivedPanel` (unsealed, extends `BaseElement`, default interface `IDerivedPanel`)
/// - `Contoso.Ui.SealedLeaf` (sealed, extends `System.Object`, default interface `ISealedLeaf`)
/// - `Contoso.Ui.OtherThing` (sealed, extends `System.Object`, default interface `IOtherThing`)
/// - `Contoso.Ui.Host` (sealed, methods returning `Object`, `BaseElement`, `SealedLeaf`, `Object[]`, `BaseElement[]`)
fn build_hierarchy_winmd() -> Vec<u8> {
    let mut file = writer::File::new("Wave6Hierarchy");
    let ns = "Contoso.Ui";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    // IBaseElement
    let ibase = file.TypeDef(
        ns,
        "IBaseElement",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ibase), 0x1001);
    file.MethodDef(
        "get_Tag",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::String,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );

    // IDerivedPanel
    let iderived = file.TypeDef(
        ns,
        "IDerivedPanel",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(iderived), 0x1002);
    file.MethodDef(
        "get_Orientation",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );

    // ISealedLeaf
    let isealed = file.TypeDef(
        ns,
        "ISealedLeaf",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(isealed), 0x1003);
    file.MethodDef(
        "get_Value",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );

    // IOtherThing
    let iother = file.TypeDef(
        ns,
        "IOtherThing",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(iother), 0x1004);
    file.MethodDef(
        "get_Label",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::String,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );

    // IHost
    let ihost = file.TypeDef(ns, "IHost", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(ihost), 0x1005);
    file.MethodDef(
        "LoadObject",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Object,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "GetElement",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "BaseElement"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "GetLeaf",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "SealedLeaf"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "GetObjects",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Array(Box::new(Type::Object)),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "GetElements",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Array(Box::new(Type::named(ns, "BaseElement"))),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );

    // Unsealed BaseElement
    let base_cls = file.TypeDef(
        ns,
        "BaseElement",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::WindowsRuntime,
    );
    let base_impl = file.InterfaceImpl(base_cls, &Type::named(ns, "IBaseElement"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(base_impl));

    // Unsealed DerivedPanel extends BaseElement
    let derived_cls = file.TypeDef(
        ns,
        "DerivedPanel",
        writer::TypeDefOrRef::TypeDef(base_cls),
        TypeAttributes::Public | TypeAttributes::WindowsRuntime,
    );
    let derived_impl = file.InterfaceImpl(derived_cls, &Type::named(ns, "IDerivedPanel"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(derived_impl));

    // Sealed SealedLeaf
    let sealed_cls = file.TypeDef(
        ns,
        "SealedLeaf",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let sealed_impl = file.InterfaceImpl(sealed_cls, &Type::named(ns, "ISealedLeaf"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(sealed_impl));

    // Sealed OtherThing
    let other_cls = file.TypeDef(
        ns,
        "OtherThing",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let other_impl = file.InterfaceImpl(other_cls, &Type::named(ns, "IOtherThing"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(other_impl));

    // Sealed Host
    let host_cls = file.TypeDef(
        ns,
        "Host",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let host_impl = file.InterfaceImpl(host_cls, &Type::named(ns, "IHost"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(host_impl));

    file.into_stream()
}

#[test]
fn w6_1_auto_projection_unsealed_subclasses_pruned_fallback_and_raw_opt_out() {
    let tmp = support::TempDir::new("w6-1-auto-proj");
    let winmd = tmp.path().join("Wave6Hierarchy.winmd");
    fs::write(&winmd, build_hierarchy_winmd()).unwrap();

    // 1. Default generation: auto-projection enabled for Object and unsealed BaseElement, skipped for SealedLeaf.
    let out = tmp.path().join("gen");
    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args(["--namespace", "Contoso.Ui", "--lang", "js", "--output"])
        .arg(&out)
        .output()
        .expect("run dynwinrt-codegen");
    assert!(
        status.status.success(),
        "codegen failed:\n{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let registry = fs::read_to_string(out.join("_runtime_classes.js")).unwrap();
    assert!(
        registry.contains(
            "__register(\"Contoso.Ui.DerivedPanel\", () => require(\"./contoso/ui/DerivedPanel.js\").DerivedPanel, [\"Contoso.Ui.BaseElement\"])"
        ),
        "registry must include DerivedPanel with BaseElement ancestor:\n{registry}"
    );
    assert!(
        registry.contains(
            "__register(\"Contoso.Ui.SealedLeaf\", () => require(\"./contoso/ui/SealedLeaf.js\").SealedLeaf);"
        ),
        "registry must include SealedLeaf:\n{registry}"
    );

    let host_js = fs::read_to_string(out.join("contoso/ui/Host.js")).unwrap();
    let host_dts = fs::read_to_string(out.join("contoso/ui/Host.d.ts")).unwrap();
    let leaf_js = fs::read_to_string(out.join("contoso/ui/SealedLeaf.js")).unwrap();

    // Sealed class without Object returns does NOT pull in _runtime_classes.js!
    assert!(
        !leaf_js.contains("_runtime_classes.js"),
        "sealed leaf module must not import _runtime_classes.js:\n{leaf_js}"
    );
    // Host uses projectOwnedObject for Object returns, projectOwnedClass for unsealed BaseElement,
    // and direct SealedLeaf._fromNativeExact for sealed SealedLeaf.
    assert!(host_js.contains("projectOwnedObject"), "{host_js}");
    assert!(host_js.contains("projectOwnedClass"), "{host_js}");
    assert!(
        host_js.contains("(__get_SealedLeaf())._fromNativeExact("),
        "sealed class return must bypass projectOwnedClass and use _fromNativeExact:\n{host_js}"
    );
    assert!(
        host_js.contains("\"Contoso.Ui.BaseElement\""),
        "unsealed BaseElement return must pass its full runtime class name:\n{host_js}"
    );
    assert!(
        host_dts.contains("loadObject(): WinRtObject | DynWinRtValue | null;"),
        "{host_dts}"
    );
    assert!(
        host_dts.contains("getObjects(): Array<WinRtObject | DynWinRtValue | null>;"),
        "{host_dts}"
    );

    // 2. Strict tsc check: `host.loadObject() as DerivedPanel` compiles with ZERO `as unknown as`,
    //    while `host.loadObject() as number` is still rejected!
    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&out);
        fs::write(
            out.join("consumer.ts"),
            r#"import { BaseElement, DerivedPanel, Host, SealedLeaf } from './index.js';
declare const host: Host;
const panel = host.loadObject() as DerivedPanel;
const orient: number = panel.orientation;
const tag: string = panel.tag;
const elem = host.getElement() as DerivedPanel;
const fromPanel: DerivedPanel = DerivedPanel.from(elem);
const leaf: SealedLeaf = host.getLeaf();
// @ts-expect-error Invalid cast from WinRtObject | DynWinRtValue | null to number is rejected.
const badNum = host.loadObject() as number;
void [orient, tag, fromPanel, leaf, badNum];
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, &out);
    }

    // 3. Execute live mock Node tests against the real emitted Host.js + _runtime_classes.js + lifetime.js:
    //    - Object return auto-projects DerivedPanel, consumes temp handle, tracks in ProjectedLifetimeScope
    //    - Object return leaves boxed IPropertyValue / unknown class as raw DynWinRtValue
    //    - Unsealed BaseElement return auto-projects DerivedPanel (subclass!)
    //    - Unsealed BaseElement return ignores non-subclass OtherThing (falls back to BaseElement)
    //    - Failed QI on DerivedPanel does NOT destroy raw handle and falls back to BaseElement
    //    - Deleted/pruned module on disk falls back cleanly without crashing
    let mock_pkg = out.join("node_modules/@microsoft/dynwinrt");
    fs::create_dir_all(&mock_pkg).unwrap();
    fs::write(
        mock_pkg.join("package.json"),
        r#"{"name":"@microsoft/dynwinrt","main":"index.js"}"#,
    )
    .unwrap();
    crate::mock_winrt_support(&mock_pkg, false);
    fs::write(
        mock_pkg.join("index.js"),
        r#"
'use strict';
let nextReturn = null;
let nextArray = [];
class MockGuid {
  constructor(s) { this.s = s; }
  static parse(s) { return new MockGuid(s); }
}
class MockVal {
  constructor(rcName, supportedIids, tag = 'val') {
    this._rcName = rcName;
    this._iids = new Set(supportedIids || []);
    this.tag = tag;
    this.released = 0;
  }
  isNull() { return this.tag === 'null'; }
  getRuntimeClassName() { return this._rcName; }
  cast(iid) {
    if (!this._iids.has(iid.s)) throw new Error('E_NOINTERFACE: ' + iid.s);
    return new MockVal(this._rcName, [...this._iids], this.tag + ':cast:' + iid.s);
  }
  release() { this.released += 1; }
  static nullValue() { return new MockVal(null, [], 'null'); }
}
const sig = { addIn() { return this; }, addOut() { return this; } };
module.exports = {
  __setReturn(v) { nextReturn = v; },
  __setArray(a) { nextArray = a; },
  MockVal,
  WinGuid: MockGuid,
  DynWinRtMethodSig: function() { return sig; },
  DynWinRtValue: MockVal,
  DynWinRtArray: {},
  DynWinRtDelegate: {},
  DynWinRtType: {
    object() { return 'obj'; },
    hstring() { return 'str'; },
    i32() { return 'i32'; },
    interface(g) { return g; },
    runtimeClass(n, d) { return { n, d }; },
    arrayType(e) { return ['arr', e]; },
    registerInterface() {
      return {
        addMethod() { return this; },
        method(slot) {
          return {
            invoke() {
              if (slot === 9 || slot === 10) return { arrayValues: () => nextArray.slice(), release() {} };
              return nextReturn;
            },
          };
        },
      };
    },
  },
};
"#,
    )
    .unwrap();

    let node_script = r#"
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const rt = require('@microsoft/dynwinrt');
const { BaseElement, DerivedPanel, Host, OtherThing, SealedLeaf, createProjectedLifetimeScope, releaseProjected } = require('./index.js');

const IID_BASE = '00001001-6100-4000-8010-000000000001';
const IID_DERIVED = '00001002-6100-4000-8010-000000000001';
const IID_LEAF = '00001003-6100-4000-8010-000000000001';
const IID_OTHER = '00001004-6100-4000-8010-000000000001';

const host = Object.assign(Object.create(Host.prototype), { _obj: new rt.MockVal('Contoso.Ui.Host', ['00001005-6100-4000-8010-000000000001']) });

const scope = createProjectedLifetimeScope();
try {
  // 1. Object return -> concrete DerivedPanel, temp raw handle consumed, projected wrapper tracked!
  const rawPanel = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
  rt.__setReturn(rawPanel);
  const loaded = host.loadObject();
  assert.ok(loaded instanceof DerivedPanel, 'loadObject must auto-project to DerivedPanel');
  assert.equal(rawPanel.released, 1, 'temporary raw Object handle must be released');
  assert.equal(loaded._obj.released, 0);

  // 2. Object return -> boxed IPropertyValue stays raw DynWinRtValue!
  const boxedPv = new rt.MockVal('Windows.Foundation.IPropertyValue', []);
  rt.__setReturn(boxedPv);
  const loadedPv = host.loadObject();
  assert.equal(loadedPv, boxedPv);
  assert.equal(boxedPv.released, 0);

  // 3. Unsealed BaseElement return -> DerivedPanel subclass!
  const rawElemPanel = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
  rt.__setReturn(rawElemPanel);
  const elem = host.getElement();
  assert.ok(elem instanceof DerivedPanel, 'unsealed BaseElement return must project to DerivedPanel');
  assert.equal(rawElemPanel.released, 1);

  // 4. Unsealed BaseElement return whose runtime class name is UNRELATED (OtherThing)
  //    must NOT project to OtherThing; must fall back to BaseElement!
  const spoofed = new rt.MockVal('Contoso.Ui.OtherThing', [IID_BASE, IID_OTHER]);
  rt.__setReturn(spoofed);
  const elemSpoofed = host.getElement();
  assert.ok(elemSpoofed instanceof BaseElement, 'unrelated runtime class must fall back to BaseElement');
  assert.equal(elemSpoofed instanceof OtherThing, false);
  assert.equal(spoofed.released, 1);

  // 5. Failed QI on DerivedPanel must NOT consume raw handle before falling back to BaseElement!
  const badQi = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE]);
  rt.__setReturn(badQi);
  const elemFallback = host.getElement();
  assert.ok(elemFallback instanceof BaseElement, 'failed subclass QI must fall back cleanly to BaseElement');
  assert.equal(badQi.released, 1);

  // 6. Object[] and BaseElement[] arrays auto-project each element!
  const arrPanel = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
  const arrPv = new rt.MockVal('Windows.Foundation.IPropertyValue', []);
  rt.__setArray([arrPanel, arrPv, rt.MockVal.nullValue()]);
  const objs = host.getObjects();
  assert.ok(objs[0] instanceof DerivedPanel);
  assert.equal(arrPanel.released, 1);
  assert.equal(objs[1], arrPv);
  assert.equal(objs[2], null);

  // 7. Pruned/deleted class file on disk falls back cleanly to raw DynWinRtValue without throwing!
  const otherPath = path.join(process.cwd(), 'contoso', 'ui', 'OtherThing.js');
  delete require.cache[require.resolve(otherPath)];
  fs.unlinkSync(otherPath);
  const prunedObj = new rt.MockVal('Contoso.Ui.OtherThing', [IID_OTHER]);
  rt.__setReturn(prunedObj);
  const fallbackPruned = host.loadObject();
  assert.equal(fallbackPruned, prunedObj, 'pruned module must fall back cleanly to raw DynWinRtValue');
  assert.equal(prunedObj.released, 0);

  // 8. SealedLeaf.from borrows input without consuming it.
  const leafRaw = new rt.MockVal('Contoso.Ui.SealedLeaf', [IID_LEAF]);
  const leafFrom = SealedLeaf.from(leafRaw);
  assert.ok(leafFrom instanceof SealedLeaf);
  assert.equal(leafRaw.released, 0);
  releaseProjected(leafFrom, null, undefined, leafRaw);
  assert.equal(leafFrom._obj.released, 1);
  assert.equal(leafRaw.released, 1);
} finally {
  scope.dispose();
}
console.log('w6-1-hierarchy-ok');
"#;
    let node_out = Command::new("node")
        .args(["-e", node_script])
        .current_dir(&out)
        .output()
        .expect("run node");
    assert!(
        node_out.status.success(),
        "Hierarchy auto-projection test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&node_out.stdout),
        String::from_utf8_lossy(&node_out.stderr)
    );
    assert!(String::from_utf8_lossy(&node_out.stdout).contains("w6-1-hierarchy-ok"));

    // 9. Reverse Object handoff via projectDelegateValues + projectBorrowedObject releases source strictly ONCE.
    let reverse_script = r#"
'use strict';
const assert = require('node:assert/strict');
const rt = require('@microsoft/dynwinrt');
const lifetime = require('./lifetime.js');
const { projectBorrowedObject, projectBorrowedClass } = require('./_runtime_classes.js');
const { BaseElement, DerivedPanel } = require('./index.js');

const IID_BASE = '00001001-6100-4000-8010-000000000001';
const IID_DERIVED = '00001002-6100-4000-8010-000000000001';

const rawObj = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
const rawBase = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
const projected = lifetime.impl.project(
  rt.MockVal,
  [rawObj, rawBase],
  [0, 1],
  [],
  (vals, own) => [
    own(vals[0], v => projectBorrowedObject(v), true),
    own(vals[1], v => projectBorrowedClass(v, 'Contoso.Ui.BaseElement', BaseElement), true),
  ],
);
assert.ok(projected[0] instanceof DerivedPanel);
assert.ok(projected[1] instanceof DerivedPanel);
assert.equal(rawObj.released, 1, 'reverse Object carrier must be released strictly once');
assert.equal(rawBase.released, 1, 'reverse unsealed class carrier must be released strictly once');
assert.equal(projected[0]._obj.released, 0);
assert.equal(projected[1]._obj.released, 0);
lifetime.releaseProjected(projected[0], projected[1]);
assert.equal(projected[0]._obj.released, 1);
assert.equal(projected[1]._obj.released, 1);
console.log('w6-1-reverse-single-release-ok');
"#;
    let rev_out = Command::new("node")
        .args(["-e", reverse_script])
        .current_dir(&out)
        .output()
        .expect("run node reverse single-release check");
    assert!(
        rev_out.status.success(),
        "Reverse single-release check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&rev_out.stdout),
        String::from_utf8_lossy(&rev_out.stderr)
    );
    assert!(String::from_utf8_lossy(&rev_out.stdout).contains("w6-1-reverse-single-release-ok"));

    // 4. --raw-object-returns opt-out reverts Object returns to raw DynWinRtValue | null
    //    and rejects --lang py.
    let out_raw = tmp.path().join("gen-raw");
    let raw_status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Ui",
            "--lang",
            "js",
            "--raw-object-returns",
            "--output",
        ])
        .arg(&out_raw)
        .output()
        .expect("run dynwinrt-codegen --raw-object-returns");
    assert!(
        raw_status.status.success(),
        "{}",
        String::from_utf8_lossy(&raw_status.stderr)
    );
    let raw_host_dts = fs::read_to_string(out_raw.join("contoso/ui/Host.d.ts")).unwrap();
    let raw_host_js = fs::read_to_string(out_raw.join("contoso/ui/Host.js")).unwrap();
    assert!(
        raw_host_dts.contains("loadObject(): DynWinRtValue | null;"),
        "{raw_host_dts}"
    );
    assert!(
        raw_host_dts.contains("getObjects(): Array<DynWinRtValue | null>;"),
        "{raw_host_dts}"
    );
    assert!(
        !raw_host_js.contains("projectOwnedObject"),
        "--raw-object-returns must not call projectOwnedObject:\n{raw_host_js}"
    );
    assert!(
        !raw_host_js.contains("projectOwnedClass"),
        "--raw-object-returns must also disable unsealed base-class auto-downcasting:\n{raw_host_js}"
    );
    assert!(
        raw_host_js.contains("(__get_BaseElement())._fromNative("),
        "--raw-object-returns must wrap unsealed BaseElement directly via BaseElement._fromNative:\n{raw_host_js}"
    );

    // Both --lang js and --lang py accept --raw-object-returns with a deprecation warning.
    let py_raw = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--winmd",
            winmd.to_str().unwrap(),
            "--namespace",
            "Contoso.Ui",
            "--lang",
            "py",
            "--raw-object-returns",
            "--output",
            tmp.path().join("gen-py-raw").to_str().unwrap(),
        ])
        .output()
        .expect("run dynwinrt-codegen --lang py --raw-object-returns");
    assert!(
        py_raw.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&py_raw.stderr)
    );
    assert!(String::from_utf8_lossy(&py_raw.stderr).contains("--raw-object-returns is deprecated"));
}

#[test]
fn w6_1_overload_dispatch_prefers_concrete_types_over_winrt_auto_boxable() {
    // Same-arity overloads:
    //   1) put(value: Object) vs put(value: string) vs put(value: number)
    //   2) putList(value: Object) vs putList(value: string[])
    let make_method =
        |name: &str, param_name: &str, ts_type: &str, kind: JsArgumentKind, slot: usize| {
            ProjectedMethod {
                name: name.into(),
                doc: None,
                params: vec![ProjectedParam {
                    name: param_name.into(),
                    ts_type: ts_type.into(),
                    optional: false,
                    delegate_wrap: None,
                }],
                argument_kinds: vec![Some(kind)],
                return_type: "string".into(),
                async_kind: AsyncKind::None,
                is_static: false,
                invoke_expr: String::new(),
                sync_return_expr: Some(format!(
                    "_ITest.method({slot}).invoke(this._obj, [{param_name}])"
                )),
                async_convert_v: None,
                progress_convert: None,
                is_void: false,
                array_return_expr: None,
                delegate_wraps: vec![],
                js_only: false,
                overload_of: None,
                target_cast_iid: None,
            }
        };
    let file = ProjectedFile {
        name: "OverloadHost".into(),
        flags_helper: String::new(),
        imports: vec![
            ProjectedImport {
                symbols: vec![
                    "DynWinRtType".into(),
                    "DynWinRtMethodSig".into(),
                    "DynWinRtValue".into(),
                    "DynWinRtArray".into(),
                    "WinGuid".into(),
                ],
                from: "@microsoft/dynwinrt".into(),
                runtime_only: false,
                dts_only: false,
                is_runtime_package: true,
            },
            ProjectedImport {
                symbols: vec!["WinRtAutoBoxable".into()],
                from: "@microsoft/dynwinrt".into(),
                runtime_only: false,
                dts_only: true,
                is_runtime_package: true,
            },
        ],
        iid_consts: vec![ProjectedIidConst {
            name: "IID_OverloadHost".into(),
            rhs_expr: "WinGuid.parse('11111111-2222-3333-4444-555555555555')".into(),
            ts_type: "WinGuid".into(),
            exported: true,
        }],
        registrations: vec![],
        structs: vec![],
        classes: vec![ProjectedClass {
            name: "OverloadHost".into(),
            doc: None,
            members: vec![
                // Deliberately put BoxableObject FIRST to prove both runtime and .d.ts
                // route concrete types ahead of Object!
                ProjectedMember::Method(make_method(
                    "put",
                    "obj",
                    "WinRtAutoBoxable",
                    JsArgumentKind::BoxableObject,
                    6,
                )),
                ProjectedMember::Method(make_method(
                    "put",
                    "text",
                    "string",
                    JsArgumentKind::String,
                    7,
                )),
                ProjectedMember::Method(make_method(
                    "put",
                    "num",
                    "number",
                    JsArgumentKind::Number,
                    8,
                )),
                ProjectedMember::Method(make_method(
                    "putList",
                    "obj",
                    "WinRtAutoBoxable",
                    JsArgumentKind::BoxableObject,
                    9,
                )),
                ProjectedMember::Method(make_method(
                    "putList",
                    "items",
                    "string[]",
                    JsArgumentKind::Array(JsArrayElementKind::String),
                    10,
                )),
            ],
            required_ifaces: vec![],
            static_accessors: vec![],
            factory_bindings: vec![],
            is_closable: false,
            composable: None,
            runtime_class_registration: None,
            writable_props: None,
            shared_mixins: vec![],
            mixin_delegated_members: Default::default(),
        }],
        enums: vec![],
        ifaces: vec![],
        delegates: vec![],
        needs_unwrap_helper: false,
        needs_activation_factory: false,
    };

    let js = render_js::render(&file);
    let dts = render_dts::render(&file);

    // .d.ts must declare concrete overloads BEFORE WinRtAutoBoxable!
    let pos_str = dts.find("put(text: string)").expect("string overload");
    let pos_num = dts.find("put(num: number)").expect("number overload");
    let pos_obj = dts
        .find("put(obj: WinRtAutoBoxable)")
        .expect("object overload");
    assert!(pos_str < pos_obj && pos_num < pos_obj, "{dts}");

    let pos_arr = dts
        .find("putList(items: string[])")
        .expect("array overload");
    let pos_list_obj = dts
        .find("putList(obj: WinRtAutoBoxable)")
        .expect("list object overload");
    assert!(pos_arr < pos_list_obj, "{dts}");

    // Runtime dispatch verification in Node
    let script = format!(
        r#"
'use strict';
const assert = require('node:assert/strict');
class MockArr {{}}
const runtime = {{
  WinGuid: {{ parse: s => s }},
  DynWinRtType: {{}},
  DynWinRtMethodSig: function() {{}},
  DynWinRtValue: class {{}},
  DynWinRtArray: MockArr,
}};
const _ITest = {{
  method(slot) {{ return {{ invoke(_o, [arg]) {{ return slot + ':' + typeof arg; }} }}; }},
}};
const exportsObj = {{}};
new Function('exports', 'require', '_ITest', {})(exportsObj, () => runtime, _ITest);
const host = Object.assign(Object.create(exportsObj.OverloadHost.prototype), {{ _obj: {{}} }});
assert.equal(host.put('hello'), '7:string');
assert.equal(host.put(42), '8:number');
assert.equal(host.put(true), '6:boolean');
assert.equal(host.put(null), '6:object');
assert.equal(host.put(new Date()), '6:object');
assert.equal(host.putList(['a', 'b']), '10:object');
assert.equal(host.putList([]), '10:object');
assert.equal(host.putList(Object.assign(['a'], {{ every: () => false }})), '10:object');
assert.equal(host.putList(new MockArr()), '10:object');
assert.equal(host.putList([true]), '9:object');
assert.equal(host.putList([new Date()]), '9:object');
assert.equal(host.putList(new Int32Array([1, 2])), '9:object');
assert.equal(host.putList('single-string'), '9:string');
assert.equal(host.putList(true), '9:boolean');
console.log('w6-1-overloads-ok');
"#,
        serde_json::to_string(&js).unwrap()
    );
    let out = Command::new("node")
        .args(["-e", &script])
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("w6-1-overloads-ok"));

    // Constructor overloads: (string[]) vs (Object) must also share element-aware matching.
    let ctor_class = dynwinrt_codegen::meta::ClassMeta {
        name: "ArrayOrObjCtor".into(),
        namespace: "Contoso.Ctors".into(),
        full_name: "Contoso.Ctors.ArrayOrObjCtor".into(),
        is_sealed: true,
        default_interface: Some(InterfaceMeta {
            name: "IArrayOrObjCtor".into(),
            namespace: "Contoso.Ctors".into(),
            iid: "11111111-2222-3333-4444-555555555556".into(),
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IArrayOrObjCtorFactory".into(),
            namespace: "Contoso.Ctors".into(),
            iid: "11111111-2222-3333-4444-555555555557".into(),
            methods: vec![
                MethodMeta {
                    name: "CreateFromObject".into(),
                    raw_name: "CreateFromObject".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(TypeMeta::RuntimeClass {
                        namespace: "Contoso.Ctors".into(),
                        name: "ArrayOrObjCtor".into(),
                        default_interface: None,
                    }),
                    ..Default::default()
                },
                MethodMeta {
                    name: "CreateFromStrings".into(),
                    raw_name: "CreateFromStrings".into(),
                    vtable_index: 7,
                    params: vec![ParamMeta {
                        name: "items".into(),
                        typ: TypeMeta::Array(Box::new(TypeMeta::String)),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(TypeMeta::RuntimeClass {
                        namespace: "Contoso.Ctors".into(),
                        name: "ArrayOrObjCtor".into(),
                        default_interface: None,
                    }),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        constructors: vec![dynwinrt_codegen::meta::ConstructorMeta {
            kind: dynwinrt_codegen::meta::ConstructorKind::FactoryActivation,
            factory_interface: Some(dynwinrt_codegen::types::TypeRef {
                namespace: "Contoso.Ctors".into(),
                name: "IArrayOrObjCtorFactory".into(),
                kind: dynwinrt_codegen::types::TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };
    let ctor_proj = project::project_class(
        &JavaScriptProjectionContext::default(),
        &ctor_class,
        &HashSet::from(["ArrayOrObjCtor".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let ctor_js = render_js::render(&ctor_proj);
    assert!(
        ctor_js.contains("Array.isArray(args[0]) && Array.prototype.every.call(args[0], _e => typeof _e === 'string')"),
        "constructor string[] overload competing with Object must use intrinsic element-aware matching:\n{ctor_js}"
    );
    let ctor_script = format!(
        r#"
'use strict';
const assert = require('node:assert/strict');
class MockVal {{
  constructor(tag) {{ this.tag = tag; }}
  isNull() {{ return false; }}
  cast() {{ return this; }}
  release() {{}}
  static nullValue() {{ return new MockVal('null'); }}
  static activationFactory() {{ return new MockVal('af'); }}
}}
class MockArr {{
  constructor(items) {{ this.items = items; }}
  toValue() {{ return new MockVal('arr:' + JSON.stringify(this.items)); }}
  static fromStringValues(items) {{ return new MockArr(items); }}
}}
const runtime = {{
  WinGuid: {{ parse: s => s }},
  DynWinRtMethodSig: function() {{ return {{ addIn() {{ return this; }}, addOut() {{ return this; }} }}; }},
  DynWinRtValue: MockVal,
  DynWinRtArray: MockArr,
  toWinrtObject(v) {{ return new MockVal('boxed:' + JSON.stringify(v)); }},
  DynWinRtType: {{
    object() {{ return 'obj'; }},
    hstring() {{ return 'str'; }},
    arrayType(e) {{ return ['arr', e]; }},
    runtimeClass(n, d) {{ return [n, d]; }},
    registerInterface() {{
      return {{
        addMethod() {{ return this; }},
        method(slot) {{ return {{ invoke(_o, [arg]) {{ return new MockVal('slot' + slot + ':' + arg.tag); }} }}; }},
      }};
    }},
  }},
}};
const lifetime = {{
  impl: {{ tempValue: array => array.toValue() }},
  withActivationFactory(Value, name, iid, fn) {{ return fn(Value.activationFactory(name).cast(iid)); }},
  bindFactoryMethodHandle(at, name, iid, withFactory) {{
    return slot => ({{ invokeObj: arg => withFactory(o => at(slot).invokeObj(o, arg)), invoke: args => withFactory(o => at(slot).invoke(o, args)) }});
  }},
  bindMethodHandle(m) {{ return {{ invoke: (o, a) => m.invoke(o, a), invokeObj: (o, a) => m.invoke(o, [a]) }}; }},
  withOwnedInputs(fn) {{ return fn(() => {{}}); }},
  boxOwnedObject(toWinrtObject, DynWinRtValue, value, own) {{ return toWinrtObject(value); }},
  castProjectedValueOwned(v) {{ return v; }},
  castProjectedValueBorrowed(v) {{ return v; }},
  trackProjectedValue(v) {{ return v; }},
}};
const exportsObj = {{}};
new Function('exports', 'require', {})(exportsObj, (p) => p.includes('lifetime') ? lifetime : runtime);
const C = exportsObj.ArrayOrObjCtor;
assert.ok(new C(['a', 'b'])._obj.tag.startsWith('slot7:arr:'));
assert.ok(new C([])._obj.tag.startsWith('slot7:arr:'));
assert.ok(new C(Object.assign(['a'], {{ every: () => false }}))._obj.tag.startsWith('slot7:arr:'));
assert.ok(new C([true])._obj.tag.startsWith('slot6:boxed:'));
assert.ok(new C(new Int32Array([1, 2]))._obj.tag.startsWith('slot6:boxed:'));
console.log('w6-1-ctor-overloads-ok');
"#,
        serde_json::to_string(&ctor_js).unwrap()
    );
    let ctor_out = Command::new("node")
        .args(["-e", &ctor_script])
        .output()
        .expect("run node ctor overload test");
    assert!(
        ctor_out.status.success(),
        "Constructor overload test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&ctor_out.stdout),
        String::from_utf8_lossy(&ctor_out.stderr)
    );
    assert!(String::from_utf8_lossy(&ctor_out.stdout).contains("w6-1-ctor-overloads-ok"));
}

#[test]
fn w6_1_enum_reverse_lookup_handles_duplicates_negatives_and_flags() {
    let closed = TypeMeta::Enum {
        namespace: "Contoso.Security".into(),
        name: "VerifierAvailability".into(),
        underlying: Box::new(TypeMeta::I32),
        members: vec![
            EnumMember {
                name: "Unknown".into(),
                value: -1,
                doc: None,
            },
            EnumMember {
                name: "Infinity".into(), // TS treats Infinity as a numeric property name (TS2411 under index signature)
                value: 0,
                doc: None,
            },
            EnumMember {
                name: "Ready".into(),
                value: 0, // duplicate value: first-declaration-wins ('Infinity')
                doc: None,
            },
            EnumMember {
                name: "DeviceNotPresent".into(),
                value: 1,
                doc: None,
            },
        ],
        is_flags: false,
        doc: None,
        deprecated: None,
    };
    let flags = TypeMeta::Enum {
        namespace: "Contoso.Security".into(),
        name: "AccessMask".into(),
        underlying: Box::new(TypeMeta::U32),
        members: vec![
            EnumMember {
                name: "None".into(),
                value: 0,
                doc: None,
            },
            EnumMember {
                name: "Read".into(),
                value: 1,
                doc: None,
            },
            EnumMember {
                name: "Write".into(),
                value: 2,
                doc: None,
            },
        ],
        is_flags: true,
        doc: None,
        deprecated: None,
    };

    let closed_proj = project::project_enum(&closed).unwrap();
    let flags_proj = project::project_enum(&flags).unwrap();
    let closed_js = render_js::render(&closed_proj);
    let closed_dts = render_dts::render(&closed_proj);
    let flags_js = render_js::render(&flags_proj);
    let flags_dts = render_dts::render(&flags_proj);

    // Closed enum .d.ts deduplicates 0 and emits exact literal reverse keys (no index signature, avoiding TS2411 on Infinity).
    assert!(
        closed_dts.contains("export type VerifierAvailability = -1 | 0 | 1;"),
        "{closed_dts}"
    );
    assert!(
        closed_dts.contains("readonly '-1': 'Unknown';"),
        "{closed_dts}"
    );
    assert!(
        closed_dts.contains("readonly 0: 'Infinity';"),
        "{closed_dts}"
    );
    assert!(
        closed_dts.contains("readonly 1: 'DeviceNotPresent';"),
        "{closed_dts}"
    );
    assert!(
        !closed_dts.contains("[value: number]: string"),
        "closed enum must not emit numeric index signature:\n{closed_dts}"
    );
    assert!(
        !flags_dts.contains("readonly 0:"),
        "flags enum must not emit reverse keys:\n{flags_dts}"
    );

    // Runtime verification in Node: non-enumerable reverse props, duplicate safety, negative values, frozen.
    let node_script = format!(
        r#"
'use strict';
const assert = require('node:assert/strict');
const closedMod = {{}};
const flagsMod = {{}};
new Function('exports', {})(closedMod);
new Function('exports', {})(flagsMod);
const V = closedMod.VerifierAvailability;
const F = flagsMod.AccessMask;

assert.equal(Object.isFrozen(V), true);
assert.equal(V[-1], 'Unknown');
assert.equal(V[0], 'Infinity'); // first-declaration-wins for duplicate value 0
assert.equal(V[V.Ready], 'Infinity');
assert.equal(V[1], 'DeviceNotPresent');
assert.equal(V[999], undefined);
assert.deepEqual(Object.keys(V), ['Unknown', 'Infinity', 'Ready', 'DeviceNotPresent']);
assert.deepEqual(Object.entries(V), [['Unknown', -1], ['Infinity', 0], ['Ready', 0], ['DeviceNotPresent', 1]]);
const forInKeys = [];
for (const k in V) forInKeys.push(k);
assert.deepEqual(forInKeys, ['Unknown', 'Infinity', 'Ready', 'DeviceNotPresent']);
assert.equal(Object.getOwnPropertyDescriptor(V, '0').enumerable, false);

// Flags enum must NOT have reverse lookup.
assert.equal(F[0], undefined);
assert.equal(F[1], undefined);
assert.deepEqual(Object.keys(F), ['None', 'Read', 'Write']);
console.log('w6-1-enums-ok');
"#,
        serde_json::to_string(&closed_js).unwrap(),
        serde_json::to_string(&flags_js).unwrap(),
    );
    let out = Command::new("node")
        .args(["-e", &node_script])
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("w6-1-enums-ok"));

    // Strict tsc check
    if let Some(tsc) = support::resolve_tsc() {
        let tmp = support::TempDir::new("w6-1-enums-tsc");
        fs::write(tmp.path().join("VerifierAvailability.d.ts"), &closed_dts).unwrap();
        fs::write(tmp.path().join("AccessMask.d.ts"), &flags_dts).unwrap();
        fs::write(
            tmp.path().join("consumer.ts"),
            r#"import { VerifierAvailability } from './VerifierAvailability.js';
import { AccessMask } from './AccessMask.js';
const a: VerifierAvailability = VerifierAvailability.Infinity;
const label: 'Unknown' | 'Infinity' | 'DeviceNotPresent' = VerifierAvailability[a];
const negLabel: 'Unknown' = VerifierAvailability[-1];
const combined: AccessMask = AccessMask.Read | AccessMask.Write;
// @ts-expect-error Closed enum rejects invalid reverse lookup keys.
const badReverse = VerifierAvailability[9999];
// @ts-expect-error Closed enum still rejects arbitrary numbers.
const badNum: VerifierAvailability = 42;
// @ts-expect-error Closed enum rejects strings (not widened by reverse keys).
const badStr: VerifierAvailability = 'Infinity';
void [label, negLabel, combined, badReverse, badNum, badStr];
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, tmp.path());
    }
}

#[test]
fn w6_1_variadic_null_safe_release_projected_and_observable_flattening() {
    // 1. Variadic null-safe releaseProjected() runtime tests (including partial-error release)
    let lifetime_js = dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS;
    let tmp = support::TempDir::new("w6-1-release-test");
    fs::write(tmp.path().join("lifetime.js"), lifetime_js).unwrap();
    let script_path = tmp.path().join("check_release.cjs");
    fs::write(
        &script_path,
        r#"
'use strict';
const assert = require('node:assert/strict');
const lifetime = require('./lifetime.js');

const scope = lifetime.createProjectedLifetimeScope();
const aRaw = { released: 0, release() { this.released += 1; } };
const bRaw = { released: 0, release() { this.released += 1; } };
const rawDirect = { released: 0, release() { this.released += 1; } };
lifetime.trackProjectedValue(aRaw, 'A');
lifetime.trackProjectedValue(bRaw, 'B');
lifetime.releaseProjected({ _obj: aRaw }, null, undefined, rawDirect, { _obj: bRaw });
assert.equal(aRaw.released, 1);
assert.equal(bRaw.released, 1);
assert.equal(rawDirect.released, 1);
// Already untracked so scope.dispose() does not double-release.
scope.dispose();
assert.equal(aRaw.released, 1);
assert.equal(bRaw.released, 1);

// Null/undefined alone is a clean no-op.
lifetime.releaseProjected(null, undefined);

// Invalid object still throws TypeError AND still releases subsequent valid wrappers!
const cRaw = { released: 0, release() { this.released += 1; } };
assert.throws(() => lifetime.releaseProjected({}, { _obj: cRaw }), TypeError);
assert.equal(cRaw.released, 1, 'remaining valid handles must still be released on error');

// Legacy toWinrtObject without Symbol.for('dynwinrt.toWinrtObjectWithOwnership') must fail closed
// rather than guessing ownership and releasing borrowed accessor/inherited _obj carriers.
class MockWinRtValue {
  constructor(tag) { this.tag = tag; this.released = 0; }
  release() { this.released += 1; }
  static nullValue() { return new MockWinRtValue('null'); }
}
const externalRaw = new MockWinRtValue('external');
let legacyCalls = 0;
const legacyToWinrtObject = (v) => {
  legacyCalls += 1;
  return v && v._obj instanceof MockWinRtValue ? v._obj : new MockWinRtValue('boxed');
};
// Borrowed direct DynWinRtValue, own data `_obj`, and null still work cleanly without calling legacyToWinrtObject.
lifetime.withOwnedInputs((own) => {
  assert.equal(lifetime.boxOwnedObject(legacyToWinrtObject, MockWinRtValue, externalRaw, own), externalRaw);
  assert.equal(lifetime.boxOwnedObject(legacyToWinrtObject, MockWinRtValue, { _obj: externalRaw }, own), externalRaw);
  const nullVal = lifetime.boxOwnedObject(legacyToWinrtObject, MockWinRtValue, null, own);
  assert.equal(nullVal.tag, 'null');
});
assert.equal(externalRaw.released, 0);
assert.equal(legacyCalls, 0);

// Accessor `_obj`, inherited `_obj`, and non-borrowed values fail closed and never release externalRaw.
const accessorCarrier = {};
Object.defineProperty(accessorCarrier, '_obj', { get() { return externalRaw; } });
const inheritedCarrier = Object.create({ _obj: externalRaw });
for (const candidate of [accessorCarrier, inheritedCarrier, 'hello', new Date()]) {
  assert.throws(
    () => lifetime.withOwnedInputs((own) => lifetime.boxOwnedObject(legacyToWinrtObject, MockWinRtValue, candidate, own)),
    { name: 'TypeError', message: /toWinrtObject ownership support/ },
  );
}
assert.equal(externalRaw.released, 0, 'fail-closed fallback must never release borrowed carrier');
assert.equal(legacyCalls, 0, 'fail-closed fallback must never invoke legacy toWinrtObject');
console.log('w6-1-release-ok');
"#,
    )
    .unwrap();
    let out = Command::new("node")
        .arg(&script_path)
        .current_dir(tmp.path())
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("w6-1-release-ok"));

    // 2. Flattened IVector<T> onto IObservableVector<T> and IMap<K, V> onto IObservableMap<K, V>
    let ivector_str = InterfaceMeta {
        name: "IVector_String".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: PIID_IVECTOR.into(),
        generic_piid: Some(PIID_IVECTOR.into()),
        generic_name: Some("IVector`1".into()),
        generic_args: vec![TypeMeta::String],
        methods: vec![
            MethodMeta {
                name: "GetAt".into(),
                raw_name: "GetAt".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "index".into(),
                    typ: TypeMeta::U32,
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
            MethodMeta {
                name: "get_Size".into(),
                raw_name: "get_Size".into(),
                vtable_index: 7,
                return_type: Some(TypeMeta::U32),
                is_property_getter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "Append".into(),
                raw_name: "Append".into(),
                vtable_index: 13,
                params: vec![ParamMeta {
                    name: "value".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let iobs_vec_str = InterfaceMeta {
        name: "IObservableVector_String".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: PIID_IOBSERVABLE_VECTOR.into(),
        generic_piid: Some(PIID_IOBSERVABLE_VECTOR.into()),
        generic_name: Some("IObservableVector`1".into()),
        generic_args: vec![TypeMeta::String],
        ..Default::default()
    };

    let imap_str_obj = InterfaceMeta {
        name: "IMap_String_Object".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: PIID_IMAP.into(),
        generic_piid: Some(PIID_IMAP.into()),
        generic_name: Some("IMap`2".into()),
        generic_args: vec![TypeMeta::String, TypeMeta::Object],
        methods: vec![
            MethodMeta {
                name: "Lookup".into(),
                raw_name: "Lookup".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::Object),
                ..Default::default()
            },
            MethodMeta {
                name: "get_Size".into(),
                raw_name: "get_Size".into(),
                vtable_index: 7,
                return_type: Some(TypeMeta::U32),
                is_property_getter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "HasKey".into(),
                raw_name: "HasKey".into(),
                vtable_index: 8,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            },
            MethodMeta {
                name: "Insert".into(),
                raw_name: "Insert".into(),
                vtable_index: 10,
                params: vec![
                    ParamMeta {
                        name: "key".into(),
                        typ: TypeMeta::String,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            },
            MethodMeta {
                name: "Remove".into(),
                raw_name: "Remove".into(),
                vtable_index: 11,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
            MethodMeta {
                name: "Clear".into(),
                raw_name: "Clear".into(),
                vtable_index: 12,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let iobs_map = InterfaceMeta {
        name: "IObservableMap_String_Object".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: PIID_IOBSERVABLE_MAP.into(),
        generic_piid: Some(PIID_IOBSERVABLE_MAP.into()),
        generic_name: Some("IObservableMap`2".into()),
        generic_args: vec![TypeMeta::String, TypeMeta::Object],
        ..Default::default()
    };

    let mut lookup = HashMap::new();
    lookup.insert(ivector_str.type_identity(), &ivector_str);
    lookup.insert(imap_str_obj.type_identity(), &imap_str_obj);
    let known = HashSet::from([
        "IObservableVector_String".into(),
        "IVector_String".into(),
        "IObservableMap_String_Object".into(),
        "IMap_String_Object".into(),
    ]);
    let ctx = JavaScriptProjectionContext::default();
    let vec_proj = project::project_interface_with_required(
        &ctx,
        &iobs_vec_str,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
        &lookup,
    );
    let vec_js = render_js::render(&vec_proj);
    let vec_dts = render_dts::render(&vec_proj);
    assert!(
        vec_dts.contains("append(value: string): void;"),
        "{vec_dts}"
    );
    assert!(
        vec_dts.contains("getAt(index: number): string;"),
        "{vec_dts}"
    );
    assert!(vec_dts.contains("get size(): number;"), "{vec_dts}");
    assert!(
        vec_dts.contains("[Symbol.iterator](): IterableIterator<string>;"),
        "{vec_dts}"
    );
    assert!(vec_dts.contains("asVector(): IVector_String;"), "{vec_dts}");
    assert!(
        vec_dts.contains("static create(items: string[]): IObservableVector_String;"),
        "flattened IObservableVector.create should return clean single-handle IObservableVector_String:\n{vec_dts}"
    );
    assert!(
        vec_js.contains("return IObservableVector_String._fromOwned(DynWinRtValue.createVector("),
        "{vec_js}"
    );

    let map_proj = project::project_interface_with_required(
        &ctx,
        &iobs_map,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
        &lookup,
    );
    let map_dts = render_dts::render(&map_proj);
    assert!(
        map_dts.contains("set(key: string, value: WinRtAutoBoxable): this;"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("get(key: string): WinRtObject | DynWinRtValue | null | undefined;"),
        "{map_dts}"
    );
    assert!(
        map_dts.contains(
            "[Symbol.iterator](): IterableIterator<[string, WinRtObject | DynWinRtValue | null]>;"
        ),
        "{map_dts}"
    );
    assert!(
        map_dts.contains("asMap(): IMap_String_Object;"),
        "{map_dts}"
    );
}

#[test]
fn w6_1_sdk_end_to_end_iproperty_value_events_and_live_windows_execution() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        eprintln!("Skipping: Windows.winmd not found");
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        eprintln!("Skipping: tsc not found");
        return;
    };

    let tmp = support::TempDir::new("w6-1-sdk-e2e");
    let dir = tmp.path();
    let targets = [
        "Windows.Foundation.Uri",
        "Windows.Foundation.PropertyValue",
        "Windows.Foundation.IPropertyValue",
        "Windows.Foundation.MemoryBuffer",
        "Windows.Foundation.Collections.PropertySet",
        "Windows.Globalization.Calendar",
        "Windows.Storage.StorageFile",
        "Windows.Media.Devices.FocusSettings",
    ]
    .join(",");
    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args(["--class-name", &targets, "--output"])
        .arg(dir)
        .output()
        .expect("run dynwinrt-codegen");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let pv = fs::read_to_string(dir.join("windows/foundation/PropertyValue.js")).unwrap();
    for name in [
        "createInt32",
        "createString",
        "createPointArray",
        "createInspectable",
        "createInspectableArray",
    ] {
        let body = pv
            .split_once(&format!("static {name}("))
            .unwrap()
            .1
            .split_once("\n    }")
            .unwrap()
            .0;
        if name.starts_with("createInspectable") {
            assert!(body.contains("projectOwnedObject"), "{name}: {body}");
        } else {
            assert!(
                !body.contains("projectOwnedObject")
                    && body.contains("isNull() ? null :")
                    && body.contains("trackProjectedValue"),
                "{name}: {body}"
            );
        }
    }

    // Verify IPropertyValue gets .unbox(), IMemoryBufferReference gets 2 overloads on onClosed
    let ipv_dts = fs::read_to_string(dir.join("windows/foundation/IPropertyValue.d.ts")).unwrap();
    assert!(
        ipv_dts.contains("unbox(options?: UnboxObjectOptions): WinRtUnboxedObject;"),
        "{ipv_dts}"
    );
    let memref_dts =
        fs::read_to_string(dir.join("windows/foundation/IMemoryBufferReference.d.ts")).unwrap();
    assert_eq!(
        memref_dts.matches("onClosed(handler:").count(),
        2,
        "onClosed must emit widened overload 1 + plain-callback overload 2:\n{memref_dts}"
    );
    let plain_sig = "onClosed(handler: (sender: IMemoryBufferReference, args: WinRtObject | DynWinRtValue | null) => void): () => void;";
    let widened_pos = memref_dts
        .find("onClosed(handler: ((sender: IMemoryBufferReference")
        .expect("widened overload");
    let plain_pos = memref_dts
        .find(plain_sig)
        .expect("clean plain callback overload");
    assert!(
        widened_pos < plain_pos,
        "plain callback overload must be last so Parameters<Obj['onEvent']> resolves cleanly:\n{memref_dts}"
    );

    // Strict TypeScript verification
    support::write_winrt_runtime_stub(dir);
    fs::write(
        dir.join("consumer.ts"),
        r#"import {
    DynWinRtObject,
    DynWinRtValue,
    PropertyType,
    WinRtObject,
    objectValueView,
    toWinrtObject,
    unboxObject,
} from '@microsoft/dynwinrt';
import {
    DayOfWeek,
    FileAttributes,
    IMemoryBufferReference,
    IPropertyValue,
    ManualFocusDistance,
    MemoryBuffer,
    PropertySet,
    PropertyValue,
    Uri,
    releaseProjected,
} from './index.js';

function verify(
    ps: PropertySet,
    uri: Uri,
    raw: DynWinRtValue,
    memRef: IMemoryBufferReference,
): void {
    // 1. Auto-projected Object returns cast cleanly without `as unknown as`
    const gotUri = ps.get('uri') as Uri;
    const host: string = gotUri.host;
    const fromUri: Uri = Uri.from(raw);

    // 2. WinRtAutoBoxable on Object inputs
    ps.set('title', 'hello');
    ps.set('enabled', true);
    ps.set('bytes', new Uint8Array([1, 2]));
    ps.set('uri', uri);
    // @ts-expect-error plain number rejected on Object input
    ps.set('badNum', 123);
    // @ts-expect-error plain bigint rejected on Object input
    ps.set('badBigInt', 123n);

    // 3. .unbox() on DynWinRtValue and generated IPropertyValue
    const u1 = raw.unbox();
    const u2 = raw.unbox({ preserveType: true });
    const ipv = IPropertyValue.from(raw);
    const u3 = ipv.unbox();
    const u4 = ipv.unbox({ preserveType: true });
    const u5 = unboxObject(uri);

    // 4. WinRtObject, @deprecated DynWinRtObject, variadic null-safe releaseProjected
    const wObj: WinRtObject = uri;
    const legacyObj: DynWinRtObject = wObj;
    releaseProjected(fromUri, ipv, null, undefined, raw, uri);
    // @ts-expect-error releaseProjected rejects plain object
    releaseProjected({});

    // 6. Event registration overloads (inline contextual typing + Parameters<...> + raw overload)
    const unsub1 = memRef.onClosed((sender, args) => {
        const cap: number = sender.capacity;
        void [cap, args];
    });
    const unsub2 = memRef.onClosed(raw);
    const unsub3 = memRef.onceClosed((sender, _args) => {
        const cap: number = sender.capacity;
        void cap;
    });
    type ClosedSender = Parameters<Parameters<IMemoryBufferReference['onClosed']>[0]>[0];
    type ClosedArgs = Parameters<Parameters<IMemoryBufferReference['onClosed']>[0]>[1];
    const checkSender: ClosedSender = memRef;
    const checkArgs: ClosedArgs = null;
    // @ts-expect-error wrong sender parameter type rejected
    memRef.onClosed((sender: number) => { void sender; });

    // 7. Non-flag enum reverse lookup (including Windows.Media.Devices.ManualFocusDistance with Infinity: 0) vs Flags enum
    const d: DayOfWeek = DayOfWeek.Wednesday;
    const dName: 'Sunday' | 'Monday' | 'Tuesday' | 'Wednesday' | 'Thursday' | 'Friday' | 'Saturday' = DayOfWeek[d];
    const mfd: ManualFocusDistance = ManualFocusDistance.Infinity;
    const mfdName: 'Infinity' | 'Hyperfocal' | 'Nearest' = ManualFocusDistance[mfd];
    // @ts-expect-error invalid reverse lookup key rejected on exact literal enum keys
    const badDayReverse = DayOfWeek[9999];
    const f: FileAttributes = FileAttributes.ReadOnly | FileAttributes.Archive;
    // @ts-expect-error closed enum rejects arbitrary number
    const badDay: DayOfWeek = 999;

    const view = objectValueView(ps);
    view.set('port', 443, PropertyType.UInt32);
    const boxed = toWinrtObject(443, PropertyType.UInt32);
    void [host, u1, u2, u3, u4, u5, legacyObj, unsub1, unsub2, unsub3, checkSender, checkArgs, dName, mfdName, badDayReverse, f, badDay, boxed, PropertyValue, MemoryBuffer];
}
void verify;
"#,
    )
    .unwrap();
    support::run_strict_tsc(&tsc, dir);

    // Live Windows execution against built bindings/js
    let js_pkg = workspace_root().join("bindings").join("js");
    if !js_pkg.join("dist").join("winrt.js").is_file() {
        assert!(
            !require_js_runtime(),
            "DYNWINRT_REQUIRE_JS_RUNTIME=1 but bindings/js/dist/winrt.js is missing"
        );
        return;
    }
    let scope_dir = dir.join("node_modules/@microsoft");
    let stub_dir = scope_dir.join("dynwinrt");
    let _ = fs::remove_dir_all(&stub_dir);
    fs::create_dir_all(&scope_dir).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&js_pkg, &stub_dir).unwrap();

    let live_script = r#"
'use strict';
const assert = require('node:assert/strict');
const { PropertyType, roInitialize, toWinrtObject, unboxObject } = require('@microsoft/dynwinrt');
const {
    DayOfWeek,
    FileAttributes,
    IPropertyValue,
    PropertySet,
    PropertyValue,
    Uri,
    createProjectedLifetimeScope,
    releaseProjected,
} = require('./index.js');

roInitialize(1);
const scope = createProjectedLifetimeScope();
try {
    // Auto-boxing + auto-projection + .unbox() on real Windows PropertySet & PropertyValue
    const ps = new PropertySet();
    const uri = new Uri('https://example.com/w6');
    ps.set('label', 'winrt-js');
    ps.set('active', true);
    ps.set('uri', uri);
    ps.set('port', toWinrtObject(8080, PropertyType.UInt32));

    const gotUri = ps.get('uri');
    assert.ok(gotUri instanceof Uri, 'PropertySet.get must auto-project Uri');
    assert.equal(gotUri.host, 'example.com');
    assert.equal(unboxObject(gotUri), gotUri);
    assert.equal(Uri.from(gotUri).host, 'example.com');

    const gotLabelRaw = ps.get('label');
    assert.equal(gotLabelRaw.unbox(), 'winrt-js');
    const gotActiveRaw = ps.get('active');
    assert.equal(gotActiveRaw.unbox(), true);

    const pvInt = PropertyValue.createInt32(42);
    assert.equal(pvInt.unbox(), 42);
    assert.ok(PropertyValue.createInspectable(uri) instanceof Uri);
    const nested = createProjectedLifetimeScope();
    const text = PropertyValue.createString('scoped');
    assert.equal(unboxObject(text), 'scoped');
    nested.dispose();
    assert.ok(text.isNull());
    const pvIface = IPropertyValue.from(pvInt);
    assert.equal(pvIface.unbox(), 42);
    assert.equal(pvIface.unbox({ preserveType: true }).propertyType, PropertyType.Int32);

    // Stateful `_obj` getter on a Date must be read strictly once (no TOCTOU)
    // and must NEVER release the external caller-owned Uri handle.
    let getterReads = 0;
    const statefulDate = new Date('2026-01-02T03:04:05.678Z');
    Object.defineProperty(statefulDate, '_obj', {
        get() {
            getterReads += 1;
            return getterReads === 1 ? undefined : uri._obj;
        },
        configurable: true,
    });
    ps.set('statefulDate', statefulDate);
    assert.equal(getterReads, 1);
    assert.equal(uri._obj.isNull(), false);
    assert.equal(uri.host, 'example.com');
    const gotDateRaw = ps.get('statefulDate');
    assert.equal(typeof gotDateRaw.unbox().universalTime, 'bigint');

    // Second insert where stateful getter returns uri._obj on read 1 must clone safely
    // and leave external uri._obj live after withOwnedInputs cleanup.
    ps.set('statefulUri', statefulDate);
    assert.equal(getterReads, 2);
    assert.equal(uri._obj.isNull(), false);
    assert.equal(uri.host, 'example.com');
    const gotStatefulUri = ps.get('statefulUri');
    assert.ok(gotStatefulUri instanceof Uri);
    assert.equal(gotStatefulUri.host, 'example.com');

    // Non-flag enum reverse lookup vs Flags enum
    assert.equal(DayOfWeek[DayOfWeek.Friday], 'Friday');
    assert.equal(Object.keys(DayOfWeek).includes('5'), false);
    assert.equal(FileAttributes[FileAttributes.ReadOnly], undefined);

    // Variadic null-safe releaseProjected
    releaseProjected(pvIface, null, undefined, pvInt, gotLabelRaw, gotActiveRaw, gotUri, gotDateRaw, gotStatefulUri);
} finally {
    scope.dispose();
}
console.log('w6-1-sdk-live-ok');
"#;
    let live_out = Command::new("node")
        .args(["-e", live_script])
        .current_dir(dir)
        .output()
        .expect("run live node test");
    assert!(
        live_out.status.success(),
        "W6-1 live Windows test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&live_out.stdout),
        String::from_utf8_lossy(&live_out.stderr)
    );
    assert!(String::from_utf8_lossy(&live_out.stdout).contains("w6-1-sdk-live-ok"));
}

#[test]
fn w6_1_runtime_classes_registry_handles_multipass_incremental_collision_disambiguation() {
    let build_widget_winmd = |ns: &str, iid: u32| -> Vec<u8> {
        let mut file = writer::File::new("CollisionWidget");
        let obj_ref = file.TypeRef("System", "Object");
        let iface = file.TypeDef(
            ns,
            "IWidget",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Abstract
                | TypeAttributes::Interface
                | TypeAttributes::WindowsRuntime,
        );
        add_guid(&mut file, writer::HasAttribute::TypeDef(iface), iid);
        file.MethodDef(
            "get_Id",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            MethodAttributes::Public
                | MethodAttributes::Virtual
                | MethodAttributes::Abstract
                | MethodAttributes::NewSlot,
            MethodImplAttributes::default(),
        );
        let cls = file.TypeDef(
            ns,
            "Widget",
            writer::TypeDefOrRef::TypeRef(obj_ref),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let imp = file.InterfaceImpl(cls, &Type::named(ns, "IWidget"));
        add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(imp));
        file.into_stream()
    };

    let tmp = support::TempDir::new("w6-1-multipass-collision");
    let alpha_winmd = tmp.path().join("Alpha.winmd");
    let beta_winmd = tmp.path().join("Beta.winmd");
    let out = tmp.path().join("gen");
    fs::write(&alpha_winmd, build_widget_winmd("Alpha", 0x7001)).unwrap();
    fs::write(&beta_winmd, build_widget_winmd("Beta", 0x7002)).unwrap();

    // Pass 1: Alpha.Widget only
    let p1 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&alpha_winmd)
        .args(["--namespace", "Alpha", "--lang", "js", "--output"])
        .arg(&out)
        .output()
        .expect("pass 1");
    assert!(
        p1.status.success(),
        "{}",
        String::from_utf8_lossy(&p1.stderr)
    );

    // Pass 2: Beta.Widget collides with retained Alpha.Widget!
    let p2 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&beta_winmd)
        .args(["--namespace", "Beta", "--lang", "js", "--output"])
        .arg(&out)
        .output()
        .expect("pass 2");
    assert!(
        p2.status.success(),
        "{}",
        String::from_utf8_lossy(&p2.stderr)
    );

    let registry = fs::read_to_string(out.join("_runtime_classes.js")).unwrap();
    assert!(
        registry.contains(
            "__register(\"Alpha.Widget\", () => require(\"./alpha/Widget.js\").AlphaWidget);"
        ),
        "retained Alpha.Widget must use disambiguated export in _runtime_classes.js:\n{registry}"
    );
    assert!(
        registry.contains(
            "__register(\"Beta.Widget\", () => require(\"./beta/Widget.js\").BetaWidget);"
        ),
        "new Beta.Widget must use disambiguated export in _runtime_classes.js:\n{registry}"
    );
}
