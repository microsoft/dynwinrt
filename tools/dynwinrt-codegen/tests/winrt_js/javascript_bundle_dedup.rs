// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end regression tests for P7b JS bundle deduplication:
//! - Shared standalone interface registrations (`_mIFoo`) and prototype mixins (`_castProto_IFoo`)
//! - Shared & local-only enum type descriptors (`_enumType_Foo`, signed I32 & unsigned U32 flags)
//! - Zero public API / `.d.ts` / barrel pollution
//! - CJS & ESM circular load-order safety (both Interface-first and Class-first)
//! - Fail-closed incremental generation against pre-P7b legacy modules lacking internal exports
//! - Strict `tsc --noEmit --strict` + esbuild ESM tree-shaking

use crate::support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_metadata::{
    FieldAttributes, MethodAttributes, MethodCallAttributes, MethodImplAttributes, ParamAttributes,
    Signature, Type, TypeAttributes, Value, writer,
};

const NS: &str = "Contoso.BundleDedup";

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
            Value::U8(0x22),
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

fn add_default_attr(file: &mut writer::File, target: writer::HasAttribute) {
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

fn add_flags_attr(file: &mut writer::File, target: writer::HasAttribute) {
    let attr = file.TypeRef("System", "FlagsAttribute");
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

fn add_enum(
    file: &mut writer::File,
    ns: &str,
    name: &str,
    unsigned_flags: bool,
    members: &[(&str, Value)],
) {
    let enum_base = file.TypeRef("System", "Enum");
    let def = file.TypeDef(
        ns,
        name,
        writer::TypeDefOrRef::TypeRef(enum_base),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    if unsigned_flags {
        add_flags_attr(file, writer::HasAttribute::TypeDef(def));
    }
    let underlying = if unsigned_flags { Type::U32 } else { Type::I32 };
    file.Field(
        "value__",
        &underlying,
        FieldAttributes::Public | FieldAttributes::SpecialName | FieldAttributes::RTSpecialName,
    );
    for (member_name, value) in members {
        let f = file.Field(
            member_name,
            &Type::named(ns, name),
            FieldAttributes::Public
                | FieldAttributes::Static
                | FieldAttributes::Literal
                | FieldAttributes::HasDefault,
        );
        file.Constant(writer::HasConstant::Field(f), value);
    }
}

/// Build a synthetic WinRT `.winmd` with:
/// - Closed signed I32 enum `Tone` (including negative value `-1`)
/// - Unsigned U32 flags enum `Caps` (including high-bit `0x80000000` and `0xffffffff`)
/// - Shared interface `ISharedControl` (4 methods, circularly referencing `AlphaControl`)
/// - Three subclasses `AlphaControl`, `BetaControl`, `GammaControl` all implementing `ISharedControl`
/// - Unrelated `UnusedLeaf` class (for ESM tree-shaking proof)
fn build_bundle_dedup_winmd(include_extra_class: bool) -> Vec<u8> {
    let mut file = writer::File::new("BundleDedup");
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    add_enum(
        &mut file,
        NS,
        "Tone",
        false,
        &[
            ("Muted", Value::I32(-1)),
            ("Normal", Value::I32(0)),
            ("Bright", Value::I32(1)),
        ],
    );
    add_enum(
        &mut file,
        NS,
        "Caps",
        true,
        &[
            ("None", Value::U32(0)),
            ("High", Value::U32(0x8000_0000)),
            ("All", Value::U32(0xffff_ffff)),
        ],
    );

    let tone_ty = Type::named(NS, "Tone");
    let caps_ty = Type::named(NS, "Caps");
    let alpha_ty = Type::named(NS, "AlphaControl");

    // Shared interface ISharedControl (4 methods -> eligible for both _m and _castProto)
    // References AlphaControl as a return type to create a genuine circular Class <-> Interface edge!
    let ishared = file.TypeDef(
        NS,
        "ISharedControl",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ishared), 0x5001);
    file.MethodDef(
        "get_Tone",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: tone_ty.clone(),
            types: vec![],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "put_Tone",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![tone_ty.clone()],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("value", 1, ParamAttributes::In);
    file.MethodDef(
        "get_Caps",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: caps_ty.clone(),
            types: vec![],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "put_Caps",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![caps_ty.clone()],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("value", 1, ParamAttributes::In);
    file.MethodDef(
        "FindPeer",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: alpha_ty,
            types: vec![tone_ty.clone(), caps_ty.clone()],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.Param("tone", 1, ParamAttributes::In);
    file.Param("caps", 2, ParamAttributes::In);

    for (idx, cls_name) in ["AlphaControl", "BetaControl", "GammaControl"]
        .into_iter()
        .enumerate()
    {
        let iface_name = format!("I{cls_name}");
        let idef = file.TypeDef(
            NS,
            &iface_name,
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        add_guid(
            &mut file,
            writer::HasAttribute::TypeDef(idef),
            0x5100 + idx as u32,
        );
        file.MethodDef(
            "get_Label",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::String,
                types: vec![],
            },
            method_flags | MethodAttributes::SpecialName,
            MethodImplAttributes::default(),
        );
        // Also use Tone & Caps on the class's own default interface so enum dedup is exercised directly.
        file.MethodDef(
            "Apply",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: caps_ty.clone(),
                types: vec![tone_ty.clone(), caps_ty.clone()],
            },
            method_flags,
            MethodImplAttributes::default(),
        );
        file.Param("tone", 1, ParamAttributes::In);
        file.Param("caps", 2, ParamAttributes::In);

        let cdef = file.TypeDef(
            NS,
            cls_name,
            writer::TypeDefOrRef::TypeRef(obj_ref),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let def_impl = file.InterfaceImpl(cdef, &Type::named(NS, &iface_name));
        add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(def_impl));
        file.InterfaceImpl(cdef, &Type::named(NS, "ISharedControl"));
    }

    // Unrelated class for tree-shaking verification
    let iunused = file.TypeDef(
        NS,
        "IUnusedLeaf",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(iunused), 0x5200);
    file.MethodDef(
        "get_Marker",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    let unused_cls = file.TypeDef(
        NS,
        "UnusedLeaf",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let unused_impl = file.InterfaceImpl(unused_cls, &Type::named(NS, "IUnusedLeaf"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(unused_impl));

    if include_extra_class {
        let idelta = file.TypeDef(
            NS,
            "IDeltaControl",
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        add_guid(&mut file, writer::HasAttribute::TypeDef(idelta), 0x5300);
        file.MethodDef(
            "get_Extra",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::String,
                types: vec![],
            },
            method_flags | MethodAttributes::SpecialName,
            MethodImplAttributes::default(),
        );
        file.MethodDef(
            "EchoTone",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: tone_ty,
                types: vec![caps_ty],
            },
            method_flags,
            MethodImplAttributes::default(),
        );
        file.Param("caps", 1, ParamAttributes::In);
        let delta_cls = file.TypeDef(
            NS,
            "DeltaControl",
            writer::TypeDefOrRef::TypeRef(obj_ref),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let delta_impl = file.InterfaceImpl(delta_cls, &Type::named(NS, "IDeltaControl"));
        add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(delta_impl));
        file.InterfaceImpl(delta_cls, &Type::named(NS, "ISharedControl"));
    }

    file.into_stream()
}

fn write_mock_runtime(out: &Path, is_esm: bool) {
    let mock_pkg = out.join("node_modules/@microsoft/dynwinrt");
    fs::create_dir_all(&mock_pkg).unwrap();
    if is_esm {
        fs::write(
            mock_pkg.join("package.json"),
            r#"{"name":"@microsoft/dynwinrt","type":"module","main":"index.js","exports":{".":"./index.js"}}"#,
        )
        .unwrap();
        fs::write(
            mock_pkg.join("index.js"),
            r#"
export const enumCalls = [];
export const registeredIfaces = [];
export class WinGuid {
  constructor(s) { this.s = s; }
  static parse(s) { return new WinGuid(s); }
}
export class DynWinRtValue {
  constructor(tag, val) { this.tag = tag; this.val = val; this.released = 0; }
  isNull() { return this.tag === 'null'; }
  cast(iid) { return new DynWinRtValue('cast:' + iid.s, this.val); }
  release() { this.released++; }
  toNumber() { return this.val; }
  toString() { return String(this.val); }
  static i32(v) { return new DynWinRtValue('i32', v); }
  static u32(v) { return new DynWinRtValue('u32', v); }
  static nullValue() { return new DynWinRtValue('null', null); }
}
export function DynWinRtMethodSig() {
  return { addIn() { return this; }, addOut() { return this; } };
}
export const DynWinRtArray = {};
export const DynWinRtDelegate = {};
export const DynWinRtDelegateMethod = {};
export const sameWinrtObject = (a, b) => (a?.isNull() ? null : a) === (b?.isNull() ? null : b);
export const DynWinRtInterfacePlan = { create: (...args) => ({ args }) };
export const DynWinRtImplementation = {};
export const DynWinRtImplementationHandle = {};
export const DynWinRtType = {
  i32() { return { kind: 'i32' }; },
  u32() { return { kind: 'u32' }; },
  hstring() { return { kind: 'hstring' }; },
  object() { return { kind: 'object' }; },
  interface(g) { return { kind: 'iface', g }; },
  runtimeClass(n, d) { return { kind: 'rc', n, d }; },
  enumType(name, names, values, backing) {
    const obj = { kind: 'enum', name, names, values, backing };
    enumCalls.push(obj);
    return obj;
  },
  registerInterface(name, iid) {
    registeredIfaces.push(name);
    return {
      addMethod() { return this; },
      method(slot) {
        return {
          getI32: () => -1,
          getI32OnIid: () => -1,
          getU32: () => 0x80000000,
          getU32OnIid: () => 0x80000000,
          setI32: (_o, v) => { globalThis.__lastSetI32 = v; },
          setU32: (_o, v) => { globalThis.__lastSetU32 = v; },
          getString: () => 'label:' + slot,
          invoke: (_o, args) => new DynWinRtValue('res', args.map(a => a.val).reduce((a, b) => a + b, 0)),
        };
      },
    };
  },
};
"#,
        )
        .unwrap();
    } else {
        fs::write(
            mock_pkg.join("package.json"),
            r#"{"name":"@microsoft/dynwinrt","main":"index.js"}"#,
        )
        .unwrap();
        fs::write(
            mock_pkg.join("index.js"),
            r#"
'use strict';
const enumCalls = [];
const registeredIfaces = [];
class WinGuid {
  constructor(s) { this.s = s; }
  static parse(s) { return new WinGuid(s); }
}
class DynWinRtValue {
  constructor(tag, val) { this.tag = tag; this.val = val; this.released = 0; }
  isNull() { return this.tag === 'null'; }
  cast(iid) { return new DynWinRtValue('cast:' + iid.s, this.val); }
  release() { this.released++; }
  toNumber() { return this.val; }
  toString() { return String(this.val); }
  static i32(v) { return new DynWinRtValue('i32', v); }
  static u32(v) { return new DynWinRtValue('u32', v); }
  static nullValue() { return new DynWinRtValue('null', null); }
}
function DynWinRtMethodSig() {
  return { addIn() { return this; }, addOut() { return this; } };
}
module.exports = {
  enumCalls,
  registeredIfaces,
  WinGuid,
  DynWinRtValue,
  DynWinRtMethodSig,
  DynWinRtArray: {},
  DynWinRtDelegate: {},
  DynWinRtDelegateMethod: {},
  sameWinrtObject: (a, b) => (a?.isNull() ? null : a) === (b?.isNull() ? null : b),
  DynWinRtInterfacePlan: { create: (...args) => ({ args }) },
  DynWinRtImplementation: {},
  DynWinRtImplementationHandle: {},
  DynWinRtType: {
    i32() { return { kind: 'i32' }; },
    u32() { return { kind: 'u32' }; },
    hstring() { return { kind: 'hstring' }; },
    object() { return { kind: 'object' }; },
    interface(g) { return { kind: 'iface', g }; },
    runtimeClass(n, d) { return { kind: 'rc', n, d }; },
    enumType(name, names, values, backing) {
      const obj = { kind: 'enum', name, names, values, backing };
      enumCalls.push(obj);
      return obj;
    },
    registerInterface(name, iid) {
      registeredIfaces.push(name);
      return {
        addMethod() { return this; },
        method(slot) {
          return {
            getI32: () => -1,
            getI32OnIid: () => -1,
            getU32: () => 0x80000000,
            getU32OnIid: () => 0x80000000,
            setI32: (_o, v) => { globalThis.__lastSetI32 = v; },
            setU32: (_o, v) => { globalThis.__lastSetU32 = v; },
            getString: () => 'label:' + slot,
            invoke: (_o, args) => new DynWinRtValue('res', args.map(a => a.val).reduce((a, b) => a + b, 0)),
          };
        },
      };
    },
  },
};
"#,
        )
        .unwrap();
    }
}

fn find_esbuild() -> Option<PathBuf> {
    let node_modules = support::repo_root().join("bindings/js/node_modules");
    for candidate in [
        node_modules.join("@esbuild/win32-x64/esbuild.exe"),
        node_modules.join("@esbuild/win32-arm64/esbuild.exe"),
        node_modules.join(".bin/esbuild.cmd"),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn assert_no_internal_leaks_in_public_surface(root: &Path) {
    let internal_markers = ["_mI", "_enumType_", "_castProto_", "installInterfaceMixin"];
    for barrel in ["index.js", "index.mjs", "index.proxy.js", "index.d.ts"] {
        let path = root.join(barrel);
        if path.is_file() {
            let content = fs::read_to_string(&path).unwrap();
            for marker in internal_markers {
                assert!(
                    !content.contains(marker),
                    "barrel `{barrel}` must never expose internal symbol `{marker}`:\n{content}"
                );
            }
        }
    }
    fn walk_dts(dir: &Path, markers: &[&str]) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|n| n == "node_modules") {
                continue;
            }
            if path.is_dir() {
                walk_dts(&path, markers);
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".d.ts"))
            {
                let content = fs::read_to_string(&path).unwrap();
                for marker in markers {
                    assert!(
                        !content.contains(marker),
                        "declaration `{}` must never expose internal symbol `{marker}`:\n{content}",
                        path.display()
                    );
                }
            }
        }
    }
    walk_dts(root, &internal_markers);
}

#[test]
fn shared_registrations_mixins_and_enum_dedup_work_in_cjs_and_esm_with_zero_tdz_and_strict_tsc() {
    let tmp = support::TempDir::new("bundle-dedup");
    let winmd = tmp.path().join("BundleDedup.winmd");
    fs::write(&winmd, build_bundle_dedup_winmd(false)).unwrap();

    for (format, is_esm) in [("cjs", false), ("esm", true)] {
        let out = tmp.path().join(format!("gen_{format}"));
        let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                NS,
                "--lang",
                "js",
                "--module-format",
                format,
                "--output",
            ])
            .arg(&out)
            .output()
            .expect("run dynwinrt-codegen");
        assert!(
            status.status.success(),
            "codegen ({format}) failed:\n{}\n{}",
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );

        assert_no_internal_leaks_in_public_surface(&out);

        let ns_dir = out.join("contoso/bundle-dedup");
        let tone_js = fs::read_to_string(ns_dir.join("Tone.js")).unwrap();
        let caps_js = fs::read_to_string(ns_dir.join("Caps.js")).unwrap();
        let ishared_js = fs::read_to_string(ns_dir.join("ISharedControl.js")).unwrap();
        let alpha_js = fs::read_to_string(ns_dir.join("AlphaControl.js")).unwrap();
        let beta_js = fs::read_to_string(ns_dir.join("BetaControl.js")).unwrap();

        // 1. Standalone enum modules remain pure leaf modules (ZERO runtime imports!)
        //    and export lazy `_enumType_<Name>(T)` with signed I32 / unsigned U32 backing.
        for (name, src) in [("Tone.js", &tone_js), ("Caps.js", &caps_js)] {
            assert!(
                !src.contains("require(") && !src.contains("import "),
                "{name} ({format}) must remain a pure zero-import leaf module:\n{src}"
            );
        }
        assert!(tone_js.contains("_enumType_Tone"), "{tone_js}");
        assert!(tone_js.contains("[-1, 0, 1])"), "{tone_js}");
        assert!(caps_js.contains("_enumType_Caps"), "{caps_js}");
        assert!(
            caps_js.contains("[0, 2147483648, 4294967295], T.u32())"),
            "{caps_js}"
        );

        // 2. Standalone interface exports `_mISharedControl` and `_castProto_ISharedControl`,
        //    and has ZERO inline `DynWinRtType.enumType(` calls.
        assert!(ishared_js.contains("_mISharedControl"), "{ishared_js}");
        assert!(
            ishared_js.contains("_castProto_ISharedControl"),
            "{ishared_js}"
        );
        assert!(
            !ishared_js.contains("DynWinRtType.enumType("),
            "ISharedControl.js ({format}) must reuse shared enum descriptors:\n{ishared_js}"
        );

        // 3. Subclasses do NOT re-emit ISharedControl's registration or inline enumType member lists!
        for (name, src) in [("AlphaControl.js", &alpha_js), ("BetaControl.js", &beta_js)] {
            assert!(
                !src.contains("\"ISharedControl\""),
                "{name} ({format}) must not re-register ISharedControl inline:\n{src}"
            );
            assert!(
                !src.contains("DynWinRtType.enumType("),
                "{name} ({format}) must reuse shared enum descriptors:\n{src}"
            );
            assert!(
                src.contains("_castProto_ISharedControl"),
                "{name} ({format}) must install _castProto_ISharedControl:\n{src}"
            );
        }

        // 4. Strict tsc verification (positive + negative) when tsc is available.
        if let Some(tsc) = support::resolve_tsc() {
            support::write_winrt_runtime_stub(&out);
            fs::write(
                out.join("consumer.mts"),
                r#"// @ts-expect-error Internal interface registration accessor must not be in .d.ts.
import { _mISharedControl } from './contoso/bundle-dedup/ISharedControl.js';
// @ts-expect-error Internal mixin helper must not be in .d.ts.
import { _castProto_ISharedControl } from './contoso/bundle-dedup/ISharedControl.js';
// @ts-expect-error Internal enum type descriptor must not be in .d.ts.
import { _enumType_Tone } from './contoso/bundle-dedup/Tone.js';
import { AlphaControl, BetaControl, Caps, ISharedControl, Tone } from './index.js';

declare const alpha: AlphaControl;
declare const beta: BetaControl;
const t: Tone = alpha.tone;
const c: Caps = beta.caps;
alpha.tone = Tone.Bright;
beta.caps = Caps.High;
const peer: AlphaControl | null = beta.findPeer(Tone.Muted, Caps.All);
const iface: ISharedControl = alpha.as(ISharedControl);
void [t, c, peer, iface, _mISharedControl, _castProto_ISharedControl, _enumType_Tone];
"#,
            )
            .unwrap();
            let tsconfig = serde_json::json!({
                "compilerOptions": {
                    "target": "ES2022",
                    "module": "NodeNext",
                    "moduleResolution": "NodeNext",
                    "strict": true,
                    "verbatimModuleSyntax": true,
                    "skipLibCheck": false,
                    "noEmit": true,
                    "types": []
                },
                "include": ["**/*.d.ts", "consumer.mts"],
                "exclude": ["node_modules"]
            });
            let cfg = out.join("tsconfig.json");
            fs::write(&cfg, serde_json::to_vec_pretty(&tsconfig).unwrap()).unwrap();
            let res = support::tsc_command(&tsc)
                .args(["--noEmit", "-p"])
                .arg(&cfg)
                .current_dir(&out)
                .output()
                .expect("run tsc");
            assert!(
                res.status.success(),
                "strict tsc ({format}) failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&res.stdout),
                String::from_utf8_lossy(&res.stderr)
            );
            let _ = fs::remove_dir_all(out.join("node_modules"));
        }

        // 5. Execute in Node.js under BOTH circular load orders (Interface-first AND Class-first)!
        write_mock_runtime(&out, is_esm);
        let orders = if is_esm {
            [
                // Interface imported first (triggers ESM circular DFS evaluating AlphaControl before ISharedControl!)
                r#"
import assert from 'node:assert/strict';
import * as rt from '@microsoft/dynwinrt';
import { ISharedControl } from './contoso/bundle-dedup/ISharedControl.js';
import { AlphaControl } from './contoso/bundle-dedup/AlphaControl.js';
import { BetaControl } from './contoso/bundle-dedup/BetaControl.js';
import { Tone } from './contoso/bundle-dedup/Tone.js';
import { Caps } from './contoso/bundle-dedup/Caps.js';

const a = AlphaControl._fromNativeExact(new rt.DynWinRtValue('alpha', 1));
const b = BetaControl._fromNativeExact(new rt.DynWinRtValue('beta', 2));
assert.equal(a.tone, Tone.Muted);
assert.equal(b.caps, Caps.High);
a.caps = -1; // signed bit pattern normalized to u32 0xffffffff
assert.equal(globalThis.__lastSetU32, 0xffffffff);
assert.equal(b.apply(Tone.Bright, Caps.High), 1 + 0x80000000);
assert.equal(rt.registeredIfaces.filter(x => x === 'ISharedControl').length, 1, 'ISharedControl must register once');
assert.equal(rt.enumCalls.filter(e => e.name === 'Contoso.BundleDedup.Tone').length, 1, 'Tone enumType must be constructed once');
assert.equal(rt.enumCalls.filter(e => e.name === 'Contoso.BundleDedup.Caps').length, 1, 'Caps enumType must be constructed once');
assert.equal(rt.enumCalls.find(e => e.name === 'Contoso.BundleDedup.Caps').backing.kind, 'u32');
const iface = new ISharedControl(new rt.DynWinRtValue('iface', 3));
assert.equal(iface.tone, -1);
"#,
                // Class imported first
                r#"
import assert from 'node:assert/strict';
import * as rt from '@microsoft/dynwinrt';
import { BetaControl } from './contoso/bundle-dedup/BetaControl.js';
import { AlphaControl } from './contoso/bundle-dedup/AlphaControl.js';
import { Tone, Caps } from './index.js';

const b = BetaControl._fromNativeExact(new rt.DynWinRtValue('beta', 2));
const a = AlphaControl._fromNativeExact(new rt.DynWinRtValue('alpha', 1));
assert.equal(b.tone, Tone.Muted);
assert.equal(a.caps, Caps.High);
assert.equal(rt.registeredIfaces.filter(x => x === 'ISharedControl').length, 1);
"#,
            ]
        } else {
            [
                // Interface required first
                r#"
'use strict';
const assert = require('node:assert/strict');
const rt = require('@microsoft/dynwinrt');
const { ISharedControl } = require('./contoso/bundle-dedup/ISharedControl.js');
const { AlphaControl } = require('./contoso/bundle-dedup/AlphaControl.js');
const { BetaControl } = require('./contoso/bundle-dedup/BetaControl.js');
const { Tone } = require('./contoso/bundle-dedup/Tone.js');
const { Caps } = require('./contoso/bundle-dedup/Caps.js');

const a = AlphaControl._fromNativeExact(new rt.DynWinRtValue('alpha', 1));
const b = BetaControl._fromNativeExact(new rt.DynWinRtValue('beta', 2));
assert.equal(a.tone, Tone.Muted);
assert.equal(b.caps, Caps.High);
a.caps = -1;
assert.equal(globalThis.__lastSetU32, 0xffffffff);
assert.equal(b.apply(Tone.Bright, Caps.High), 1 + 0x80000000);
assert.equal(rt.registeredIfaces.filter(x => x === 'ISharedControl').length, 1, 'ISharedControl must register once');
assert.equal(rt.enumCalls.filter(e => e.name === 'Contoso.BundleDedup.Tone').length, 1, 'Tone enumType must be constructed once');
assert.equal(rt.enumCalls.filter(e => e.name === 'Contoso.BundleDedup.Caps').length, 1, 'Caps enumType must be constructed once');
assert.equal(rt.enumCalls.find(e => e.name === 'Contoso.BundleDedup.Caps').backing.kind, 'u32');
const iface = new ISharedControl(new rt.DynWinRtValue('iface', 3));
assert.equal(iface.tone, -1);
"#,
                // Class required first
                r#"
'use strict';
const assert = require('node:assert/strict');
const rt = require('@microsoft/dynwinrt');
const { BetaControl } = require('./contoso/bundle-dedup/BetaControl.js');
const { AlphaControl } = require('./contoso/bundle-dedup/AlphaControl.js');
const { Tone, Caps } = require('./index.js');

const b = BetaControl._fromNativeExact(new rt.DynWinRtValue('beta', 2));
const a = AlphaControl._fromNativeExact(new rt.DynWinRtValue('alpha', 1));
assert.equal(b.tone, Tone.Muted);
assert.equal(a.caps, Caps.High);
assert.equal(rt.registeredIfaces.filter(x => x === 'ISharedControl').length, 1);
"#,
            ]
        };

        for (order_idx, script) in orders.iter().enumerate() {
            let mut cmd = Command::new("node");
            if is_esm {
                cmd.arg("--input-type=module");
            }
            let run = cmd
                .args(["-e", script])
                .current_dir(&out)
                .output()
                .expect("run node");
            assert!(
                run.status.success(),
                "Node ({format}, order {order_idx}) failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            );
        }

        // 6. Real esbuild tree-shaking check on ESM output (unused UnusedLeaf must be shaken out,
        //    and Tone-only import must not even pull DynWinRtType!).
        if is_esm && let Some(esbuild) = find_esbuild() {
            let entry = tmp.path().join("entry_tone_only.mjs");
            let bundle = tmp.path().join("bundle_tone_only.mjs");
            let index_spec = out.join("index.js").to_string_lossy().replace('\\', "/");
            fs::write(
                &entry,
                format!(
                    "import {{ Tone, AlphaControl }} from '{index_spec}';\n\
                     console.log(Tone.Bright, typeof AlphaControl);\n"
                ),
            )
            .unwrap();
            let mut cmd = if esbuild
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("cmd"))
            {
                let mut c = Command::new("cmd");
                c.arg("/c").arg(&esbuild);
                c
            } else {
                Command::new(&esbuild)
            };
            let res = cmd
                .arg(&entry)
                .args([
                    "--bundle",
                    "--format=esm",
                    "--platform=node",
                    "--external:@microsoft/dynwinrt",
                    "--tree-shaking=true",
                ])
                .arg(format!("--outfile={}", bundle.display()))
                .output()
                .expect("run esbuild");
            assert!(
                res.status.success(),
                "esbuild failed:\n{}\n{}",
                String::from_utf8_lossy(&res.stdout),
                String::from_utf8_lossy(&res.stderr)
            );
            let bundled = fs::read_to_string(&bundle).unwrap();
            assert!(bundled.contains("AlphaControl"));
            assert!(
                !bundled.contains("UnusedLeaf"),
                "UnusedLeaf must be tree-shaken out:\n{bundled}"
            );
            assert!(
                !bundled.contains("GammaControl"),
                "GammaControl must be tree-shaken out:\n{bundled}"
            );
        }
    }
}

#[test]
fn incremental_generation_fails_closed_when_retained_interface_or_enum_is_not_reemitted() {
    let tmp = support::TempDir::new("bundle-dedup-incremental");
    let winmd1 = tmp.path().join("v1.winmd");
    let winmd2 = tmp.path().join("v2.winmd");
    fs::write(&winmd1, build_bundle_dedup_winmd(false)).unwrap();
    fs::write(&winmd2, build_bundle_dedup_winmd(true)).unwrap();
    let out = tmp.path().join("gen");

    // Step 1: Generate v1 namespace.
    let run1 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd1)
        .args(["--namespace", NS, "--lang", "js", "--output"])
        .arg(&out)
        .output()
        .expect("v1 codegen");
    assert!(
        run1.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run1.stdout),
        String::from_utf8_lossy(&run1.stderr)
    );

    // Step 2: Incrementally generate ONLY DeltaControl (which references ISharedControl, Tone, Caps).
    //         ISharedControl, Tone, and Caps ARE in DeltaControl's resolved dependency closure, so
    //         they are freshly emitted together with DeltaControl, guaranteeing consistent exports!
    let run2 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd2)
        .args([
            "--namespace",
            NS,
            "--class-name",
            "DeltaControl",
            "--lang",
            "js",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("v2 incremental codegen");
    assert!(
        run2.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run2.stdout),
        String::from_utf8_lossy(&run2.stderr)
    );

    // Step 3: Verify DeltaControl + previously-generated AlphaControl both execute cleanly in Node!
    write_mock_runtime(&out, false);
    let check = r#"
'use strict';
const assert = require('node:assert/strict');
const rt = require('@microsoft/dynwinrt');
const { AlphaControl, DeltaControl, Tone, Caps } = require('./index.js');
const a = AlphaControl._fromNativeExact(new rt.DynWinRtValue('alpha', 1));
const d = DeltaControl._fromNativeExact(new rt.DynWinRtValue('delta', 4));
assert.equal(a.tone, Tone.Muted);
assert.equal(d.tone, Tone.Muted);
assert.equal(d.caps, Caps.High);
assert.equal(d.echoTone(Caps.High), 0x80000000);
"#;
    let node = Command::new("node")
        .args(["-e", check])
        .current_dir(&out)
        .output()
        .expect("run node");
    assert!(
        node.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&node.stdout),
        String::from_utf8_lossy(&node.stderr)
    );
}

