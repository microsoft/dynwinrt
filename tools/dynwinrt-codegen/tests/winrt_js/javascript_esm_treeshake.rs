// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end tests for opt-in tree-shakable ESM output (`--module-format esm`)
//! and on-demand runtime-class registration (`--runtime-classes on-demand`).

use crate::support;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_metadata::{
    MethodAttributes, MethodCallAttributes, MethodImplAttributes, Signature, Type, TypeAttributes,
    Value, writer,
};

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
            Value::U16(0x7100),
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

fn build_hierarchy_winmd() -> Vec<u8> {
    let mut file = writer::File::new("EsmHierarchy");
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

    let base_cls = file.TypeDef(
        ns,
        "BaseElement",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::WindowsRuntime,
    );
    let base_impl = file.InterfaceImpl(base_cls, &Type::named(ns, "IBaseElement"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(base_impl));

    let derived_cls = file.TypeDef(
        ns,
        "DerivedPanel",
        writer::TypeDefOrRef::TypeDef(base_cls),
        TypeAttributes::Public | TypeAttributes::WindowsRuntime,
    );
    let derived_impl = file.InterfaceImpl(derived_cls, &Type::named(ns, "IDerivedPanel"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(derived_impl));

    let sealed_cls = file.TypeDef(
        ns,
        "SealedLeaf",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let sealed_impl = file.InterfaceImpl(sealed_cls, &Type::named(ns, "ISealedLeaf"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(sealed_impl));

    let other_cls = file.TypeDef(
        ns,
        "OtherThing",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let other_impl = file.InterfaceImpl(other_cls, &Type::named(ns, "IOtherThing"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(other_impl));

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

fn build_single_widget_winmd(ns: &str, guid_id: u32) -> Vec<u8> {
    let mut file = writer::File::new("WidgetNs");
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    let iwidget = file.TypeDef(ns, "IWidget", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(iwidget), guid_id);
    file.MethodDef(
        "get_Name",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::String,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );

    let cls = file.TypeDef(
        ns,
        "Widget",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let impl_def = file.InterfaceImpl(cls, &Type::named(ns, "IWidget"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(impl_def));
    file.into_stream()
}

fn collect_js_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    fn walk(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = entry.file_name();
            if name == "node_modules" {
                continue;
            }
            if path.is_dir() {
                walk(&path, root, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("js") {
                out.push(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    walk(root, root, &mut files);
    files.sort();
    files
}

fn normalize_rel_path(from_file: &str, specifier: &str) -> Option<String> {
    if !specifier.starts_with("./") && !specifier.starts_with("../") {
        return None;
    }
    let mut parts: Vec<&str> = from_file.split('/').collect();
    parts.pop(); // drop filename
    for segment in specifier.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// Extract static relative module specifiers from `import ... from '...'` and
/// `export ... from '...'` statements.
fn parse_static_relative_specifiers(from_file: &str, source: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if !(trimmed.starts_with("import ") || trimmed.starts_with("export ")) {
            continue;
        }
        let Some((_, after_from)) = trimmed.split_once(" from ") else {
            continue;
        };
        let after_from = after_from.trim();
        let quote = after_from.as_bytes().first().copied();
        let Some(quote @ (b'\'' | b'"')) = quote else {
            continue;
        };
        let rest = &after_from[1..];
        let Some(end) = rest.find(quote as char) else {
            continue;
        };
        let spec = &rest[..end];
        if let Some(resolved) = normalize_rel_path(from_file, spec) {
            targets.push(resolved);
        }
    }
    targets
}

/// Compute the static ESM reachability graph when a bundler with `"sideEffects": false`
/// imports only `selected_exports` from `index.js`.
fn compute_treeshaken_reachable_modules(
    root: &Path,
    selected_exports: &[&str],
) -> BTreeSet<String> {
    let index_src = fs::read_to_string(root.join("index.js")).unwrap();
    let mut barrel_map: BTreeMap<String, String> = BTreeMap::new();
    for line in index_src.lines() {
        let trimmed = line.trim().trim_end_matches(';');
        let Some(rest) = trimmed.strip_prefix("export {") else {
            continue;
        };
        let Some((names, source)) = rest.split_once("} from ") else {
            continue;
        };
        let spec = source.trim().trim_matches(|c| c == '\'' || c == '"');
        let Some(resolved) = normalize_rel_path("index.js", spec) else {
            continue;
        };
        for name in names.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            barrel_map.insert(name.to_string(), resolved.clone());
        }
    }

    let mut queue = VecDeque::new();
    let mut visited = BTreeSet::new();
    for &export_name in selected_exports {
        let target = barrel_map
            .get(export_name)
            .unwrap_or_else(|| panic!("index.js missing export `{export_name}`"));
        if visited.insert(target.clone()) {
            queue.push_back(target.clone());
        }
    }

    while let Some(rel) = queue.pop_front() {
        let content = fs::read_to_string(root.join(&rel))
            .unwrap_or_else(|e| panic!("failed to read reachable ESM module `{rel}`: {e}"));
        for dep in parse_static_relative_specifiers(&rel, &content) {
            if visited.insert(dep.clone()) {
                queue.push_back(dep);
            }
        }
    }
    visited
}

fn write_mock_esm_runtime(out: &Path) {
    let mock_pkg = out.join("node_modules/@microsoft/dynwinrt");
    fs::create_dir_all(&mock_pkg).unwrap();
    fs::write(
        mock_pkg.join("package.json"),
        r#"{"name":"@microsoft/dynwinrt","type":"module","main":"index.js","exports":{".":"./index.js"}}"#,
    )
    .unwrap();
    crate::mock_winrt_support(&mock_pkg, true);
    fs::write(
        mock_pkg.join("index.js"),
        r#"
let nextReturn = null;
export function __setReturn(v) { nextReturn = v; }
export class WinGuid {
  constructor(s) { this.s = s; }
  static parse(s) { return new WinGuid(s); }
}
export class MockVal {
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
export const DynWinRtValue = MockVal;
const sig = { addIn() { return this; }, addOut() { return this; } };
export function DynWinRtMethodSig() { return sig; }
export const DynWinRtArray = {};
export const DynWinRtDelegate = {};
export const DynWinRtInterfacePlan = {};
export const DynWinRtImplementation = {};
export const DynWinRtImplementationHandle = {};
export const DynWinRtType = {
  object() { return 'obj'; },
  hstring() { return 'str'; },
  i32() { return 'i32'; },
  interface(g) { return g; },
  runtimeClass(n, d) { return { n, d }; },
  arrayType(e) { return ['arr', e]; },
  registerInterface() {
    return {
      addMethod() { return this; },
      method() { return { invoke() { return nextReturn; } }; },
    };
  },
};
"#,
    )
    .unwrap();
}

fn write_mock_cjs_runtime(out: &Path) {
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
class WinGuid {
  constructor(s) { this.s = s; }
  static parse(s) { return new WinGuid(s); }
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
  MockVal,
  WinGuid,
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
        method() { return { invoke() { return nextReturn; } }; },
      };
    },
  },
};
"#,
    )
    .unwrap();
}

fn find_runnable_esbuild() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(configured) = std::env::var_os("DYNWINRT_ESBUILD") {
        candidates.push(PathBuf::from(configured));
    }
    let node_modules = support::repo_root().join("bindings/js/node_modules");
    candidates.push(node_modules.join("@esbuild/win32-x64/esbuild.exe"));
    candidates.push(node_modules.join("@esbuild/win32-arm64/esbuild.exe"));
    candidates.push(node_modules.join(".bin").join(if cfg!(windows) {
        "esbuild.cmd"
    } else {
        "esbuild"
    }));

    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        let mut cmd = if candidate
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
        {
            let mut c = Command::new("cmd");
            c.arg("/c").arg(&candidate);
            c
        } else {
            Command::new(&candidate)
        };
        if cmd
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return Some(candidate);
        }
    }
    None
}

fn run_esbuild_bundle(esbuild: &Path, entry: &Path, outfile: &Path) -> String {
    let mut cmd = if esbuild
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
    {
        let mut c = Command::new("cmd");
        c.arg("/c").arg(esbuild);
        c
    } else {
        Command::new(esbuild)
    };
    let res = cmd
        .arg(entry)
        .args([
            "--bundle",
            "--format=esm",
            "--platform=node",
            "--external:@microsoft/dynwinrt",
            "--tree-shaking=true",
        ])
        .arg(format!("--outfile={}", outfile.display()))
        .output()
        .expect("run esbuild");
    assert!(
        res.status.success(),
        "esbuild failed:\n{}\n{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    fs::read_to_string(outfile).unwrap()
}

fn build_synthetic_classic_com_winmd() -> Vec<u8> {
    let mut file = writer::File::new("SynthCom");
    let ns = "Windows.Win32.System.ComTest";
    let iunknown = file.TypeRef("Windows.Win32.System.Com", "IUnknown");
    let iface_flags = TypeAttributes::Public | TypeAttributes::Abstract | TypeAttributes::Interface;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    let iface = file.TypeDef(
        ns,
        "ISimpleCom",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    file.InterfaceImpl(iface, &Type::named("Windows.Win32.System.Com", "IUnknown"));
    let _ = iunknown;
    add_guid(&mut file, writer::HasAttribute::TypeDef(iface), 0x4001);
    file.MethodDef(
        "Ping",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.into_stream()
}

#[test]
fn default_js_output_remains_commonjs_and_eager() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("default-cjs-eager");
    let out = tmp.path().join("gen");

    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Globalization.Calendar",
            "--lang",
            "js",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("run dynwinrt-codegen");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("package.json")).unwrap()).unwrap();
    assert_eq!(pkg["type"], "commonjs");
    assert_eq!(pkg["sideEffects"], false);
    assert!(out.join("index.js").is_file());
    assert!(out.join("index.mjs").is_file());
    assert!(out.join("index.proxy.js").is_file());
    assert!(!out.join("_runtime_classes.d.ts").exists());

    let rc = fs::read_to_string(out.join("_runtime_classes.js")).unwrap();
    assert!(rc.contains("() => require(\"./windows/foundation/Uri.js\").Uri"));
    assert!(rc.contains("() => require(\"./windows/globalization/Calendar.js\").Calendar"));
    assert!(!rc.contains("registerRuntimeClass"));

    let uri_js = fs::read_to_string(out.join("windows/foundation/Uri.js")).unwrap();
    let uri_dts = fs::read_to_string(out.join("windows/foundation/Uri.d.ts")).unwrap();
    assert!(!uri_js.contains("_runtimeClassName"));
    assert!(!uri_dts.contains("_runtimeClassName"));

    // Default inventory omits default `module_format` and `runtime_classes` fields.
    let inv = fs::read_to_string(out.join(".dynwinrt-js-types")).unwrap();
    assert!(!inv.contains("\"module_format\""));
    assert!(!inv.contains("\"runtime_classes\""));
}

#[test]
fn esm_on_demand_tree_shaking_graph_tsc_and_live_windows_runtime() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("esm-treeshake-sdk");
    let out = tmp.path().join("gen");

    // Generate a multi-class package with `--module-format esm` (defaults `--runtime-classes` to `on-demand`).
    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Globalization.Calendar,Windows.Data.Xml.Dom.XmlDocument,Windows.Foundation.Collections.PropertySet,Windows.Foundation.PropertyValue",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("run dynwinrt-codegen");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    // 1. Validate package.json & barrel layout.
    let pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("package.json")).unwrap()).unwrap();
    assert_eq!(pkg["type"], "module");
    assert_eq!(pkg["sideEffects"], false);
    assert_eq!(pkg["main"], "./index.js");
    assert_eq!(pkg["types"], "./index.d.ts");
    assert_eq!(pkg["exports"]["."]["types"], "./index.d.ts");
    assert_eq!(pkg["exports"]["."]["import"], "./index.js");
    assert_eq!(pkg["exports"]["."]["default"], "./index.js");
    assert_eq!(
        pkg["exports"]["./runtime"],
        serde_json::json!({
            "types": "./_runtime.d.ts",
            "import": "./_runtime.js",
            "default": "./_runtime.js"
        })
    );
    assert!(pkg["exports"].get("./proxy").is_none());
    assert!(pkg["exports"].get("./_runtime_classes").is_some());
    assert!(pkg["exports"].get("./lifetime").is_some());
    assert!(!out.join("index.mjs").exists());
    assert!(!out.join("index.proxy.js").exists());
    assert!(!out.join("_runtime.mjs").exists());
    assert!(out.join("_runtime.js").is_file());
    assert!(out.join("_runtime.d.ts").is_file());
    assert!(out.join("_runtime_classes.d.ts").is_file());
    let runtime_js = fs::read_to_string(out.join("_runtime.js")).unwrap();
    assert!(
        runtime_js.contains("export * from \"@microsoft/dynwinrt\";"),
        "{runtime_js}"
    );
    assert!(!runtime_js.contains("require("), "{runtime_js}");

    // 2. Every emitted .js file must be pure native ESM: zero require(), exports., module.exports, __lazy, or unresolved ref markers.
    let all_js = collect_js_files(&out);
    assert!(
        all_js.len() >= 10,
        "expected multi-class ESM package, got {}",
        all_js.len()
    );
    for rel in &all_js {
        let src = fs::read_to_string(out.join(rel)).unwrap();
        assert!(
            !src.contains("require("),
            "ESM module {} must not call require():\n{src}",
            rel.display()
        );
        assert!(
            !src.contains("exports."),
            "ESM module {} must not reference exports.*:\n{src}",
            rel.display()
        );
        assert!(
            !src.contains("module.exports"),
            "ESM module {} must not reference module.exports:\n{src}",
            rel.display()
        );
        assert!(
            !src.contains("__lazy"),
            "ESM module {} must not use __lazy proxies:\n{src}",
            rel.display()
        );
        assert!(
            !src.contains("__DWRT_REF__"),
            "ESM module {} has unresolved ref markers:\n{src}",
            rel.display()
        );
    }

    // 3. `_runtime_classes.js` has ZERO static edges to generated classes.
    let rc_js = fs::read_to_string(out.join("_runtime_classes.js")).unwrap();
    let rc_deps = parse_static_relative_specifiers("_runtime_classes.js", &rc_js);
    assert_eq!(
        rc_deps,
        vec!["lifetime.js".to_string()],
        "_runtime_classes.js must only import lifetime.js:\n{rc_js}"
    );
    assert!(rc_js.contains("function registerRuntimeClass("));
    assert!(rc_js.contains("function registerRuntimeClasses("));

    let rc_dts = fs::read_to_string(out.join("_runtime_classes.d.ts")).unwrap();
    assert!(
        !rc_dts.contains("export declare const _dynwinrtProjectableRuntimeClass"),
        "_runtime_classes.d.ts must not expose unbacked value exports:\n{rc_dts}"
    );
    assert!(
        rc_dts.contains("export type _DynWinRtProjectableRuntimeClassKey"),
        "{rc_dts}"
    );

    // Static-only PropertyValue has no default interface -> must NOT self-register.
    let pv_js = fs::read_to_string(out.join("windows/foundation/PropertyValue.js")).unwrap();
    assert!(!pv_js.contains("_runtimeClassName"), "{pv_js}");
    assert!(!pv_js.contains("registerRuntimeClass"), "{pv_js}");

    // Projectable Uri self-registers via static {} block without polluting class static properties.
    let uri_js = fs::read_to_string(out.join("windows/foundation/Uri.js")).unwrap();
    let uri_dts = fs::read_to_string(out.join("windows/foundation/Uri.d.ts")).unwrap();
    assert!(!uri_js.contains("_runtimeClassName"), "{uri_js}");
    assert!(!uri_js.contains("_ancestorRuntimeClasses"), "{uri_js}");
    assert!(!uri_dts.contains("_runtimeClassName"), "{uri_dts}");
    assert!(!uri_dts.contains("_ancestorRuntimeClasses"), "{uri_dts}");
    assert!(
        uri_js.contains("static { registerRuntimeClass(\"Windows.Foundation.Uri\", this); }"),
        "{uri_js}"
    );

    // 4. Static ESM import-graph reachability proof:
    //    Importing ONLY `Uri` from `index.js` reaches ZERO Calendar / XmlDocument / PropertySet / PropertyValue modules!
    let uri_reachable = compute_treeshaken_reachable_modules(&out, &["Uri"]);
    assert!(
        uri_reachable.contains("windows/foundation/Uri.js"),
        "{uri_reachable:?}"
    );
    assert!(uri_reachable.contains("lifetime.js"), "{uri_reachable:?}");
    assert!(
        uri_reachable.contains("_runtime_classes.js"),
        "{uri_reachable:?}"
    );
    for excluded in [
        "windows/globalization/Calendar.js",
        "windows/data/xml/dom/XmlDocument.js",
        "windows/data/xml/dom/XmlElement.js",
        "windows/foundation/collections/PropertySet.js",
        "windows/foundation/PropertyValue.js",
    ] {
        assert!(
            !uri_reachable.contains(excluded),
            "importing only Uri must tree-shake out `{excluded}`, reachable={uri_reachable:?}"
        );
    }

    // 5. Real `esbuild` bundle tree-shaking verification (when esbuild is available).
    let esbuild = find_runnable_esbuild();
    let index_spec = out.join("index.js").to_string_lossy().replace('\\', "/");
    if let Some(ref esbuild) = esbuild {
        // Bundle 1: Import ONLY Uri -> Calendar, XmlDocument, PropertySet, PropertyValue are 100% tree-shaken out!
        let entry1 = tmp.path().join("entry_uri_only.mjs");
        let bundle1 = tmp.path().join("bundle_uri_only.mjs");
        fs::write(
            &entry1,
            format!(
                "import assert from 'node:assert/strict';\n\
                 import {{ Uri }} from '{index_spec}';\n\
                 const u = new Uri('https://example.com/bundled');\n\
                 assert.equal(u.host, 'example.com');\n\
                 assert.equal(u.path, '/bundled');\n"
            ),
        )
        .unwrap();
        let bundled1 = run_esbuild_bundle(esbuild, &entry1, &bundle1);
        assert!(bundled1.contains("@microsoft/dynwinrt/winrt-support/v1"));
        assert!(bundled1.contains("Windows.Foundation.Uri"));
        assert!(!bundled1.contains("Windows.Globalization.Calendar"));
        assert!(!bundled1.contains("Windows.Data.Xml.Dom.XmlDocument"));
        assert!(!bundled1.contains("Windows.Foundation.Collections.PropertySet"));
        assert!(!bundled1.contains("Windows.Foundation.PropertyValue"));

        // Bundle 2: Import Uri + PropertySet -> Uri self-registration survives esbuild tree-shaking,
        //           while Calendar, XmlDocument, PropertyValue are still 100% tree-shaken out!
        let entry2 = tmp.path().join("entry_propset_uri.mjs");
        let bundle2 = tmp.path().join("bundle_propset_uri.mjs");
        fs::write(
            &entry2,
            format!(
                "import assert from 'node:assert/strict';\n\
                 import {{ PropertySet, Uri, withProjectedLifetimeScope }} from '{index_spec}';\n\
                 await withProjectedLifetimeScope(async () => {{\n\
                   const ps = new PropertySet();\n\
                   ps.insert('k', new Uri('https://esbuild.example.test/ok'));\n\
                   await Promise.resolve();\n\
                   const got = ps.lookup('k');\n\
                   assert.ok(got instanceof Uri, 'Uri self-registration must survive esbuild bundling');\n\
                   assert.equal(got.host, 'esbuild.example.test');\n\
                 }});\n"
            ),
        )
        .unwrap();
        let bundled2 = run_esbuild_bundle(esbuild, &entry2, &bundle2);
        assert!(bundled2.contains("Windows.Foundation.Uri"));
        assert!(bundled2.contains("Windows.Foundation.Collections.PropertySet"));
        assert!(!bundled2.contains("Windows.Globalization.Calendar"));
        assert!(!bundled2.contains("Windows.Data.Xml.Dom.XmlDocument"));
        assert!(!bundled2.contains("Windows.Foundation.PropertyValue"));

        // Bundle 3: Explicit registerRuntimeClasses([Uri]) retains Uri even without `new Uri(...)`
        //           while still tree-shaking Calendar, XmlDocument, PropertyValue!
        let entry3 = tmp.path().join("entry_explicit_reg.mjs");
        let bundle3 = tmp.path().join("bundle_explicit_reg.mjs");
        fs::write(
            &entry3,
            format!(
                "import {{ PropertySet, Uri, registerRuntimeClasses }} from '{index_spec}';\n\
                 registerRuntimeClasses([Uri]);\n\
                 console.log(typeof PropertySet);\n"
            ),
        )
        .unwrap();
        let bundled3 = run_esbuild_bundle(esbuild, &entry3, &bundle3);
        assert!(bundled3.contains("Windows.Foundation.Uri"));
        assert!(!bundled3.contains("Windows.Globalization.Calendar"));
        assert!(!bundled3.contains("Windows.Data.Xml.Dom.XmlDocument"));
    }

    // 6. Strict TypeScript check with `verbatimModuleSyntax: true` + `skipLibCheck: false`
    //    under BOTH `NodeNext` and `Bundler` moduleResolution!
    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&out);
        fs::write(
            out.join("consumer_esm.ts"),
            r#"// @ts-expect-error Brand symbol must not be value-exported by _runtime_classes.d.ts.
import { _dynwinrtProjectableRuntimeClass } from './_runtime_classes.js';
// @ts-expect-error Brand symbol must not be value-exported by generated class .d.ts files either.
import { _dynwinrtProjectableRuntimeClass as _uriBrand } from './windows/foundation/Uri.js';
// @ts-expect-error Brand key type cannot be value-imported under verbatimModuleSyntax.
import { _DynWinRtProjectableRuntimeClassKey } from './_runtime_classes.js';
import type { DynWinRtValue } from '@microsoft/dynwinrt';
import { sameWinrtObject } from './_runtime.js';
import { ProjectedLifetimeErrorCode } from './lifetime.js';
import {
  Calendar,
  PropertySet,
  PropertyValue,
  Uri,
  XmlDocument,
  createProjectedLifetimeScope,
  projectAs,
  registerRuntimeClass,
  registerRuntimeClasses,
  releaseProjected,
  withProjectedLifetimeScope,
  type CalendarWritableProps,
  type ProjectableRuntimeClass,
  type RuntimeClassEntry,
  type UriWritableProps,
} from './index.js';

const uri: Uri = new Uri('https://example.com');
const cal: Calendar = new Calendar();
const xml: XmlDocument = new XmlDocument();
const ps: PropertySet = new PropertySet();

const sameCheck: boolean = sameWinrtObject(uri, uri);
const calProps: CalendarWritableProps = { year: 2026, month: 12 };
const uriProps: UriWritableProps = {};
// @ts-expect-error Wrong property type is rejected on CalendarWritableProps.
const badCalPropsType: CalendarWritableProps = { year: '2026' };
// @ts-expect-error Readonly property is not present on CalendarWritableProps.
const badCalPropsReadonly: CalendarWritableProps = { dayOfWeek: 1 };

registerRuntimeClasses([Uri, Calendar, XmlDocument, PropertySet]);
registerRuntimeClasses([
  ['Windows.Foundation.Uri', Uri],
  ['Windows.Globalization.Calendar', () => Calendar, []],
  { fullName: 'Windows.Data.Xml.Dom.XmlDocument', ctor: XmlDocument },
  { fullName: 'Windows.Foundation.Collections.PropertySet', load: () => PropertySet },
]);
registerRuntimeClass('Windows.Foundation.Uri', Uri);
registerRuntimeClass('Windows.Globalization.Calendar', () => Calendar);

const entryCheck: RuntimeClassEntry = Uri;
const ctorCheck: ProjectableRuntimeClass<Uri> = Uri;
const scope = createProjectedLifetimeScope();
const childScope = scope.createChildScope();
const pendingCount: number = childScope.pendingAsyncCount;
const hasPending: boolean = childScope.hasPendingAsync;
const ranInChild: string = childScope.run(() => uri.host);
const disposedCode: ProjectedLifetimeErrorCode = ProjectedLifetimeErrorCode.SCOPE_DISPOSED;
const viaScope: Promise<string> = withProjectedLifetimeScope(async () => uri.host);
const casted: Uri = projectAs(uri, Uri);
releaseProjected(uri, cal, xml, ps, casted);
scope.dispose();

class Pretender {
  declare readonly _obj: DynWinRtValue;
}

// @ts-expect-error Structural pretenders without the generated projectable brand are rejected.
registerRuntimeClasses([Pretender]);
// @ts-expect-error Structural pretenders are rejected by registerRuntimeClass too.
registerRuntimeClass('Contoso.Pretender', Pretender);
// @ts-expect-error Static-only PropertyValue is not a projectable runtime class.
registerRuntimeClasses([PropertyValue]);
// @ts-expect-error Primitive values are rejected by registerRuntimeClasses.
registerRuntimeClasses([123]);
// @ts-expect-error Arbitrary objects without fullName/ctor are rejected.
registerRuntimeClasses([{}]);
// @ts-expect-error Loader must return a ProjectableRuntimeClass, not a number.
registerRuntimeClass('Windows.Foundation.Uri', () => 42);

void [
  sameCheck,
  calProps,
  uriProps,
  badCalPropsType,
  badCalPropsReadonly,
  entryCheck,
  ctorCheck,
  pendingCount,
  hasPending,
  ranInChild,
  disposedCode,
  viaScope,
  PropertyValue,
  Pretender,
];
"#,
        )
        .unwrap();

        for (module, resolution) in [("NodeNext", "NodeNext"), ("ESNext", "Bundler")] {
            let tsconfig = serde_json::json!({
                "compilerOptions": {
                    "target": "ES2022",
                    "module": module,
                    "moduleResolution": resolution,
                    "strict": true,
                    "verbatimModuleSyntax": true,
                    "skipLibCheck": false,
                    "noEmit": true,
                    "types": []
                },
                "include": ["**/*.d.ts", "consumer_esm.ts"],
                "exclude": ["node_modules"]
            });
            let cfg_path = out.join(format!("tsconfig.{resolution}.json"));
            fs::write(&cfg_path, serde_json::to_vec_pretty(&tsconfig).unwrap()).unwrap();
            let result = support::tsc_command(&tsc)
                .args(["--noEmit", "-p"])
                .arg(&cfg_path)
                .current_dir(&out)
                .output()
                .expect("run tsc");
            assert!(
                result.status.success(),
                "strict tsc ({module}/{resolution}, verbatimModuleSyntax=true) failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        // Clean up stub before live runtime check so Node resolves real runtime if present.
        let _ = fs::remove_dir_all(out.join("node_modules"));
    }

    // 7. Live Windows WinRT execution in native Node ESM (`node --input-type=module`).
    let runtime_pkg = support::repo_root().join("bindings/js");
    if !runtime_pkg.join("dist/winrt.js").is_file() {
        assert!(
            !require_js_runtime(),
            "DYNWINRT_REQUIRE_JS_RUNTIME=1 but bindings/js/dist/winrt.js is missing"
        );
        return;
    }

    let runtime_node_modules = out.join("node_modules/@microsoft/dynwinrt");
    fs::create_dir_all(runtime_node_modules.parent().unwrap()).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&runtime_pkg, &runtime_node_modules)
        .expect("symlink @microsoft/dynwinrt");

    let live_esm = r#"
import assert from 'node:assert/strict';
import { sameWinrtObject } from './_runtime.js';
import { sameWinrtObject as sameFromPkgRuntime } from '@winapp/bindings/runtime';
import { ProjectedLifetimeErrorCode } from './lifetime.js';
import {
  Calendar,
  PropertySet,
  PropertyValue,
  Uri,
  XmlDocument,
  createProjectedLifetimeScope,
  registerRuntimeClasses,
  releaseProjected,
  withProjectedLifetimeScope,
} from './index.js';

assert.equal(sameWinrtObject, sameFromPkgRuntime);

// 1. Direct Uri + Calendar + circular XmlDocument graph execution in native ESM.
const scope = createProjectedLifetimeScope();
let child;
try {
  const uri = new Uri('https://example.com/hello?a=1');
  assert.equal(uri.host, 'example.com');
  assert.equal(uri.path, '/hello');

  const cal = new Calendar();
  assert.ok(cal.year >= 2020);

  // XmlDocument <-> XmlElement <-> IXmlNode circular graph loads with zero TDZ errors.
  const xml = new XmlDocument();
  xml.loadXml('<root><item id="42">esm-ok</item></root>');
  assert.equal(xml.documentElement.tagName, 'root');
  assert.equal(xml.documentElement.innerText, 'esm-ok');

  // 2. Real Windows PropertySet Object auto-projection via on-demand self-registration + sameWinrtObject!
  const ps = new PropertySet();
  ps.insert('site', uri);
  const lookedUp = ps.lookup('site');
  assert.ok(lookedUp instanceof Uri, 'PropertySet.lookup() must auto-project to Uri via self-registration');
  assert.equal(lookedUp.host, 'example.com');
  assert.equal(sameWinrtObject(uri, lookedUp), true);
  assert.equal(sameWinrtObject(uri, cal), false);

  // 3. Tree-scoped child lifetime scope + run() + pendingAsyncCount/hasPendingAsync in native ESM!
  child = scope.createChildScope();
  assert.equal(child.pendingAsyncCount, 0);
  assert.equal(child.hasPendingAsync, false);
  const childHost = child.run(() => new Uri('https://child.example.test/x').host);
  assert.equal(childHost, 'child.example.test');
  assert.equal(child.disposed, false);

  // Explicit idempotent registerRuntimeClasses works cleanly; static-only PropertyValue is rejected.
  registerRuntimeClasses([Uri, Calendar, XmlDocument, PropertySet]);
  assert.throws(() => registerRuntimeClasses([PropertyValue]), TypeError);
} finally {
  scope.dispose();
}
assert.equal(child.disposed, true, 'disposing parent scope must recursively dispose child scope');
assert.throws(
  () => child.run(() => {}),
  (err) => err?.code === ProjectedLifetimeErrorCode.SCOPE_DISPOSED,
);

// 4. Async withProjectedLifetimeScope verifies real node:async_hooks AsyncLocalStorage in native ESM!
const asyncResult = await withProjectedLifetimeScope(async () => {
  const u1 = new Uri('https://one.example.test/a');
  await new Promise((r) => setTimeout(r, 10));
  const u2 = u1.combineUri('b/c');
  return u2.absoluteUri;
});
assert.equal(asyncResult, 'https://one.example.test/b/c');
"#;

    let run = Command::new("node")
        .args(["--input-type=module", "-e", live_esm])
        .current_dir(&out)
        .output()
        .expect("run live Node ESM test");
    assert!(
        run.status.success(),
        "Live Windows Node ESM runtime test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    // 8. Execute the real esbuild-bundled ESM outputs against live Windows WinRT!
    if esbuild.is_some() {
        let bundle_node_modules = tmp.path().join("node_modules/@microsoft/dynwinrt");
        fs::create_dir_all(bundle_node_modules.parent().unwrap()).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&runtime_pkg, &bundle_node_modules)
            .expect("symlink @microsoft/dynwinrt for esbuild bundle execution");

        for bundle_name in ["bundle_uri_only.mjs", "bundle_propset_uri.mjs"] {
            let run_bundle = Command::new("node")
                .arg(tmp.path().join(bundle_name))
                .current_dir(tmp.path())
                .output()
                .expect("execute esbuild bundle");
            assert!(
                run_bundle.status.success(),
                "Execution of esbuild bundle `{bundle_name}` failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&run_bundle.stdout),
                String::from_utf8_lossy(&run_bundle.stderr)
            );
        }
    }
}

#[test]
fn full_windows_foundation_namespace_esm_passes_strict_tsc() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("esm-windows-foundation");
    let out = tmp.path().join("gen");

    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Foundation",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("generate Windows.Foundation ESM");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    for rel in collect_js_files(&out) {
        let src = fs::read_to_string(out.join(&rel)).unwrap();
        assert!(!src.contains("require("), "{}", rel.display());
        assert!(!src.contains("exports."), "{}", rel.display());
        assert!(!src.contains("__DWRT_REF__"), "{}", rel.display());
    }

    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&out);
        for (module, resolution) in [("NodeNext", "NodeNext"), ("ESNext", "Bundler")] {
            let tsconfig = serde_json::json!({
                "compilerOptions": {
                    "target": "ES2022",
                    "module": module,
                    "moduleResolution": resolution,
                    "strict": true,
                    "verbatimModuleSyntax": true,
                    "skipLibCheck": false,
                    "noEmit": true,
                    "types": []
                },
                "include": ["**/*.d.ts"],
                "exclude": ["node_modules"]
            });
            let cfg_path = out.join(format!("tsconfig.{resolution}.json"));
            fs::write(&cfg_path, serde_json::to_vec_pretty(&tsconfig).unwrap()).unwrap();
            let result = support::tsc_command(&tsc)
                .args(["--noEmit", "-p"])
                .arg(&cfg_path)
                .current_dir(&out)
                .output()
                .expect("run tsc");
            assert!(
                result.status.success(),
                "Windows.Foundation strict tsc ({module}/{resolution}) failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}

#[test]
fn esm_on_demand_hierarchy_self_registration_and_manual_registration() {
    let tmp = support::TempDir::new("esm-hierarchy");
    let winmd = tmp.path().join("EsmHierarchy.winmd");
    fs::write(&winmd, build_hierarchy_winmd()).unwrap();
    let out = tmp.path().join("gen");

    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Ui",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--runtime-classes",
            "on-demand",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("run dynwinrt-codegen");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let derived_js = fs::read_to_string(out.join("contoso/ui/DerivedPanel.js")).unwrap();
    let derived_dts = fs::read_to_string(out.join("contoso/ui/DerivedPanel.d.ts")).unwrap();
    assert!(!derived_js.contains("_runtimeClassName"), "{derived_js}");
    assert!(
        !derived_js.contains("_ancestorRuntimeClasses"),
        "{derived_js}"
    );
    assert!(!derived_dts.contains("_runtimeClassName"), "{derived_dts}");
    assert!(
        !derived_dts.contains("_ancestorRuntimeClasses"),
        "{derived_dts}"
    );
    assert!(
        derived_js.contains(
            "static { registerRuntimeClass(\"Contoso.Ui.DerivedPanel\", this, [\"Contoso.Ui.BaseElement\"]); }"
        ),
        "{derived_js}"
    );

    write_mock_esm_runtime(&out);

    let script = r#"
import assert from 'node:assert/strict';
import * as rt from '@microsoft/dynwinrt';
import { Host } from './contoso/ui/Host.js';
import { BaseElement } from './contoso/ui/BaseElement.js';
import { registerRuntimeClass, registerRuntimeClasses } from './_runtime_classes.js';
import { createProjectedLifetimeScope, withProjectedLifetimeScope } from './lifetime.js';

const IID_BASE = '00001001-7100-4000-8010-000000000001';
const IID_DERIVED = '00001002-7100-4000-8010-000000000001';
const IID_OTHER = '00001004-7100-4000-8010-000000000001';
const IID_HOST = '00001005-7100-4000-8010-000000000001';

const host = Object.assign(Object.create(Host.prototype), { _obj: new rt.MockVal('Contoso.Ui.Host', [IID_HOST]) });

// 1. Before DerivedPanel is imported, it is NOT registered -> loadObject stays raw, getElement falls back to BaseElement.
const rawBefore = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
rt.__setReturn(rawBefore);
assert.equal(host.loadObject(), rawBefore);

const rawElemBefore = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
rt.__setReturn(rawElemBefore);
const fallbackElem = host.getElement();
assert.ok(fallbackElem instanceof BaseElement);

// 2. Dynamically importing DerivedPanel triggers static {} self-registration!
const { DerivedPanel } = await import('./contoso/ui/DerivedPanel.js');

const scope = createProjectedLifetimeScope();
let projectedPanelObj;
try {
  const rawPanel = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
  rt.__setReturn(rawPanel);
  const loaded = host.loadObject();
  assert.ok(loaded instanceof DerivedPanel, 'self-registered DerivedPanel must auto-project on Object return');
  assert.equal(rawPanel.released, 1, 'temp raw handle must be released');
  projectedPanelObj = loaded._obj;

  const rawElem = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
  rt.__setReturn(rawElem);
  const elem = host.getElement();
  assert.ok(elem instanceof DerivedPanel, 'self-registered DerivedPanel must auto-downcast unsealed BaseElement');
  assert.equal(rawElem.released, 1);

  // OtherThing is still unimported -> stays raw!
  const rawOther = new rt.MockVal('Contoso.Ui.OtherThing', [IID_OTHER]);
  rt.__setReturn(rawOther);
  assert.equal(host.loadObject(), rawOther);
} finally {
  scope.dispose();
}
assert.equal(projectedPanelObj.released, 1, 'ProjectedLifetimeScope.dispose must release projected handle');

// 3. Manual registerRuntimeClasses / registerRuntimeClass support constructors, loaders, tuples, and objects.
const { OtherThing } = await import('./contoso/ui/OtherThing.js');
registerRuntimeClasses([OtherThing]);
const rawOther2 = new rt.MockVal('Contoso.Ui.OtherThing', [IID_OTHER]);
rt.__setReturn(rawOther2);
assert.ok(host.loadObject() instanceof OtherThing);

// Unrelated OtherThing on BaseElement return still falls back to BaseElement (ancestors check).
const rawOtherAsBase = new rt.MockVal('Contoso.Ui.OtherThing', [IID_BASE, IID_OTHER]);
rt.__setReturn(rawOtherAsBase);
assert.ok(host.getElement() instanceof BaseElement);

// Lazy loader registration + object entry registration.
registerRuntimeClass('Contoso.Ui.CustomViaLoader', () => OtherThing);
const rawCustom = new rt.MockVal('Contoso.Ui.CustomViaLoader', [IID_OTHER]);
rt.__setReturn(rawCustom);
assert.ok(host.loadObject() instanceof OtherThing);

registerRuntimeClasses([
  ['Contoso.Ui.CustomTuple', () => DerivedPanel, ['Contoso.Ui.BaseElement']],
  { fullName: 'Contoso.Ui.CustomObj', load: () => OtherThing },
]);
const rawTuple = new rt.MockVal('Contoso.Ui.CustomTuple', [IID_BASE, IID_DERIVED]);
rt.__setReturn(rawTuple);
assert.ok(host.getElement() instanceof DerivedPanel);

// 4. Reject invalid registrations (including JS subclasses of generated classes!).
class JsSubclass extends DerivedPanel {}
assert.throws(() => registerRuntimeClasses([JsSubclass]), TypeError);
assert.throws(() => registerRuntimeClasses([{}]), TypeError);
assert.throws(() => registerRuntimeClass('', OtherThing), TypeError);
assert.throws(() => registerRuntimeClass('Contoso.Ui.Bad', 123), TypeError);

// 5. Async withProjectedLifetimeScope tracks and releases across await via real node:async_hooks.
let trackedAsyncObj;
await withProjectedLifetimeScope(async () => {
  const raw = new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]);
  rt.__setReturn(raw);
  await Promise.resolve();
  const projected = host.loadObject();
  assert.ok(projected instanceof DerivedPanel);
  trackedAsyncObj = projected._obj;
  assert.equal(trackedAsyncObj.released, 0);
});
assert.equal(trackedAsyncObj.released, 1, 'async withProjectedLifetimeScope must release on completion');
"#;

    let run = Command::new("node")
        .args(["--input-type=module", "-e", script])
        .current_dir(&out)
        .output()
        .expect("run Node ESM hierarchy test");
    assert!(
        run.status.success(),
        "Node ESM hierarchy test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn cjs_on_demand_and_esm_eager_combinations_work() {
    let tmp = support::TempDir::new("flag-combos");
    let winmd = tmp.path().join("EsmHierarchy.winmd");
    fs::write(&winmd, build_hierarchy_winmd()).unwrap();

    // Combination A: --module-format cjs --runtime-classes on-demand
    let cjs_out = tmp.path().join("cjs-on-demand");
    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Ui",
            "--lang",
            "js",
            "--module-format",
            "cjs",
            "--runtime-classes",
            "on-demand",
            "--output",
        ])
        .arg(&cjs_out)
        .output()
        .expect("run codegen cjs+on-demand");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let cjs_rc = fs::read_to_string(cjs_out.join("_runtime_classes.js")).unwrap();
    assert!(!cjs_rc.contains("./contoso/ui/DerivedPanel.js"));
    assert!(cjs_rc.contains("exports.registerRuntimeClasses = registerRuntimeClasses;"));
    assert!(cjs_out.join("_runtime_classes.d.ts").is_file());
    let cjs_index = fs::read_to_string(cjs_out.join("index.js")).unwrap();
    assert!(cjs_index.contains("registerRuntimeClasses"));

    write_mock_cjs_runtime(&cjs_out);
    let cjs_script = r#"
