// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Regression tests for Issue #182 (JS interface implementation helper deduplication,
//! compact unsupported stubs, size budget) and bundler-safe WinRT CJS root barrels.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_metadata::{
    MethodAttributes, MethodCallAttributes, MethodImplAttributes, ParamAttributes, Signature, Type,
    TypeAttributes, Value, writer,
};

static NEXT: AtomicU64 = AtomicU64::new(0);
const NS: &str = "Tests.DedupBudget";

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "dynwinrt-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn add_iid(file: &mut writer::File, def: writer::HasAttribute, id: u32) {
    let attr = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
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
        writer::MemberRefParent::TypeRef(attr),
    );
    file.Attribute(
        def,
        writer::AttributeType::MemberRef(ctor),
        &[
            Value::U32(id),
            Value::U16(0x4123),
            Value::U16(0x4a5b),
            Value::U8(0x90),
            Value::U8(0x11),
            Value::U8(1),
            Value::U8(2),
            Value::U8(3),
            Value::U8(4),
            Value::U8(5),
            Value::U8(6),
        ]
        .into_iter()
        .map(|v| (String::new(), v))
        .collect::<Vec<_>>(),
    );
}

fn build_multi_interface_winmd() -> Vec<u8> {
    let mut file = writer::File::new("DedupBudget");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    // 20 supported WinRT interfaces
    for i in 0u32..20 {
        let iface = file.TypeDef(
            NS,
            &format!("ISupported{i:02}"),
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        add_iid(&mut file, writer::HasAttribute::TypeDef(iface), 0x1000 + i);
        file.MethodDef(
            "Echo",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::String,
                types: vec![Type::I32],
            },
            method_flags,
            MethodImplAttributes::default(),
        );
        file.Param("value", 1, ParamAttributes::In);
    }

    // 10 unsupported WinRT interfaces (raw pointer parameter -> fail-closed stub)
    for i in 0u32..10 {
        let iface = file.TypeDef(
            NS,
            &format!("IUnsupported{i:02}"),
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        add_iid(&mut file, writer::HasAttribute::TypeDef(iface), 0x2000 + i);
        file.MethodDef(
            "RawOp",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![Type::PtrMut(Box::new(Type::I32), 1)],
            },
            method_flags,
            MethodImplAttributes::default(),
        );
        file.Param("ptr", 1, ParamAttributes::In);
    }

    file.into_stream()
}