#[test]
fn unemitted_enums_and_retained_interfaces_deduplicate_locally_without_importing_missing_helpers() {
    use dynwinrt_codegen::codegen::{project, render_js};
    use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
    use dynwinrt_codegen::types::{EnumMember, TypeMeta};
    use std::collections::{HashMap, HashSet};

    let tone = TypeMeta::Enum {
        namespace: NS.into(),
        name: "Tone".into(),
        underlying: Box::new(TypeMeta::I32),
        members: vec![
            EnumMember {
                name: "Muted".into(),
                value: -1,
                doc: None,
            },
            EnumMember {
                name: "Bright".into(),
                value: 1,
                doc: None,
            },
        ],
        is_flags: false,
        doc: None,
        deprecated: None,
    };
    let shared_iface = InterfaceMeta {
        namespace: NS.into(),
        name: "ILegacyShared".into(),
        iid: "00005555-6100-4000-8022-000000000001".into(),
        methods: vec![
            MethodMeta {
                name: "get_A".into(),
                raw_name: "get_A".into(),
                vtable_index: 6,
                is_property_getter: true,
                return_type: Some(tone.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "put_A".into(),
                raw_name: "put_A".into(),
                vtable_index: 7,
                is_property_setter: true,
                params: vec![ParamMeta {
                    name: "value".into(),
                    typ: tone.clone(),
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
            MethodMeta {
                name: "Echo".into(),
                raw_name: "Echo".into(),
                vtable_index: 8,
                params: vec![ParamMeta {
                    name: "input".into(),
                    typ: tone.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(tone),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let class = ClassMeta {
        namespace: NS.into(),
        name: "LegacyConsumer".into(),
        full_name: format!("{NS}.LegacyConsumer"),
        is_sealed: true,
        required_interfaces: vec![shared_iface.clone()],
        ..Default::default()
    };

    // Context has NO shared_interface_registrations / NO shared_enum_types
    // (simulating an incremental run where ILegacyShared.js and Tone.js come
    // from an older output directory and are NOT emitted in this closure),
    // even though ILegacyShared's IID is in `shared_iids`!
    let ctx = Default::default();
    let known = HashSet::from([
        "Tone".into(),
        "ILegacyShared".into(),
        "LegacyConsumer".into(),
    ]);
    let shared_iids = HashSet::from([shared_iface.iid.clone()]);
    let projected = project::project_class(
        &ctx,
        &class,
        &known,
        &HashSet::new(),
        &shared_iids,
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);

    // Must fail closed: never import internal `_m*`, `_castProto_*`, or `_enumType_*`
    // from modules that were not emitted in this generation closure!
    assert!(!js.contains("_castProto_ILegacyShared"), "{js}");
    assert!(!js.contains("__get__mILegacyShared"), "{js}");
    assert!(!js.contains("_enumType_Tone"), "{js}");

    // Must still register ILegacyShared locally AND deduplicate the 4 inline
    // `DynWinRtType.enumType('Contoso.BundleDedup.Tone', ...)` sites to ONE!
    assert!(js.contains("registerInterface("), "{js}");
    assert_eq!(
        js.matches("DynWinRtType.enumType('Contoso.BundleDedup.Tone'")
            .count(),
        1,
        "repeated local-only enumType must be hoisted once per module:\n{js}"
    );
    assert!(js.contains("const _et_Tone = () =>"), "{js}");
}

#[test]
fn non_ascii_utf8_identifiers_and_jsdoc_with_repeated_descriptors_do_not_panic_and_parse_cleanly() {
    let tmp = support::TempDir::new("bundle-dedup-utf8");
    let winmd = tmp.path().join("Utf8Dedup.winmd");
    let xml = tmp.path().join("Utf8Dedup.xml");

    let ns = "Contoso.Utf8Dedup";
    let mut file = writer::File::new("Utf8Dedup");
    let obj_ref = file.TypeRef("System", "Object");
    let vt_ref = file.TypeRef("System", "ValueType");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    add_enum(
        &mut file,
        ns,
        "Tone",
        false,
        &[("Muted", Value::I32(-1)), ("Bright", Value::I32(1))],
    );
    add_enum(
        &mut file,
        ns,
        "Caps",
        true,
        &[("None", Value::U32(0)), ("High", Value::U32(0x8000_0000))],
    );

    // Struct with primitive fields (type names are ASCII per JS identity rules;
    // method names, parameter names, and JSDoc carry non-ASCII multi-byte UTF-8)
    let _pt = file.TypeDef(
        ns,
        "CafePoint",
        writer::TypeDefOrRef::TypeRef(vt_ref),
        TypeAttributes::Public
            | TypeAttributes::Sealed
            | TypeAttributes::SequentialLayout
            | TypeAttributes::WindowsRuntime,
    );
    file.Field("X", &Type::F64, FieldAttributes::Public);
    file.Field("Y", &Type::F64, FieldAttributes::Public);

    let tone_ty = Type::named(ns, "Tone");
    let caps_ty = Type::named(ns, "Caps");
    let pt_ty = Type::named(ns, "CafePoint");
    let cls_ty = Type::named(ns, "CafeControl");

    // Interface with accented and CJK method & parameter names repeating enum,
    // struct, and runtimeClass descriptors so both hoisters scan across multi-byte UTF-8.
    let icafe = file.TypeDef(
        ns,
        "ICafeControl",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(icafe), 0x6101);
    for mname in ["Applé", "Café", "Résultat", "日本語Op"] {
        file.MethodDef(
            mname,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: cls_ty.clone(),
                types: vec![tone_ty.clone(), caps_ty.clone(), pt_ty.clone()],
            },
            method_flags,
            MethodImplAttributes::default(),
        );
        file.Param("caféTone", 1, ParamAttributes::In);
        file.Param("caps", 2, ParamAttributes::In);
        file.Param("point", 3, ParamAttributes::In);
    }

    let cdef = file.TypeDef(
        ns,
        "CafeControl",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let def_impl = file.InterfaceImpl(cdef, &Type::named(ns, "ICafeControl"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(def_impl));

    fs::write(&winmd, file.into_stream()).unwrap();
    fs::write(
        &xml,
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<doc>
  <members>
    <member name="T:{ns}.CafeControl"><summary>Café control — テスト → non-ASCII JSDoc.</summary></member>
    <member name="M:{ns}.CafeControl.Applé({ns}.Tone,{ns}.Caps,{ns}.CafePoint)"><summary>Applé — résume 日本語.</summary></member>
  </members>
</doc>
"#
        ),
    )
    .unwrap();

    for format in ["cjs", "esm"] {
        let out = tmp.path().join(format!("gen_{format}"));
        let run = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                ns,
                "--lang",
                "js",
                "--module-format",
                format,
                "--output",
            ])
            .arg(&out)
            .output()
            .expect("run dynwinrt-codegen on UTF-8 WinMD");
        assert!(
            run.status.success(),
            "UTF-8 codegen ({format}) panicked or failed:\n{}\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );

        let ns_dir = out.join("contoso/utf8-dedup");
        let cafe_js = fs::read_to_string(ns_dir.join("CafeControl.js")).unwrap();
        let icafe_js = fs::read_to_string(ns_dir.join("ICafeControl.js")).unwrap();
        assert!(!cafe_js.contains("__DWRT_REF__"), "{cafe_js}");
        assert!(!icafe_js.contains("__DWRT_REF__"), "{icafe_js}");
        assert!(cafe_js.contains("applé("), "{cafe_js}");
        assert!(cafe_js.contains("café("), "{cafe_js}");
        assert!(cafe_js.contains("日本語Op("), "{cafe_js}");
        assert!(cafe_js.contains("Café control — テスト"), "{cafe_js}");
        assert!(icafe_js.contains("applé("), "{icafe_js}");
        // Verify repeated enum & signature descriptors were hoisted across the non-ASCII module!
        assert!(icafe_js.contains("const _et_Tone = () =>"), "{icafe_js}");
        assert!(
            icafe_js.contains("const _rt_CafeControl = () =>"),
            "{icafe_js}"
        );
        assert!(
            icafe_js.contains("const _st_CafePoint = () =>"),
            "{icafe_js}"
        );

        for entry in fs::read_dir(&ns_dir).unwrap().flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "js") {
                let check = Command::new("node")
                    .arg("--check")
                    .arg(&p)
                    .output()
                    .expect("run node --check");
                assert!(
                    check.status.success(),
                    "node --check ({format}) failed on {}:\n{}",
                    p.display(),
                    String::from_utf8_lossy(&check.stderr)
                );
            }
        }
    }
}

#[test]
fn class_named_dunder_lg_avoids_duplicate_cjs_lazy_helper_declaration() {
    let tmp = support::TempDir::new("bundle-dedup-dunder-lg");
    let winmd = tmp.path().join("DunderLg.winmd");

    let ns = "Contoso.DunderLg";
    let mut file = writer::File::new("DunderLg");
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    // Two distinct sibling classes (`PeerA`, `PeerB`) so `__lg.js` has >= 2
    // single-symbol lazy sibling imports and triggers the lazy-getter helper!
    for (idx, peer) in ["PeerA", "PeerB"].into_iter().enumerate() {
        let ipeer = file.TypeDef(
            ns,
            &format!("I{peer}"),
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        add_guid(
            &mut file,
            writer::HasAttribute::TypeDef(ipeer),
            0x7100 + idx as u32,
        );
        file.MethodDef(
            "get_Id",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            method_flags | MethodAttributes::SpecialName,
            MethodImplAttributes::default(),
        );
        let pcls = file.TypeDef(
            ns,
            peer,
            writer::TypeDefOrRef::TypeRef(obj_ref),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let pimp = file.InterfaceImpl(pcls, &Type::named(ns, &format!("I{peer}")));
        add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(pimp));
    }

    let ilg = file.TypeDef(ns, "I__lg", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(ilg), 0x7200);
    file.MethodDef(
        "GetA",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "PeerA"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "GetB",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "PeerB"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    let lg_cls = file.TypeDef(
        ns,
        "__lg",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let lg_imp = file.InterfaceImpl(lg_cls, &Type::named(ns, "I__lg"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(lg_imp));

    fs::write(&winmd, file.into_stream()).unwrap();
    let out = tmp.path().join("gen_cjs");
    let run = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args(["--namespace", ns, "--lang", "js", "--output"])
        .arg(&out)
        .output()
        .expect("run dynwinrt-codegen on __lg class");
    assert!(
        run.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let lg_js_path = out.join("contoso/dunder-lg/__lg.js");
    let lg_js = fs::read_to_string(&lg_js_path).unwrap();
    assert!(
        !lg_js.contains("const __lg ="),
        "__lg.js must not emit conflicting `const __lg =`:\n{lg_js}"
    );
    assert!(
        lg_js.contains("const __lg1 ="),
        "__lg.js should emit non-colliding lazy helper `const __lg1 =`:\n{lg_js}"
    );

    let check = Command::new("node")
        .arg("--check")
        .arg(&lg_js_path)
        .output()
        .expect("run node --check on __lg.js");
    assert!(
        check.status.success(),
        "node --check failed on __lg.js:\n{}\n{lg_js}",
        String::from_utf8_lossy(&check.stderr)
    );

    write_mock_runtime(&out, false);
    let smoke = Command::new("node")
        .args([
            "-e",
            "const assert = require('node:assert/strict'); \
             const { __lg } = require('./contoso/dunder-lg/__lg.js'); \
             assert.equal(typeof __lg, 'function');",
        ])
        .current_dir(&out)
        .output()
        .expect("run node smoke on __lg.js");
    assert!(
        smoke.status.success(),
        "node smoke failed:\n{}",
        String::from_utf8_lossy(&smoke.stderr)
    );
}

#[test]
fn classes_named_like_lifetime_helpers_avoid_import_collisions_in_cjs_and_esm() {
    let tmp = support::TempDir::new("bundle-dedup-helper-names");
    let winmd = tmp.path().join("HelperNames.winmd");

    let ns = "Contoso.HelperNames";
    let mut file = writer::File::new("HelperNames");
    let obj_ref = file.TypeRef("System", "Object");
    let delegate_ref = file.TypeRef("System", "MulticastDelegate");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    // Shared >=3-method interface so classes implementing it invoke `installInterfaceMixin`
    let ishared = file.TypeDef(
        ns,
        "ISharedThree",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ishared), 0x8101);
    for getter in ["get_One", "get_Two", "get_Three"] {
        file.MethodDef(
            getter,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            method_flags | MethodAttributes::SpecialName,
            MethodImplAttributes::default(),
        );
    }

    // Simple WinRT delegate `TickHandler` so `ev` and `PeerConsumer` emit `ev.sub/once/off`
    let tick = file.TypeDef(
        ns,
        "TickHandler",
        writer::TypeDefOrRef::TypeRef(delegate_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(tick), 0x8102);
    file.MethodDef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::Object, Type::ISize],
        },
        MethodAttributes::Public | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("object", 1, ParamAttributes::In);
    file.Param("method", 2, ParamAttributes::In);
    file.MethodDef(
        "Invoke",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::I32],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.Param("code", 1, ParamAttributes::In);

    // 1. Class named `installInterfaceMixin` implementing `ISharedThree` + self-returning method
    let iinst = file.TypeDef(
        ns,
        "IInstallSelf",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(iinst), 0x8103);
    file.MethodDef(
        "SelfRef",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "installInterfaceMixin"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    let inst_cls = file.TypeDef(
        ns,
        "installInterfaceMixin",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let inst_def = file.InterfaceImpl(inst_cls, &Type::named(ns, "IInstallSelf"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(inst_def));
    file.InterfaceImpl(inst_cls, &Type::named(ns, "ISharedThree"));

    // 2. Class named `ev` with event `Changed` (`ev.sub` / `ev.once` / `ev.off`) + self-returning method
    let iev = file.TypeDef(ns, "IEvSelf", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(iev), 0x8104);
    file.MethodDef(
        "add_Changed",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I64,
            types: vec![Type::named(ns, "TickHandler")],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("handler", 1, ParamAttributes::In);
    file.MethodDef(
        "remove_Changed",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::I64],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("token", 1, ParamAttributes::In);
    file.MethodDef(
        "SelfRef",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "ev"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    let ev_cls = file.TypeDef(
        ns,
        "ev",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let ev_def = file.InterfaceImpl(ev_cls, &Type::named(ns, "IEvSelf"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(ev_def));

    // 3. Sibling class `PeerConsumer` importing `ev` from `./ev.js` AND emitting `ev` from `./lifetime.js`
    //    AND importing `installInterfaceMixin` from `./installInterfaceMixin.js` AND using mixin helper!
    let ipeer = file.TypeDef(
        ns,
        "IPeerConsumer",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ipeer), 0x8105);
    file.MethodDef(
        "GetEv",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "ev"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "GetInstaller",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "installInterfaceMixin"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "add_Changed",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I64,
            types: vec![Type::named(ns, "TickHandler")],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("handler", 1, ParamAttributes::In);
    file.MethodDef(
        "remove_Changed",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::I64],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("token", 1, ParamAttributes::In);
    let peer_cls = file.TypeDef(
        ns,
        "PeerConsumer",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let peer_def = file.InterfaceImpl(peer_cls, &Type::named(ns, "IPeerConsumer"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(peer_def));
    file.InterfaceImpl(peer_cls, &Type::named(ns, "ISharedThree"));

    fs::write(&winmd, file.into_stream()).unwrap();

    for (format, is_esm) in [("cjs", false), ("esm", true)] {
        let out = tmp.path().join(format!("gen_{format}"));
        let run = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                ns,
                "--lang",
                "js",
                "--module-format",
                format,
                "--output",
            ])
            .arg(&out)
            .output()
            .expect("run dynwinrt-codegen");
        assert!(
            run.status.success(),
            "codegen ({format}) failed:\n{}\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );

        let ns_dir = out.join("contoso/helper-names");
        for file_name in ["installInterfaceMixin.js", "ev.js", "PeerConsumer.js"] {
            let p = ns_dir.join(file_name);
            let src = fs::read_to_string(&p).unwrap();
            assert!(
                !src.contains("__DWRT_REF__"),
                "{file_name} ({format}):\n{src}"
            );
            let check = Command::new("node")
                .arg("--check")
                .arg(&p)
                .output()
                .expect("run node --check");
            assert!(
                check.status.success(),
                "node --check ({format}) failed on {file_name}:\n{}\n{src}",
                String::from_utf8_lossy(&check.stderr)
            );
        }

        // Live load + verify mixins and event helpers actually bind to lifetime.js, not the classes!
        write_mock_runtime(&out, is_esm);
        let script = if is_esm {
            r#"
import assert from 'node:assert/strict';
import { installInterfaceMixin } from './contoso/helper-names/installInterfaceMixin.js';
import { ev } from './contoso/helper-names/ev.js';
import { PeerConsumer } from './contoso/helper-names/PeerConsumer.js';
assert.equal(typeof installInterfaceMixin, 'function');
assert.equal(typeof Object.getOwnPropertyDescriptor(installInterfaceMixin.prototype, 'one')?.get, 'function');
assert.equal(typeof ev, 'function');
assert.equal(typeof ev.prototype.onChanged, 'function');
assert.equal(typeof PeerConsumer.prototype.onChanged, 'function');
assert.equal(typeof Object.getOwnPropertyDescriptor(PeerConsumer.prototype, 'two')?.get, 'function');
"#
        } else {
            r#"
'use strict';
const assert = require('node:assert/strict');
const { installInterfaceMixin } = require('./contoso/helper-names/installInterfaceMixin.js');
const { ev } = require('./contoso/helper-names/ev.js');
const { PeerConsumer } = require('./contoso/helper-names/PeerConsumer.js');
assert.equal(typeof installInterfaceMixin, 'function');
assert.equal(typeof Object.getOwnPropertyDescriptor(installInterfaceMixin.prototype, 'one')?.get, 'function');
assert.equal(typeof ev, 'function');
assert.equal(typeof ev.prototype.onChanged, 'function');
assert.equal(typeof PeerConsumer.prototype.onChanged, 'function');
assert.equal(typeof Object.getOwnPropertyDescriptor(PeerConsumer.prototype, 'two')?.get, 'function');
"#
        };
        let mut cmd = Command::new("node");
        if is_esm {
            cmd.arg("--input-type=module");
        }
        let node = cmd
            .args(["-e", script])
            .current_dir(&out)
            .output()
            .expect("run node");
        assert!(
            node.status.success(),
            "Node smoke ({format}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&node.stdout),
            String::from_utf8_lossy(&node.stderr)
        );
    }
}

#[test]
fn shared_mixins_with_same_prototype_key_preserve_js_class_last_wins_precedence() {
    let tmp = support::TempDir::new("bundle-dedup-mixin-precedence");
    let winmd = tmp.path().join("MixinPrecedence.winmd");

    let ns = "Contoso.MixinPrecedence";
    let mut file = writer::File::new("MixinPrecedence");
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    // First >=3-method shared interface: defines METHOD `FindPeer` (`findPeer()`), plus `Alpha`, `Beta`
    let ifirst = file.TypeDef(ns, "IFirst", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(ifirst), 0x8201);
    file.MethodDef(
        "FindPeer",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    for getter in ["get_Alpha", "get_Beta"] {
        file.MethodDef(
            getter,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            method_flags | MethodAttributes::SpecialName,
            MethodImplAttributes::default(),
        );
    }

    // Second >=3-method shared interface: defines PROPERTY `get_FindPeer` (`get findPeer()`), plus `Gamma`, `Delta`
    let isecond = file.TypeDef(ns, "ISecond", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(isecond), 0x8202);
    for getter in ["get_FindPeer", "get_Gamma", "get_Delta"] {
        file.MethodDef(
            getter,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            method_flags | MethodAttributes::SpecialName,
            MethodImplAttributes::default(),
        );
    }

    // Default interface + class implementing IFirst then ISecond
    let ihost = file.TypeDef(
        ns,
        "IDualMixinHost",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ihost), 0x8203);
    file.MethodDef(
        "get_OwnId",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    let host_cls = file.TypeDef(
        ns,
        "DualMixinHost",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let def_impl = file.InterfaceImpl(host_cls, &Type::named(ns, "IDualMixinHost"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(def_impl));
    file.InterfaceImpl(host_cls, &Type::named(ns, "IFirst"));
    file.InterfaceImpl(host_cls, &Type::named(ns, "ISecond"));

    fs::write(&winmd, file.into_stream()).unwrap();

    for (format, is_esm) in [("cjs", false), ("esm", true)] {
        let out = tmp.path().join(format!("gen_{format}"));
        let run = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                ns,
                "--lang",
                "js",
                "--module-format",
                format,
                "--output",
            ])
            .arg(&out)
            .output()
            .expect("run dynwinrt-codegen");
        assert!(
            run.status.success(),
            "codegen ({format}) failed:\n{}\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );

        let host_js =
            fs::read_to_string(out.join("contoso/mixin-precedence/DualMixinHost.js")).unwrap();
        // Non-colliding members still reuse shared mixins!
        assert!(host_js.contains("_castProto_IFirst"), "{host_js}");
        assert!(host_js.contains("_castProto_ISecond"), "{host_js}");
        // Colliding key `findPeer` remains inline so JS class last-wins precedence gives `get findPeer()`!
        assert!(host_js.contains("get findPeer()"), "{host_js}");

        write_mock_runtime(&out, is_esm);
        let script = if is_esm {
            r#"
import assert from 'node:assert/strict';
import { DualMixinHost } from './contoso/mixin-precedence/DualMixinHost.js';
const desc = Object.getOwnPropertyDescriptor(DualMixinHost.prototype, 'findPeer');
assert.ok(desc, 'findPeer descriptor must exist');
assert.equal(typeof desc.get, 'function', 'last-wins property getter must win over earlier method');
assert.equal(desc.value, undefined, 'findPeer must be an accessor, not a method');
for (const prop of ['ownId', 'alpha', 'beta', 'gamma', 'delta']) {
  const d = Object.getOwnPropertyDescriptor(DualMixinHost.prototype, prop);
  assert.equal(typeof d?.get, 'function', `expected getter ${prop} on DualMixinHost.prototype`);
}
"#
        } else {
            r#"
'use strict';
const assert = require('node:assert/strict');
const { DualMixinHost } = require('./contoso/mixin-precedence/DualMixinHost.js');
const desc = Object.getOwnPropertyDescriptor(DualMixinHost.prototype, 'findPeer');
assert.ok(desc, 'findPeer descriptor must exist');
assert.equal(typeof desc.get, 'function', 'last-wins property getter must win over earlier method');
assert.equal(desc.value, undefined, 'findPeer must be an accessor, not a method');
for (const prop of ['ownId', 'alpha', 'beta', 'gamma', 'delta']) {
  const d = Object.getOwnPropertyDescriptor(DualMixinHost.prototype, prop);
  assert.equal(typeof d?.get, 'function', `expected getter ${prop} on DualMixinHost.prototype`);
}
"#
        };
        let mut cmd = Command::new("node");
        if is_esm {
            cmd.arg("--input-type=module");
        }
        let node = cmd
            .args(["-e", script])
            .current_dir(&out)
            .output()
            .expect("run node");
        assert!(
            node.status.success(),
            "Node mixin-precedence test ({format}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&node.stdout),
            String::from_utf8_lossy(&node.stderr)
        );
    }
}

#[test]
fn consumer_class_named_cjs_getter_avoids_duplicate_declaration() {
    let tmp = support::TempDir::new("bundle-dedup-getter-collision");
    let winmd = tmp.path().join("GetterCollision.winmd");

    let ns = "Contoso.GetterCollision";
    let mut file = writer::File::new("GetterCollision");
    let obj_ref = file.TypeRef("System", "Object");
    let delegate_ref = file.TypeRef("System", "MulticastDelegate");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    // Sibling class named `ev`
    let iev = file.TypeDef(ns, "IEvPeer", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(iev), 0x8301);
    file.MethodDef(
        "get_Id",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    let ev_cls = file.TypeDef(
        ns,
        "ev",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let ev_def = file.InterfaceImpl(ev_cls, &Type::named(ns, "IEvPeer"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(ev_def));

    // WinRT delegate `PulseHandler`
    let pulse = file.TypeDef(
        ns,
        "PulseHandler",
        writer::TypeDefOrRef::TypeRef(delegate_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(pulse), 0x8302);
    file.MethodDef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::Object, Type::ISize],
        },
        MethodAttributes::Public | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("object", 1, ParamAttributes::In);
    file.Param("method", 2, ParamAttributes::In);
    file.MethodDef(
        "Invoke",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::I32],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.Param("code", 1, ParamAttributes::In);

    // Consumer class named `__get__dwrt_ev` that imports sibling `ev` AND uses an event
    // (causing `lifetime.js`'s `ev` to alias to `_dwrt_ev`, whose default CJS getter
    // `__get__dwrt_ev` would collide with `class __get__dwrt_ev` without reservation!)
    let ic = file.TypeDef(
        ns,
        "IGetterConsumer",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ic), 0x8303);
    file.MethodDef(
        "GetEv",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::named(ns, "ev"),
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "add_Changed",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I64,
            types: vec![Type::named(ns, "PulseHandler")],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("handler", 1, ParamAttributes::In);
    file.MethodDef(
        "remove_Changed",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::I64],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("token", 1, ParamAttributes::In);
    let c_cls = file.TypeDef(
        ns,
        "__get__dwrt_ev",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let c_def = file.InterfaceImpl(c_cls, &Type::named(ns, "IGetterConsumer"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(c_def));

    fs::write(&winmd, file.into_stream()).unwrap();
    let out = tmp.path().join("gen_cjs");
    let run = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args(["--namespace", ns, "--lang", "js", "--output"])
        .arg(&out)
        .output()
        .expect("run dynwinrt-codegen");
    assert!(
        run.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let js_path = out.join("contoso/getter-collision/__get__dwrt_ev.js");
    let src = fs::read_to_string(&js_path).unwrap();
    assert!(!src.contains("__DWRT_REF__"), "{src}");
    assert!(
        !src.contains("const __get__dwrt_ev ="),
        "must not redeclare __get__dwrt_ev:\n{src}"
    );
    assert!(
        src.contains("const __get__dwrt_ev1 ="),
        "expected non-colliding CJS getter __get__dwrt_ev1:\n{src}"
    );

    let check = Command::new("node")
        .arg("--check")
        .arg(&js_path)
        .output()
        .expect("run node --check");
    assert!(
        check.status.success(),
        "node --check failed:\n{}\n{src}",
        String::from_utf8_lossy(&check.stderr)
    );

    write_mock_runtime(&out, false);
    let smoke = Command::new("node")
        .args([
            "-e",
            "const assert = require('node:assert/strict'); \
             const { __get__dwrt_ev } = require('./contoso/getter-collision/__get__dwrt_ev.js'); \
             assert.equal(typeof __get__dwrt_ev, 'function'); \
             assert.equal(typeof __get__dwrt_ev.prototype.onChanged, 'function');",
        ])
        .current_dir(&out)
        .output()
        .expect("run node smoke");
    assert!(
        smoke.status.success(),
        "node smoke failed:\n{}",
        String::from_utf8_lossy(&smoke.stderr)
    );
}

#[test]
fn shared_mixin_with_suppressed_event_keys_is_not_attached() {
    let tmp = support::TempDir::new("bundle-dedup-suppressed-event");
    let winmd = tmp.path().join("SuppressedEvent.winmd");

    let ns = "Contoso.SuppressedEvent";
    let mut file = writer::File::new("SuppressedEvent");
    let obj_ref = file.TypeRef("System", "Object");
    let delegate_ref = file.TypeRef("System", "MulticastDelegate");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    // WinRT delegate `ChangedHandler`
    let handler = file.TypeDef(
        ns,
        "ChangedHandler",
        writer::TypeDefOrRef::TypeRef(delegate_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(handler), 0x8401);
    file.MethodDef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::Object, Type::ISize],
        },
        MethodAttributes::Public | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("object", 1, ParamAttributes::In);
    file.Param("method", 2, ParamAttributes::In);
    file.MethodDef(
        "Invoke",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::I32],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.Param("code", 1, ParamAttributes::In);

    // >=3-method required interface with event `Changed` (`onChanged`/`onceChanged`/`offChanged`)
    // plus properties `Alpha` and `Beta`
    let ireq = file.TypeDef(
        ns,
        "IEventSource",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ireq), 0x8402);
    file.MethodDef(
        "add_Changed",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I64,
            types: vec![Type::named(ns, "ChangedHandler")],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("handler", 1, ParamAttributes::In);
    file.MethodDef(
        "remove_Changed",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::I64],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );
    file.Param("token", 1, ParamAttributes::In);
    for getter in ["get_Alpha", "get_Beta"] {
        file.MethodDef(
            getter,
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::I32,
                types: vec![],
            },
            method_flags | MethodAttributes::SpecialName,
            MethodImplAttributes::default(),
        );
    }

    // Default interface exposes property `get_OnChanged` (`onChanged`), which suppresses
    // `IEventSource`'s `Changed` event during flattening!
    let idef = file.TypeDef(
        ns,
        "IShadowingHost",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(idef), 0x8403);
    file.MethodDef(
        "get_OnChanged",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags | MethodAttributes::SpecialName,
        MethodImplAttributes::default(),
    );

    let host_cls = file.TypeDef(
        ns,
        "ShadowingHost",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let def_impl = file.InterfaceImpl(host_cls, &Type::named(ns, "IShadowingHost"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(def_impl));
    file.InterfaceImpl(host_cls, &Type::named(ns, "IEventSource"));

    fs::write(&winmd, file.into_stream()).unwrap();

    for (format, is_esm) in [("cjs", false), ("esm", true)] {
        let out = tmp.path().join(format!("gen_{format}"));
        let run = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                ns,
                "--lang",
                "js",
                "--module-format",
                format,
                "--output",
            ])
            .arg(&out)
            .output()
            .expect("run dynwinrt-codegen");
        assert!(
            run.status.success(),
            "codegen ({format}) failed:\n{}\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );

        let host_js =
            fs::read_to_string(out.join("contoso/suppressed-event/ShadowingHost.js")).unwrap();
        assert!(
            !host_js.contains("_castProto_IEventSource"),
            "ShadowingHost.js ({format}) must not attach _castProto_IEventSource when event keys are suppressed:\n{host_js}"
        );

        write_mock_runtime(&out, is_esm);
        let script = if is_esm {
            r#"
import assert from 'node:assert/strict';
import { ShadowingHost } from './contoso/suppressed-event/ShadowingHost.js';
assert.equal('onceChanged' in ShadowingHost.prototype, false, 'suppressed onceChanged must not leak');
assert.equal('offChanged' in ShadowingHost.prototype, false, 'suppressed offChanged must not leak');
const onChangedDesc = Object.getOwnPropertyDescriptor(ShadowingHost.prototype, 'onChanged');
assert.equal(typeof onChangedDesc?.get, 'function', 'onChanged must remain the default property getter');
assert.equal(onChangedDesc?.value, undefined);
assert.equal(typeof Object.getOwnPropertyDescriptor(ShadowingHost.prototype, 'alpha')?.get, 'function');
assert.equal(typeof Object.getOwnPropertyDescriptor(ShadowingHost.prototype, 'beta')?.get, 'function');
"#
        } else {
            r#"
'use strict';
const assert = require('node:assert/strict');
const { ShadowingHost } = require('./contoso/suppressed-event/ShadowingHost.js');
assert.equal('onceChanged' in ShadowingHost.prototype, false, 'suppressed onceChanged must not leak');
assert.equal('offChanged' in ShadowingHost.prototype, false, 'suppressed offChanged must not leak');
const onChangedDesc = Object.getOwnPropertyDescriptor(ShadowingHost.prototype, 'onChanged');
assert.equal(typeof onChangedDesc?.get, 'function', 'onChanged must remain the default property getter');
assert.equal(onChangedDesc?.value, undefined);
assert.equal(typeof Object.getOwnPropertyDescriptor(ShadowingHost.prototype, 'alpha')?.get, 'function');
assert.equal(typeof Object.getOwnPropertyDescriptor(ShadowingHost.prototype, 'beta')?.get, 'function');
"#
        };
        let mut cmd = Command::new("node");
        if is_esm {
            cmd.arg("--input-type=module");
        }
        let node = cmd
            .args(["-e", script])
            .current_dir(&out)
            .output()
            .expect("run node");
        assert!(
            node.status.success(),
            "Node suppressed-event test ({format}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&node.stdout),
            String::from_utf8_lossy(&node.stderr)
        );
    }
}