'use strict';
const assert = require('node:assert/strict');
const rt = require('@microsoft/dynwinrt');
const { Host } = require('./contoso/ui/Host.js');
const { BaseElement } = require('./contoso/ui/BaseElement.js');
const { registerRuntimeClasses } = require('./index.js');

const IID_BASE = '00001001-7100-4000-8010-000000000001';
const IID_DERIVED = '00001002-7100-4000-8010-000000000001';
const IID_HOST = '00001005-7100-4000-8010-000000000001';
const host = Object.assign(Object.create(Host.prototype), { _obj: new rt.MockVal('Contoso.Ui.Host', [IID_HOST]) });

// Before requiring DerivedPanel -> falls back to BaseElement.
rt.__setReturn(new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]));
assert.ok(host.getElement() instanceof BaseElement);

// Requiring DerivedPanel self-registers it, and registerRuntimeClasses works too.
const { DerivedPanel } = require('./contoso/ui/DerivedPanel.js');
rt.__setReturn(new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]));
assert.ok(host.getElement() instanceof DerivedPanel);
registerRuntimeClasses([DerivedPanel]);
"#;
    let cjs_run = Command::new("node")
        .args(["-e", cjs_script])
        .current_dir(&cjs_out)
        .output()
        .expect("run Node CJS on-demand test");
    assert!(
        cjs_run.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&cjs_run.stdout),
        String::from_utf8_lossy(&cjs_run.stderr)
    );

    // Combination B: --module-format esm --runtime-classes eager
    let esm_eager_out = tmp.path().join("esm-eager");
    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Ui",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--runtime-classes",
            "eager",
            "--output",
        ])
        .arg(&esm_eager_out)
        .output()
        .expect("run codegen esm+eager");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let esm_eager_rc = fs::read_to_string(esm_eager_out.join("_runtime_classes.js")).unwrap();
    assert!(esm_eager_rc.contains("import { DerivedPanel as "));
    assert!(!esm_eager_rc.contains("require("));
    assert!(!esm_eager_out.join("_runtime_classes.d.ts").exists());

    write_mock_esm_runtime(&esm_eager_out);
    let esm_eager_script = r#"