#[test]
fn js_implementation_helpers_are_deduplicated_and_within_size_budget() {
    let tmp = TempDir::new("dedup-budget");
    let winmd = tmp.0.join("DedupBudget.winmd");
    let out = tmp.0.join("generated");
    fs::write(&winmd, build_multi_interface_winmd()).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args(["--namespace", NS, "--lang", "js", "--output"])
        .arg(&out)
        .output()
        .expect("spawn dynwinrt-codegen");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let lifetime_js = fs::read_to_string(out.join("lifetime.js")).unwrap();
    for helper in [
        "function implementationCheck(",
        "function implementationField(",
        "function implementationArray(",
        "function implementationReference(",
        "function implementationSync(",
        "function implementationHandler(",
        "function implementationCallable(",
        "function createImplementationDescriptor(",
        "function implementInterface(",
        "function fromImplementationOwner(",
    ] {
        assert!(
            lifetime_js.contains(helper),
            "missing {helper} in lifetime.js"
        );
    }

    let mut supported_bytes = 0usize;
    let mut unsupported_bytes = 0usize;
    let ns_dir = out.join("tests").join("dedup-budget");
    for i in 0..20 {
        let name = format!("ISupported{i:02}");
        let js = fs::read_to_string(ns_dir.join(format!("{name}.js"))).unwrap();
        supported_bytes += js.len();
        assert!(
            !js.contains("function __implementation"),
            "{name}.js must not emit inline implementation helpers:\n{js}"
        );
        // Single shared `impl` getter instead of per-helper boilerplate.
        assert!(
            js.contains("const __get_impl = () => __load_lifetime().impl;"),
            "{name}.js:\n{js}"
        );
        assert!(js.contains("__impl.handler("), "{name}.js:\n{js}");
        assert!(js.contains("(__get_impl()).implement("), "{name}.js:\n{js}");
    }

    for i in 0..10 {
        let name = format!("IUnsupported{i:02}");
        let js = fs::read_to_string(ns_dir.join(format!("{name}.js"))).unwrap();
        let dts = fs::read_to_string(ns_dir.join(format!("{name}.d.ts"))).unwrap();
        unsupported_bytes += js.len();
        assert_eq!(
            js.matches("throw new TypeError(").count(),
            1,
            "{name}.js should emit unsupported reason once:\n{js}"
        );
        assert!(
            js.contains(&format!(
                "static implement() {{ return {name}.implementation(); }}"
            )),
            "{name}.js:\n{js}"
        );
        assert!(
            dts.contains("/** @see implementation */"),
            "{name}.d.ts:\n{dts}"
        );
        assert!(
            dts.contains("static implementation(handlers: never): never;"),
            "{name}.d.ts:\n{dts}"
        );
        assert!(
            dts.contains("static implement(handlers: never, ...additional: never[]): never;"),
            "{name}.d.ts:\n{dts}"
        );
    }

    // Before #182 dedup, 20 supported interfaces exceeded 125 KB (>6.2 KB each).
    // With shared `impl` helpers in lifetime.js, 20 supported interfaces stay under 68 KB.
    assert!(
        supported_bytes < 68_000,
        "20 supported interfaces grew beyond size budget: {supported_bytes} bytes"
    );
    assert!(
        unsupported_bytes < 25_000,
        "10 unsupported interfaces grew beyond size budget: {unsupported_bytes} bytes"
    );

    // Verify bundler-safe static require literals in WinRT root index.js
    let index_js = fs::read_to_string(out.join("index.js")).unwrap();
    assert!(
        !index_js.contains("require(path)"),
        "WinRT index.js must not use dynamic require(path):\n{index_js}"
    );
    assert!(
        index_js.contains("() => require('./tests/dedup-budget/ISupported00.js')"),
        "WinRT index.js must use static require literals:\n{index_js}"
    );

    // Verify detached unsupported implement() and lazy root barrel runtime behavior in Node.
    let node_check = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const outDir = process.argv[1];
const runtime = {
  DynWinRtType: { registerInterface: () => ({ addMethod() { return this; } }), i32: () => ({}), hstring: () => ({}), interface: () => ({}), pointer: () => ({}) },
  DynWinRtMethodSig: class { addIn() { return this; } addOut() { return this; } },
  DynWinRtValue: class {},
  DynWinRtArray: class {},
  DynWinRtDelegate: class {},
  DynWinRtInterfacePlan: { create: () => ({}) },
  DynWinRtImplementation: class {},
  DynWinRtImplementationHandle: class {},
  WinGuid: { parse: (s) => s },
};
const origLoad = Module._load;
Module._load = function(request, parent, isMain) {
  if (request === '@microsoft/dynwinrt') return runtime;
  return origLoad.apply(this, arguments);
};
try {
  const barrel = require(path.join(outDir, 'index.js'));
  const Unsupported = barrel.IUnsupported00;
  const { implement, implementation } = Unsupported;
  let err1, err2;
  try { implementation(); } catch (e) { err1 = e; }
  try { implement(); } catch (e) { err2 = e; }
  assert(err1 instanceof TypeError);
  assert(err2 instanceof TypeError);
  assert.equal(err1.message, err2.message);
  assert.match(err1.message, /unsupported native type PtrMut/);
  assert.equal(barrel.ISupported00, require(path.join(outDir, 'tests/dedup-budget/ISupported00.js')).ISupported00);
  console.log('dedup-and-barrel-ok');
} finally {
  Module._load = origLoad;
}
"#;
    let node_out = Command::new("node")
        .args(["-e", node_check])
        .arg(&out)
        .output()
        .expect("run node");
    assert!(
        node_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&node_out.stdout),
        String::from_utf8_lossy(&node_out.stderr)
    );
    assert!(String::from_utf8_lossy(&node_out.stdout).contains("dedup-and-barrel-ok"));
}