import assert from 'node:assert/strict';
import * as rt from '@microsoft/dynwinrt';
import { Host } from './contoso/ui/Host.js';

const IID_BASE = '00001001-7100-4000-8010-000000000001';
const IID_DERIVED = '00001002-7100-4000-8010-000000000001';
const IID_HOST = '00001005-7100-4000-8010-000000000001';
const host = Object.assign(Object.create(Host.prototype), { _obj: new rt.MockVal('Contoso.Ui.Host', [IID_HOST]) });

// Eager ESM registry already knows DerivedPanel without user importing DerivedPanel!
rt.__setReturn(new rt.MockVal('Contoso.Ui.DerivedPanel', [IID_BASE, IID_DERIVED]));
const elem = host.getElement();
assert.equal(elem.constructor.name, 'DerivedPanel');
"#;
    let esm_eager_run = Command::new("node")
        .args(["--input-type=module", "-e", esm_eager_script])
        .current_dir(&esm_eager_out)
        .output()
        .expect("run Node ESM eager test");
    assert!(
        esm_eager_run.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&esm_eager_run.stdout),
        String::from_utf8_lossy(&esm_eager_run.stderr)
    );
}

#[test]
fn incremental_esm_handles_collisions_and_rejects_mismatched_modes() {
    let tmp = support::TempDir::new("incremental-esm");
    let alpha_winmd = tmp.path().join("Alpha.winmd");
    let beta_winmd = tmp.path().join("Beta.winmd");
    fs::write(&alpha_winmd, build_single_widget_winmd("Alpha", 0x2001)).unwrap();
    fs::write(&beta_winmd, build_single_widget_winmd("Beta", 0x2002)).unwrap();

    let out = tmp.path().join("esm-out");

    // Pass 1: Alpha.Widget with --module-format esm
    let p1 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&alpha_winmd)
        .args([
            "--namespace",
            "Alpha",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("pass 1");
    assert!(
        p1.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&p1.stdout),
        String::from_utf8_lossy(&p1.stderr)
    );

    // Mismatch 1: Mixing default CJS into ESM output must fail closed!
    let bad_cjs = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&beta_winmd)
        .args(["--namespace", "Beta", "--lang", "js", "--output"])
        .arg(&out)
        .output()
        .expect("mismatch cjs");
    assert!(!bad_cjs.status.success(), "mixing cjs into esm must fail");
    let bad_cjs_err = String::from_utf8_lossy(&bad_cjs.stderr);
    assert!(
        bad_cjs_err.contains("--module-format esm") && bad_cjs_err.contains("--module-format cjs"),
        "{bad_cjs_err}"
    );
    assert!(
        !out.join("beta/Widget.js").exists(),
        "failed mismatch must not leave partial files"
    );

    // Mismatch 2: Mixing --runtime-classes eager into on-demand ESM output must fail closed!
    let bad_rc = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&beta_winmd)
        .args([
            "--namespace",
            "Beta",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--runtime-classes",
            "eager",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("mismatch runtime-classes");
    assert!(
        !bad_rc.status.success(),
        "mixing eager into on-demand must fail"
    );
    let bad_rc_err = String::from_utf8_lossy(&bad_rc.stderr);
    assert!(bad_rc_err.contains("--runtime-classes"), "{bad_rc_err}");

    // Pass 2: Matching --module-format esm succeeds and disambiguates AlphaWidget + BetaWidget!
    let p2 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&beta_winmd)
        .args([
            "--namespace",
            "Beta",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("pass 2");
    assert!(
        p2.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&p2.stdout),
        String::from_utf8_lossy(&p2.stderr)
    );

    let retained_alpha = fs::read_to_string(out.join("alpha/Widget.js")).unwrap();
    assert!(
        retained_alpha.contains("export { Widget as AlphaWidget };"),
        "{retained_alpha}"
    );
    assert!(!retained_alpha.contains("exports."), "{retained_alpha}");

    let beta_js = fs::read_to_string(out.join("beta/Widget.js")).unwrap();
    assert!(
        beta_js.contains("export { BetaWidget as Widget };"),
        "{beta_js}"
    );
    assert!(!beta_js.contains("exports."), "{beta_js}");

    write_mock_esm_runtime(&out);
    let node_check = Command::new("node")
        .args([
            "--input-type=module",
            "-e",
            "import assert from 'node:assert/strict';\n\
             import * as rt from '@microsoft/dynwinrt';\n\
             import { AlphaWidget, BetaWidget, registerRuntimeClasses } from './index.js';\n\
             import { projectOwnedObject } from './_runtime_classes.js';\n\
             registerRuntimeClasses([AlphaWidget, BetaWidget]);\n\
             const a = projectOwnedObject(new rt.MockVal('Alpha.Widget', ['00002001-7100-4000-8010-000000000001']));\n\
             const b = projectOwnedObject(new rt.MockVal('Beta.Widget', ['00002002-7100-4000-8010-000000000001']));\n\
             assert.ok(a instanceof AlphaWidget);\n\
             assert.ok(b instanceof BetaWidget);\n",
        ])
        .current_dir(&out)
        .output()
        .expect("run incremental ESM Node test");
    assert!(
        node_check.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&node_check.stdout),
        String::from_utf8_lossy(&node_check.stderr)
    );

    if let Some(tsc) = support::resolve_tsc() {
        let _ = fs::remove_dir_all(out.join("node_modules"));
        support::write_winrt_runtime_stub(&out);
        fs::write(
            out.join("check_incremental.ts"),
            "import { AlphaWidget, BetaWidget, registerRuntimeClasses } from './index.js';\n\
             registerRuntimeClasses([AlphaWidget, BetaWidget]);\n",
        )
        .unwrap();
        support::run_strict_tsc(&tsc, &out);
    }

    // Reverse mismatch: Pass 1 CJS -> Pass 2 ESM fails closed!
    let cjs_out = tmp.path().join("cjs-out");
    let c1 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&alpha_winmd)
        .args(["--namespace", "Alpha", "--lang", "js", "--output"])
        .arg(&cjs_out)
        .output()
        .expect("cjs pass 1");
    assert!(c1.status.success());

    let c2 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&beta_winmd)
        .args([
            "--namespace",
            "Beta",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(&cjs_out)
        .output()
        .expect("cjs -> esm mismatch");
    assert!(!c2.status.success(), "mixing esm into cjs must fail");
}

#[test]
fn cli_rejects_unsupported_targets_and_advertises_capabilities() {
    let tmp = support::TempDir::new("cli-fail-closed");
    let winmd = tmp.path().join("Alpha.winmd");
    fs::write(&winmd, build_single_widget_winmd("Alpha", 0x3001)).unwrap();

    // 1. Capabilities include new JS flags.
    let caps = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .arg("capabilities")
        .output()
        .expect("capabilities");
    assert!(caps.status.success());
    let caps_out = String::from_utf8_lossy(&caps.stdout);
    assert!(caps_out.lines().any(|l| l == "javascript.module-format"));
    assert!(caps_out.lines().any(|l| l == "javascript.runtime-classes"));

    // 2. --lang py + --module-format esm -> fail closed.
    let py_mod = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Alpha",
            "--lang",
            "py",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(tmp.path().join("py1"))
        .output()
        .expect("py module-format");
    assert!(!py_mod.status.success());
    assert!(String::from_utf8_lossy(&py_mod.stderr).contains("--module-format requires --lang js"));

    // 3. --lang py + --runtime-classes on-demand -> fail closed.
    let py_rc = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Alpha",
            "--lang",
            "py",
            "--runtime-classes",
            "on-demand",
            "--output",
        ])
        .arg(tmp.path().join("py2"))
        .output()
        .expect("py runtime-classes");
    assert!(!py_rc.status.success());
    assert!(
        String::from_utf8_lossy(&py_rc.stderr).contains("--runtime-classes requires --lang js")
    );

    // 4. Classic COM with --module-format esm -> fail closed (unconditional synthetic COM WinMD).
    let com_winmd = tmp.path().join("SynthCom.winmd");
    fs::write(&com_winmd, build_synthetic_classic_com_winmd()).unwrap();
    let synth_com_esm = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&com_winmd)
        .args([
            "--class-name",
            "Windows.Win32.System.ComTest.ISimpleCom",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(tmp.path().join("synth-com-esm"))
        .output()
        .expect("synth com esm");
    assert!(
        !synth_com_esm.status.success(),
        "Classic COM with --module-format esm must fail closed"
    );
    let synth_com_err = String::from_utf8_lossy(&synth_com_esm.stderr);
    assert!(
        synth_com_err.contains("--module-format esm is currently supported only for WinRT"),
        "{synth_com_err}"
    );

    // 5. Real Windows.Win32.winmd Classic COM with --module-format esm (when available).
    if let Some(win32_winmd) = support::resolve_win32_winmd() {
        let com_esm = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&win32_winmd)
            .args([
                "--class-name",
                "Windows.Win32.UI.Shell.ITaskbarList3",
                "--lang",
                "js",
                "--module-format",
                "esm",
                "--output",
            ])
            .arg(tmp.path().join("com-esm"))
            .output()
            .expect("com esm");
        assert!(!com_esm.status.success());
        assert!(
            String::from_utf8_lossy(&com_esm.stderr)
                .contains("--module-format esm is currently supported only for WinRT")
        );
    }
}

fn build_colliding_statics_winmd() -> Vec<u8> {
    let mut file = writer::File::new("CollidingStatics");
    let ns = "Contoso.Meta";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot
        | MethodAttributes::SpecialName;

    let idef = file.TypeDef(
        ns,
        "ICollidingStatics",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(idef), 0x5001);
    file.MethodDef(
        "get_Id",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::I32,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );

    let istat = file.TypeDef(
        ns,
        "ICollidingStaticsStatics",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(istat), 0x5002);
    file.MethodDef(
        "get__runtimeClassName",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::String,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        "get__ancestorRuntimeClasses",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::String,
            types: vec![],
        },
        method_flags,
        MethodImplAttributes::default(),
    );

    let cls = file.TypeDef(
        ns,
        "CollidingStatics",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
    );
    let impl_def = file.InterfaceImpl(cls, &Type::named(ns, "ICollidingStatics"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(impl_def));

    let static_attr = file.TypeRef("Windows.Foundation.Metadata", "StaticAttribute");
    let static_ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::named("System", "Type"), Type::U32],
        },
        writer::MemberRefParent::TypeRef(static_attr),
    );
    file.Attribute(
        writer::HasAttribute::TypeDef(cls),
        writer::AttributeType::MemberRef(static_ctor),
        &[
            (
                String::new(),
                Value::Utf8("Contoso.Meta.ICollidingStaticsStatics".into()),
            ),
            (String::new(), Value::U32(1)),
        ],
    );

    file.into_stream()
}

fn build_reserved_root_collision_winmd() -> Vec<u8> {
    let mut file = writer::File::new("ReservedCollision");
    let ns = "Contoso";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    for (idx, name) in ["registerRuntimeClass", "registerRuntimeClasses"]
        .iter()
        .enumerate()
    {
        let iface_name = format!("I{name}");
        let idef = file.TypeDef(
            ns,
            &iface_name,
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        add_guid(
            &mut file,
            writer::HasAttribute::TypeDef(idef),
            0x6001 + idx as u32,
        );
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
        let cls = file.TypeDef(
            ns,
            name,
            writer::TypeDefOrRef::TypeRef(obj_ref),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let impl_def = file.InterfaceImpl(cls, &Type::named(ns, &iface_name));
        add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(impl_def));
    }

    file.into_stream()
}

fn build_minimal_pe_dll(machine: u16) -> Vec<u8> {
    fn u16_at(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn u32_at(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut bytes = vec![0; 0x600];
    bytes[0..2].copy_from_slice(b"MZ");
    u32_at(&mut bytes, 0x3c, 0x80);
    bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
    u16_at(&mut bytes, 0x84, machine);
    u16_at(&mut bytes, 0x86, 1);
    let pe32 = machine == 0x014c;
    let optional_size = if pe32 { 0xe0 } else { 0xf0 };
    u16_at(&mut bytes, 0x94, optional_size);
    u16_at(&mut bytes, 0x96, 0x2022);
    let optional = 0x98;
    u16_at(&mut bytes, optional, if pe32 { 0x10b } else { 0x20b });
    u32_at(&mut bytes, optional + 16, 0x1100);
    u32_at(&mut bytes, optional + 20, 0x1000);
    u32_at(&mut bytes, optional + 32, 0x1000);
    u32_at(&mut bytes, optional + 36, 0x200);
    u32_at(&mut bytes, optional + 56, 0x2000);
    u32_at(&mut bytes, optional + 60, 0x200);
    u16_at(&mut bytes, optional + 68, 3);
    let directories = optional + if pe32 { 96 } else { 112 };
    u32_at(&mut bytes, directories - 4, 16);
    u32_at(&mut bytes, directories, 0x1000);
    u32_at(&mut bytes, directories + 4, 0xa0);
    let section = optional + usize::from(optional_size);
    bytes[section..section + 5].copy_from_slice(b".text");
    u32_at(&mut bytes, section + 8, 0x400);
    u32_at(&mut bytes, section + 12, 0x1000);
    u32_at(&mut bytes, section + 16, 0x400);
    u32_at(&mut bytes, section + 20, 0x200);
    u32_at(&mut bytes, section + 36, 0x60000020);
    u32_at(&mut bytes, 0x20c, 0x1060);
    u32_at(&mut bytes, 0x210, 1);
    u32_at(&mut bytes, 0x214, 1);
    u32_at(&mut bytes, 0x218, 1);
    u32_at(&mut bytes, 0x21c, 0x1030);
    u32_at(&mut bytes, 0x220, 0x1034);
    u32_at(&mut bytes, 0x224, 0x1038);
    u32_at(&mut bytes, 0x230, 0x1100);
    u32_at(&mut bytes, 0x234, 0x1080);
    bytes[0x260..0x26c].copy_from_slice(b"fixture.dll\0");
    let export = b"MddBootstrapInitialize2\0";
    bytes[0x280..0x280 + export.len()].copy_from_slice(export);
    bytes[0x300] = 0xc3;
    bytes
}

#[test]
fn on_demand_preserves_winrt_static_getters_named_runtime_class_metadata() {
    let tmp = support::TempDir::new("static-meta-collision");
    let winmd = tmp.path().join("CollidingStatics.winmd");
    fs::write(&winmd, build_colliding_statics_winmd()).unwrap();
    let out = tmp.path().join("gen");

    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Meta",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--runtime-classes",
            "on-demand",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("generate CollidingStatics");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let cls_js = fs::read_to_string(out.join("contoso/meta/CollidingStatics.js")).unwrap();
    let cls_dts = fs::read_to_string(out.join("contoso/meta/CollidingStatics.d.ts")).unwrap();
    assert!(
        cls_js.contains("static get _runtimeClassName()"),
        "{cls_js}"
    );
    assert!(
        cls_js.contains("static get _ancestorRuntimeClasses()"),
        "{cls_js}"
    );
    assert!(
        !cls_js.contains("static _runtimeClassName ="),
        "must not emit colliding static field:\n{cls_js}"
    );
    assert!(
        !cls_js.contains("static _ancestorRuntimeClasses ="),
        "must not emit colliding static field:\n{cls_js}"
    );
    assert_eq!(
        cls_dts.matches("_runtimeClassName").count(),
        1,
        "must not duplicate _runtimeClassName in .d.ts:\n{cls_dts}"
    );
    assert_eq!(
        cls_dts.matches("_ancestorRuntimeClasses").count(),
        1,
        "must not duplicate _ancestorRuntimeClasses in .d.ts:\n{cls_dts}"
    );

    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&out);
        fs::write(
            out.join("check_static_collision.ts"),
            "import { CollidingStatics, registerRuntimeClasses } from './index.js';\n\
             const name: string = CollidingStatics._runtimeClassName;\n\
             const ancestors: string = CollidingStatics._ancestorRuntimeClasses;\n\
             registerRuntimeClasses([CollidingStatics]);\n\
             void [name, ancestors];\n",
        )
        .unwrap();
        support::run_strict_tsc(&tsc, &out);
        let _ = fs::remove_dir_all(out.join("node_modules"));
    }

    // Live Node ESM runtime test: WinRT static getters work AND WeakMap registration works!
    let mock_pkg = out.join("node_modules/@microsoft/dynwinrt");
    fs::create_dir_all(&mock_pkg).unwrap();
    fs::write(
        mock_pkg.join("package.json"),
        r#"{"name":"@microsoft/dynwinrt","type":"module","main":"index.js","exports":{".":"./index.js"}}"#,
    )
    .unwrap();
    crate::mock_winrt_support(&mock_pkg, true);
    fs::write(
        mock_pkg.join("index.js"),
        r#"
export class WinGuid {
  constructor(s) { this.s = s; }
  static parse(s) { return new WinGuid(s); }
}
export class MockVal {
  constructor(rcName, supportedIids, strVal = '') {
    this._rcName = rcName;
    this._iids = new Set(supportedIids || []);
    this._strVal = strVal;
  }
  isNull() { return false; }
  getRuntimeClassName() { return this._rcName; }
  cast(iid) {
    if (!this._iids.has(iid.s)) throw new Error('E_NOINTERFACE: ' + iid.s);
    return new MockVal(this._rcName, [...this._iids], this._strVal);
  }
  release() {}
  toString() { return this._strVal; }
  static activationFactory() { return new MockVal('Factory', ['00005002-7100-4000-8010-000000000001']); }
}
export const DynWinRtValue = MockVal;
const sig = { addIn() { return this; }, addOut() { return this; } };
export function DynWinRtMethodSig() { return sig; }
export const DynWinRtArray = {};
export const DynWinRtDelegate = {};
export const DynWinRtInterfacePlan = {};
export const DynWinRtImplementation = {};
export const DynWinRtImplementationHandle = {};
export const DynWinRtType = {
  hstring() { return 'str'; },
  i32() { return 'i32'; },
  interface(g) { return g; },
  registerInterface() {
    return {
      addMethod() { return this; },
      method(slot) {
        return {
          getString() { return slot === 6 ? 'winrt-getter-name' : 'winrt-getter-ancestors'; },
          invoke() { return new MockVal(null, [], slot === 6 ? 'winrt-getter-name' : 'winrt-getter-ancestors'); },
        };
      },
    };
  },
};
"#,
    )
    .unwrap();

    let run = Command::new("node")
        .args([
            "--input-type=module",
            "-e",
            "import assert from 'node:assert/strict';\n\
             import * as rt from '@microsoft/dynwinrt';\n\
             import { CollidingStatics, registerRuntimeClasses } from './index.js';\n\
             import { projectOwnedObject } from './_runtime_classes.js';\n\
             assert.equal(CollidingStatics._runtimeClassName, 'winrt-getter-name');\n\
             assert.equal(CollidingStatics._ancestorRuntimeClasses, 'winrt-getter-ancestors');\n\
             registerRuntimeClasses([CollidingStatics]);\n\
             const projected = projectOwnedObject(new rt.MockVal('Contoso.Meta.CollidingStatics', ['00005001-7100-4000-8010-000000000001']));\n\
             assert.ok(projected instanceof CollidingStatics);\n",
        ])
        .current_dir(&out)
        .output()
        .expect("run CollidingStatics Node test");
    assert!(
        run.status.success(),
        "CollidingStatics Node ESM test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn on_demand_reserves_register_runtime_class_root_exports_and_disambiguates_classes() {
    let tmp = support::TempDir::new("reserved-root-exports");
    let winmd = tmp.path().join("ReservedCollision.winmd");
    let extra_winmd = tmp.path().join("Extra.winmd");
    fs::write(&winmd, build_reserved_root_collision_winmd()).unwrap();
    fs::write(&extra_winmd, build_single_widget_winmd("Extra", 0x6010)).unwrap();

    for format in ["esm", "cjs"] {
        let out = tmp.path().join(format!("gen-{format}"));
        let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&winmd)
            .args([
                "--namespace",
                "Contoso",
                "--lang",
                "js",
                "--module-format",
                format,
                "--runtime-classes",
                "on-demand",
                "--output",
            ])
            .arg(&out)
            .output()
            .expect("generate reserved collision package");
        assert!(
            status.status.success(),
            "format={format}:\n{}\n{}",
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );

        let index_dts = fs::read_to_string(out.join("index.d.ts")).unwrap();
        assert!(
            index_dts.contains(
                "export { registerRuntimeClass, registerRuntimeClasses } from './_runtime_classes.js';"
            ),
            "format={format} index.d.ts must preserve runtime-class helpers:\n{index_dts}"
        );
        assert!(
            index_dts.contains("ContosoregisterRuntimeClass"),
            "format={format} index.d.ts must disambiguate colliding class:\n{index_dts}"
        );
        assert!(
            index_dts.contains("ContosoregisterRuntimeClasses"),
            "format={format} index.d.ts must disambiguate colliding class:\n{index_dts}"
        );

        // Incremental 2nd pass must validate persisted reserved names deterministically!
        let p2 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
            .args(["generate", "--winmd"])
            .arg(&extra_winmd)
            .args([
                "--namespace",
                "Extra",
                "--lang",
                "js",
                "--module-format",
                format,
                "--runtime-classes",
                "on-demand",
                "--output",
            ])
            .arg(&out)
            .output()
            .expect("incremental pass 2");
        assert!(
            p2.status.success(),
            "incremental pass 2 (format={format}) failed:\n{}\n{}",
            String::from_utf8_lossy(&p2.stdout),
            String::from_utf8_lossy(&p2.stderr)
        );

        if let Some(tsc) = support::resolve_tsc() {
            support::write_winrt_runtime_stub(&out);
            fs::write(
                out.join("check_reserved.ts"),
                "import {\n\
                   ContosoregisterRuntimeClass,\n\
                   ContosoregisterRuntimeClasses,\n\
                   Widget,\n\
                   registerRuntimeClass,\n\
                   registerRuntimeClasses,\n\
                 } from './index.js';\n\
                 registerRuntimeClass('Contoso.registerRuntimeClass', ContosoregisterRuntimeClass);\n\
                 registerRuntimeClasses([ContosoregisterRuntimeClass, ContosoregisterRuntimeClasses, Widget]);\n",
            )
            .unwrap();
            support::run_strict_tsc(&tsc, &out);
            let _ = fs::remove_dir_all(out.join("node_modules"));
        }

        if format == "esm" {
            write_mock_esm_runtime(&out);
            let run = Command::new("node")
                .args([
                    "--input-type=module",
                    "-e",
                    "import assert from 'node:assert/strict';\n\
                     import * as rt from '@microsoft/dynwinrt';\n\
                     import { ContosoregisterRuntimeClass, ContosoregisterRuntimeClasses, registerRuntimeClass, registerRuntimeClasses } from './index.js';\n\
                     import { projectOwnedObject } from './_runtime_classes.js';\n\
                     assert.equal(typeof registerRuntimeClass, 'function');\n\
                     assert.equal(typeof registerRuntimeClasses, 'function');\n\
                     registerRuntimeClasses([ContosoregisterRuntimeClass, ContosoregisterRuntimeClasses]);\n\
                     const a = projectOwnedObject(new rt.MockVal('Contoso.registerRuntimeClass', ['00006001-7100-4000-8010-000000000001']));\n\
                     const b = projectOwnedObject(new rt.MockVal('Contoso.registerRuntimeClasses', ['00006002-7100-4000-8010-000000000001']));\n\
                     assert.ok(a instanceof ContosoregisterRuntimeClass);\n\
                     assert.ok(b instanceof ContosoregisterRuntimeClasses);\n",
                ])
                .current_dir(&out)
                .output()
                .expect("run ESM reserved collision Node test");
            assert!(
                run.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            );
        } else {
            write_mock_cjs_runtime(&out);
            let run = Command::new("node")
                .args([
                    "-e",
                    "'use strict';\n\
                     const assert = require('node:assert/strict');\n\
                     const rt = require('@microsoft/dynwinrt');\n\
                     const { ContosoregisterRuntimeClass, ContosoregisterRuntimeClasses, registerRuntimeClass, registerRuntimeClasses } = require('./index.js');\n\
                     const { projectOwnedObject } = require('./_runtime_classes.js');\n\
                     assert.equal(typeof registerRuntimeClass, 'function');\n\
                     assert.equal(typeof registerRuntimeClasses, 'function');\n\
                     registerRuntimeClasses([ContosoregisterRuntimeClass, ContosoregisterRuntimeClasses]);\n\
                     const a = projectOwnedObject(new rt.MockVal('Contoso.registerRuntimeClass', ['00006001-7100-4000-8010-000000000001']));\n\
                     const b = projectOwnedObject(new rt.MockVal('Contoso.registerRuntimeClasses', ['00006002-7100-4000-8010-000000000001']));\n\
                     assert.ok(a instanceof ContosoregisterRuntimeClass);\n\
                     assert.ok(b instanceof ContosoregisterRuntimeClasses);\n",
                ])
                .current_dir(&out)
                .output()
                .expect("run CJS reserved collision Node test");
            assert!(
                run.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            );
        }
    }
}

#[test]
fn bootstrapped_esm_uses_scoped_side_effects_array_and_treeshakes_unused_classes_in_esbuild() {
    let Some(winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let tmp = support::TempDir::new("bootstrapped-esm-treeshake");
    let inputs = tmp.path().join("inputs");
    for (arch, machine) in [("x64", 0x8664u16), ("arm64", 0xaa64u16)] {
        let dir = inputs.join(arch);
        fs::create_dir_all(&dir).unwrap();
        let pe = build_minimal_pe_dll(machine);
        fs::write(dir.join("Microsoft.WindowsAppRuntime.Bootstrap.dll"), &pe).unwrap();
        fs::write(dir.join("Contoso.Component.dll"), &pe).unwrap();
    }

    // 1. WinAppSDK-only ESM package -> sideEffects: ["./_winappsdk.cjs"]
    let wasdk_out = tmp.path().join("wasdk-only");
    let s1 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Globalization.Calendar",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--winappsdk-version",
            "2.5",
            "--winappsdk-bootstrap-path",
        ])
        .arg(inputs.join("x64/Microsoft.WindowsAppRuntime.Bootstrap.dll"))
        .arg("--winappsdk-bootstrap-path")
        .arg(inputs.join("arm64/Microsoft.WindowsAppRuntime.Bootstrap.dll"))
        .args(["--output"])
        .arg(&wasdk_out)
        .output()
        .expect("generate WinAppSDK-only ESM");
    assert!(
        s1.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&s1.stdout),
        String::from_utf8_lossy(&s1.stderr)
    );
    let wasdk_pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(wasdk_out.join("package.json")).unwrap()).unwrap();
    assert_eq!(wasdk_pkg["type"], "module");
    assert_eq!(
        wasdk_pkg["sideEffects"],
        serde_json::json!(["./_winappsdk.js"])
    );
    assert!(wasdk_out.join("_winappsdk.js").is_file());
    assert!(!wasdk_out.join("_winappsdk.cjs").exists());

    // 2. Native-DLL-only ESM package -> sideEffects: ["./_native_dlls.js"]
    let native_out = tmp.path().join("native-only");
    let s2 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Globalization.Calendar",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--native-dll-path",
        ])
        .arg(inputs.join("x64/Contoso.Component.dll"))
        .arg("--native-dll-path")
        .arg(inputs.join("arm64/Contoso.Component.dll"))
        .args(["--output"])
        .arg(&native_out)
        .output()
        .expect("generate native-DLL-only ESM");
    assert!(
        s2.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&s2.stdout),
        String::from_utf8_lossy(&s2.stderr)
    );
    let native_pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(native_out.join("package.json")).unwrap())
            .unwrap();
    assert_eq!(native_pkg["type"], "module");
    assert_eq!(
        native_pkg["sideEffects"],
        serde_json::json!(["./_native_dlls.js"])
    );
    assert!(native_out.join("_native_dlls.js").is_file());
    assert!(!native_out.join("_native_dlls.cjs").exists());

    // 3. Combined WinAppSDK + native-DLL ESM package -> sideEffects: ["./_native_dlls.js", "./_winappsdk.js"]
    let both_out = tmp.path().join("both");
    let s3 = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Uri,Windows.Globalization.Calendar,Windows.Data.Xml.Dom.XmlDocument",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--winappsdk-version",
            "2.5",
            "--winappsdk-bootstrap-path",
        ])
        .arg(inputs.join("x64/Microsoft.WindowsAppRuntime.Bootstrap.dll"))
        .arg("--winappsdk-bootstrap-path")
        .arg(inputs.join("arm64/Microsoft.WindowsAppRuntime.Bootstrap.dll"))
        .arg("--native-dll-path")
        .arg(inputs.join("x64/Contoso.Component.dll"))
        .arg("--native-dll-path")
        .arg(inputs.join("arm64/Contoso.Component.dll"))
        .args(["--output"])
        .arg(&both_out)
        .output()
        .expect("generate combined WinAppSDK + native-DLL ESM");
    assert!(
        s3.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&s3.stdout),
        String::from_utf8_lossy(&s3.stderr)
    );

    let both_pkg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(both_out.join("package.json")).unwrap()).unwrap();
    assert_eq!(both_pkg["type"], "module");
    assert_eq!(
        both_pkg["sideEffects"],
        serde_json::json!(["./_native_dlls.js", "./_winappsdk.js"])
    );
    assert!(both_out.join("_winappsdk.js").is_file());
    assert!(both_out.join("_native_dlls.js").is_file());
    assert!(!both_out.join("_winappsdk.cjs").exists());
    assert!(!both_out.join("_native_dlls.cjs").exists());

    // Incremental pass without re-passing bootstrap/native-dll flags preserves ESM registrars cleanly!
    let s3_inc = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--class-name",
            "Windows.Foundation.Collections.PropertySet",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(&both_out)
        .output()
        .expect("incremental pass on bootstrapped ESM");
    assert!(
        s3_inc.status.success(),
        "incremental bootstrapped ESM pass failed:\n{}\n{}",
        String::from_utf8_lossy(&s3_inc.stdout),
        String::from_utf8_lossy(&s3_inc.stderr)
    );

    for rel in [
        "_winappsdk.js",
        "_native_dlls.js",
        "index.js",
        "windows/foundation/Uri.js",
    ] {
        let src = fs::read_to_string(both_out.join(rel)).unwrap();
        assert!(
            !src.contains("require("),
            "ESM file {rel} must not use require():\n{src}"
        );
    }
    let uri_js = fs::read_to_string(both_out.join("windows/foundation/Uri.js")).unwrap();
    assert!(uri_js.contains("import '../../_winappsdk.js';"), "{uri_js}");
    assert!(
        uri_js.contains("import '../../_native_dlls.js';"),
        "{uri_js}"
    );
    let wasdk_js = fs::read_to_string(both_out.join("_winappsdk.js")).unwrap();
    assert!(!wasdk_js.contains("import './_winappsdk.js'"), "{wasdk_js}");
    assert!(
        !wasdk_js.contains("import './_native_dlls.js'"),
        "{wasdk_js}"
    );
    let native_js = fs::read_to_string(both_out.join("_native_dlls.js")).unwrap();
    assert!(
        !native_js.contains("import './_native_dlls.js'"),
        "{native_js}"
    );
    assert!(
        !native_js.contains("import './_winappsdk.js'"),
        "{native_js}"
    );

    // 4. Live esbuild bundling AND actual `node bundle.mjs` execution for both root & subpath imports!
    let Some(esbuild) = find_runnable_esbuild() else {
        assert!(
            !require_js_runtime(),
            "DYNWINRT_REQUIRE_JS_RUNTIME=1 requires runnable esbuild to verify bootstrapped ESM tree-shaking"
        );
        return;
    };

    let exec_dir = tmp.path().join("bundle-exec");
    fs::create_dir_all(&exec_dir).unwrap();
    fn copy_dir_recursive(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let target = dst.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    copy_dir_recursive(&both_out.join("_native"), &exec_dir.join("_native"));

    let ext_rt = exec_dir.join("node_modules/@microsoft/dynwinrt");
    fs::create_dir_all(&ext_rt).unwrap();
    fs::write(
        ext_rt.join("package.json"),
        r#"{
  "name": "@microsoft/dynwinrt",
  "type": "module",
  "exports": {
    ".": "./index.js",
    "./winappsdk": "./winappsdk.js"
  }
}"#,
    )
    .unwrap();
    crate::mock_winrt_support(&ext_rt, true);
    fs::write(
        ext_rt.join("index.js"),
        r#"
export const recordedDllDirs = [];
export function addComponentDllDirectory(dir) { recordedDllDirs.push(dir); }
export class WinGuid { static parse(s) { return s; } }
export class DynWinRtValue {
  static activationFactory() { return { cast() { return { release() {} }; }, release() {} }; }
  static hstring(s) { return s; }
}
export function DynWinRtMethodSig() { return { addIn() { return this; }, addOut() { return this; } }; }
export const DynWinRtArray = {};
export const DynWinRtDelegate = {};
export const DynWinRtInterfacePlan = {};
export const DynWinRtImplementation = {};
export const DynWinRtImplementationHandle = {};
export const DynWinRtType = {
  hstring() { return 'str'; },
  i32() { return 'i32'; },
  u32() { return 'u32'; },
  boolType() { return 'bool'; },
  interface(g) { return g; },
  runtimeClass(n, d) { return { n, d }; },
  arrayType(e) { return ['arr', e]; },
  parameterized(g, a) { return { iid() { return g; }, a }; },
  registerInterface() { return { addMethod() { return this; }, method() { return { invoke() { return {}; } }; } }; },
};
"#,
    )
    .unwrap();
    fs::write(
        ext_rt.join("winappsdk.js"),
        r#"
export const recordedConfigs = [];
export function __registerWinAppSdkConfig(file, config) {
  recordedConfigs.push({ file, config });
}
"#,
    )
    .unwrap();

    let index_spec = both_out
        .join("index.js")
        .to_string_lossy()
        .replace('\\', "/");
    let subpath_spec = both_out
        .join("windows/foundation/Uri.js")
        .to_string_lossy()
        .replace('\\', "/");

    for (label, import_spec) in [("root", index_spec), ("subpath", subpath_spec)] {
        let entry = tmp.path().join(format!("entry_{label}.mjs"));
        let bundle = exec_dir.join(format!("bundle_{label}.mjs"));
        fs::write(
            &entry,
            format!(
                "import assert from 'node:assert/strict';\n\
                 import {{ recordedDllDirs }} from '@microsoft/dynwinrt';\n\
                 import {{ recordedConfigs }} from '@microsoft/dynwinrt/winappsdk';\n\
                 import {{ Uri }} from '{import_spec}';\n\
                 assert.equal(typeof Uri, 'function');\n\
                 assert.equal(recordedConfigs.length, 1, 'WinAppSDK config must register once');\n\
                 assert.equal(recordedConfigs[0].config.major, 2);\n\
                 assert.equal(recordedConfigs[0].config.minor, 5);\n\
                 assert.equal(recordedDllDirs.length, 1, 'Native component DLL directory must register once');\n\
                 assert.ok(recordedDllDirs[0].endsWith(process.arch), recordedDllDirs[0]);\n"
            ),
        )
        .unwrap();

        let mut cmd = if esbuild
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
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
                "--external:@microsoft/dynwinrt/winappsdk",
                "--tree-shaking=true",
            ])
            .arg(format!("--outfile={}", bundle.display()))
            .output()
            .expect("run esbuild on bootstrapped ESM package");
        assert!(
            res.status.success(),
            "esbuild ({label}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );

        let bundled = fs::read_to_string(&bundle).unwrap();
        assert!(
            !bundled.contains("__commonJS"),
            "ESM bundle ({label}) must not wrap registrars in __commonJS:\n{bundled}"
        );
        assert!(
            bundled.contains("__registerWinAppSdkConfig"),
            "esbuild ({label}) must preserve _winappsdk.js side effect:\n{bundled}"
        );
        assert!(
            bundled.contains("registerNativeDlls"),
            "esbuild ({label}) must preserve _native_dlls.js side effect:\n{bundled}"
        );
        assert!(bundled.contains("Windows.Foundation.Uri"));
        assert!(
            !bundled.contains("Windows.Globalization.Calendar"),
            "unused Calendar must be tree-shaken out ({label})"
        );
        assert!(
            !bundled.contains("Windows.Data.Xml.Dom.XmlDocument"),
            "unused XmlDocument must be tree-shaken out ({label})"
        );
        assert!(
            !bundled.contains("Windows.Foundation.Collections.PropertySet"),
            "unused PropertySet must be tree-shaken out ({label})"
        );

        // Execute `node bundle.mjs` to prove zero Dynamic require errors and live registration!
        let run = Command::new("node")
            .arg(&bundle)
            .current_dir(&exec_dir)
            .output()
            .expect("execute bootstrapped ESM bundle in Node");
        assert!(
            run.status.success(),
            "Executing bootstrapped ESM bundle ({label}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

fn build_brand_ident_collision_winmd() -> Vec<u8> {
    let mut file = writer::File::new("BrandCollision");
    let ns = "Contoso.Brand";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let method_flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot;

    for (idx, name) in [
        "_DynWinRtProjectableRuntimeClassKey",
        "_dynwinrtProjectableRuntimeClass",
    ]
    .iter()
    .enumerate()
    {
        let iface_name = format!("I{name}");
        let idef = file.TypeDef(
            ns,
            &iface_name,
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        add_guid(
            &mut file,
            writer::HasAttribute::TypeDef(idef),
            0x7001 + idx as u32,
        );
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
        let cls = file.TypeDef(
            ns,
            name,
            writer::TypeDefOrRef::TypeRef(obj_ref),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let impl_def = file.InterfaceImpl(cls, &Type::named(ns, &iface_name));
        add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(impl_def));
    }

    file.into_stream()
}

#[test]
fn on_demand_brand_identifiers_avoid_collisions_with_winrt_class_names() {
    let tmp = support::TempDir::new("brand-ident-collision");
    let winmd = tmp.path().join("BrandCollision.winmd");
    fs::write(&winmd, build_brand_ident_collision_winmd()).unwrap();
    let out = tmp.path().join("gen");

    let status = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Contoso.Brand",
            "--lang",
            "js",
            "--module-format",
            "esm",
            "--output",
        ])
        .arg(&out)
        .output()
        .expect("generate BrandCollision ESM");
    assert!(
        status.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let key_dts =
        fs::read_to_string(out.join("contoso/brand/_DynWinRtProjectableRuntimeClassKey.d.ts"))
            .unwrap();
    assert!(
        key_dts.contains(
            "import type { _DynWinRtProjectableRuntimeClassKey as _DynWinRtProjectableRuntimeClassKey_1 } from '../../_runtime_classes.js';"
        ),
        "{key_dts}"
    );
    assert!(
        key_dts.contains(
            "declare const _dynwinrtProjectableRuntimeClass: _DynWinRtProjectableRuntimeClassKey_1;"
        ),
        "{key_dts}"
    );

    let sym_dts =
        fs::read_to_string(out.join("contoso/brand/_dynwinrtProjectableRuntimeClass.d.ts"))
            .unwrap();
    assert!(
        sym_dts.contains(
            "import type { _DynWinRtProjectableRuntimeClassKey } from '../../_runtime_classes.js';"
        ),
        "{sym_dts}"
    );
    assert!(
        sym_dts.contains(
            "declare const _dynwinrtProjectableRuntimeClass_1: _DynWinRtProjectableRuntimeClassKey;"
        ),
        "{sym_dts}"
    );
    assert!(
        sym_dts.contains("static readonly [_dynwinrtProjectableRuntimeClass_1]: true;"),
        "{sym_dts}"
    );

    if let Some(tsc) = support::resolve_tsc() {
        support::write_winrt_runtime_stub(&out);
        fs::write(
            out.join("check_brand_collision.ts"),
            "import {\n\
               _DynWinRtProjectableRuntimeClassKey,\n\
               _dynwinrtProjectableRuntimeClass,\n\
               registerRuntimeClasses,\n\
             } from './index.js';\n\
             registerRuntimeClasses([\n\
               _DynWinRtProjectableRuntimeClassKey,\n\
               _dynwinrtProjectableRuntimeClass,\n\
             ]);\n",
        )
        .unwrap();
        for (module, resolution) in [("NodeNext", "NodeNext"), ("ESNext", "Bundler")] {
            let tsconfig = serde_json::json!({
                "compilerOptions": {
                    "target": "ES2022",
                    "module": module,
                    "moduleResolution": resolution,
                    "strict": true,
                    "verbatimModuleSyntax": true,
                    "skipLibCheck": false,
                    "noEmit": true,
                    "types": []
                },
                "include": ["**/*.d.ts", "check_brand_collision.ts"],
                "exclude": ["node_modules"]
            });
            let cfg_path = out.join(format!("tsconfig.{resolution}.json"));
            fs::write(&cfg_path, serde_json::to_vec_pretty(&tsconfig).unwrap()).unwrap();
            let result = support::tsc_command(&tsc)
                .args(["--noEmit", "-p"])
                .arg(&cfg_path)
                .current_dir(&out)
                .output()
                .expect("run tsc");
            assert!(
                result.status.success(),
                "strict tsc ({module}/{resolution}) failed on brand-colliding classes:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}
