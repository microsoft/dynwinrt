// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;

use std::collections::{HashMap, HashSet};

use dynwinrt_codegen::codegen::{project, render_dts, render_js};
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use dynwinrt_codegen::types::TypeMeta;

#[test]
fn projection_properties_feature_detect_fast_accessors() {
    fn getter(name: &str, index: usize, typ: TypeMeta) -> MethodMeta {
        MethodMeta {
            name: format!("get_{name}"),
            raw_name: format!("get_{name}"),
            vtable_index: index,
            return_type: Some(typ),
            is_property_getter: true,
            ..Default::default()
        }
    }

    fn setter(name: &str, index: usize, typ: TypeMeta) -> MethodMeta {
        MethodMeta {
            name: format!("put_{name}"),
            raw_name: format!("put_{name}"),
            vtable_index: index,
            params: vec![ParamMeta {
                name: "value".into(),
                typ,
                direction: ParamDirection::In,
            }],
            is_property_setter: true,
            ..Default::default()
        }
    }

    let mode = TypeMeta::Enum {
        namespace: "Contoso".into(),
        name: "Mode".into(),
        underlying: Box::new(TypeMeta::I32),
        members: vec![],
        is_flags: false,
        doc: None,
        deprecated: None,
    };
    let interface = InterfaceMeta {
        name: "IProjectionFastPaths".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        methods: vec![
            getter("Name", 6, TypeMeta::String),
            setter("Name", 7, TypeMeta::String),
            getter("Enabled", 8, TypeMeta::Bool),
            setter("Enabled", 9, TypeMeta::Bool),
            getter("Count", 10, TypeMeta::I32),
            setter("Count", 11, TypeMeta::I32),
            getter("Mode", 12, mode.clone()),
            setter("Mode", 13, mode),
            getter("Limit", 14, TypeMeta::U32),
            setter("Limit", 15, TypeMeta::U32),
            getter("Offset", 16, TypeMeta::I64),
            setter("Offset", 17, TypeMeta::I64),
            getter("Total", 18, TypeMeta::U64),
            setter("Total", 19, TypeMeta::U64),
            getter("Ratio", 20, TypeMeta::F32),
            setter("Ratio", 21, TypeMeta::F32),
            getter("Scale", 22, TypeMeta::F64),
            setter("Scale", 23, TypeMeta::F64),
            getter("Child", 24, TypeMeta::Object),
            setter("Child", 25, TypeMeta::Object),
        ],
        ..Default::default()
    };
    let projected = project::project_interface(
        &Default::default(),
        &interface,
        &HashSet::from(["IProjectionFastPaths".into(), "Mode".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);

    assert!(!js.contains("new Proxy("), "must not emit Proxy:\n{js}");
    assert!(
        !js.contains("typeof _m."),
        "must not emit per-call typeof _m. IIFEs:\n{js}"
    );
    for expected in [
        "_mIProjectionFastPaths(6).getString(this._obj)",
        "_mIProjectionFastPaths(7).setHstring(this._obj, value)",
        "_mIProjectionFastPaths(8).getBool(this._obj)",
        "_mIProjectionFastPaths(9).setBool(this._obj, value)",
        "_mIProjectionFastPaths(10).getI32(this._obj)",
        "_mIProjectionFastPaths(11).setI32(this._obj, value)",
        "_mIProjectionFastPaths(12).getI32(this._obj)",
        "_mIProjectionFastPaths(13).setI32(this._obj, value)",
        "_mIProjectionFastPaths(14).getU32(this._obj)",
        "_mIProjectionFastPaths(15).setU32(this._obj, value)",
        "_mIProjectionFastPaths(16).getI64(this._obj)",
        "_mIProjectionFastPaths(17).setI64(this._obj, value)",
        "_mIProjectionFastPaths(18).getU64(this._obj)",
        "_mIProjectionFastPaths(19).setU64(this._obj, value)",
        "_mIProjectionFastPaths(20).getF32(this._obj)",
        "_mIProjectionFastPaths(21).setF32(this._obj, value)",
        "_mIProjectionFastPaths(22).getF64(this._obj)",
        "_mIProjectionFastPaths(23).setF64(this._obj, value)",
        "_mIProjectionFastPaths(24).getObj(this._obj)",
        "_mIProjectionFastPaths(25).setObj(this._obj,",
    ] {
        assert!(
            js.contains(expected),
            "missing direct cached fast accessor {expected}:\n{js}"
        );
    }
}

#[test]
fn projection_scopes_activation_factories_and_caches_only_the_method() {
    let class = ClassMeta {
        name: "Widget".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Widget".into(),
        default_interface: Some(InterfaceMeta {
            name: "IWidget".into(),
            namespace: "Contoso".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IWidgetFactory".into(),
            namespace: "Contoso".into(),
            iid: "33333333-3333-3333-3333-333333333333".into(),
            ..Default::default()
        }],
        static_interfaces: vec![InterfaceMeta {
            name: "IWidgetStatics".into(),
            namespace: "Contoso".into(),
            iid: "44444444-4444-4444-4444-444444444444".into(),
            ..Default::default()
        }],
        has_default_constructor: true,
        ..Default::default()
    };
    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);

    assert!(js.contains("let __activateInstance;"), "{js}");
    assert!(
        js.contains(
            "const __get_ActivateInstance = () => (__activateInstance ??= _IActivationFactory.method(6));"
        ),
        "{js}"
    );
    assert!(
        !js.contains("static __defaultActivationFactory;")
            && !js.contains("static _f_")
            && !js.contains("static _s_")
            && js.contains("(DynWinRtValue, 'Contoso.Widget', null, fn)"),
        "{js}"
    );
    assert!(
        js.contains("(DynWinRtValue, 'Contoso.Widget', IID_IWidgetFactory, fn)"),
        "{js}"
    );
    assert!(
        js.contains("(DynWinRtValue, 'Contoso.Widget', IID_IWidgetStatics, fn)"),
        "{js}"
    );
    assert!(
        js.contains(
            "Widget._fromNative(Widget._defaultActivationFactory(__factory => __get_ActivateInstance().invoke(__factory, [])))"
        ),
        "{js}"
    );
}

#[test]
fn element_factory_projects_js_callback_constructor() {
    let get_args = TypeMeta::RuntimeClass {
        namespace: "Microsoft.UI.Xaml".into(),
        name: "ElementFactoryGetArgs".into(),
        default_interface: None,
    };
    let recycle_args = TypeMeta::RuntimeClass {
        namespace: "Microsoft.UI.Xaml".into(),
        name: "ElementFactoryRecycleArgs".into(),
        default_interface: None,
    };
    let ui_element = TypeMeta::RuntimeClass {
        namespace: "Microsoft.UI.Xaml".into(),
        name: "UIElement".into(),
        default_interface: None,
    };
    let interface = InterfaceMeta {
        name: "IElementFactory".into(),
        namespace: "Microsoft.UI.Xaml".into(),
        iid: "75faba47-2cf2-54ae-91e6-0581556fddaa".into(),
        methods: vec![
            MethodMeta {
                name: "GetElement".into(),
                raw_name: "GetElement".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "args".into(),
                    typ: get_args,
                    direction: ParamDirection::In,
                }],
                return_type: Some(ui_element),
                ..Default::default()
            },
            MethodMeta {
                name: "RecycleElement".into(),
                raw_name: "RecycleElement".into(),
                vtable_index: 7,
                params: vec![ParamMeta {
                    name: "args".into(),
                    typ: recycle_args,
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let known_types = HashSet::from([
        "IElementFactory".into(),
        "ElementFactoryGetArgs".into(),
        "ElementFactoryRecycleArgs".into(),
        "UIElement".into(),
    ]);
    let projected = project::project_interface(
        &Default::default(),
        &interface,
        &known_types,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let esm_js = render_js::render_with_format(
        &projected,
        dynwinrt_codegen::codegen::winrt::javascript::JavaScriptModuleFormat::Esm,
    );
    let dts = render_dts::render(&projected);
    let py = common::generate_interface(&interface, &known_types, &HashSet::new());
    let pyi = common::generate_interface_stub(&interface, &known_types, &HashSet::new());

    assert!(js.contains("DynWinRtElementFactory.create"));
    assert!(js.contains("const __rt = require('./lifetime.js');"));
    assert!(!js.contains("__load_lifetime"));
    assert!(esm_js.contains("from './lifetime.js';") && !esm_js.contains("const __rt ="));
    assert!(js.contains("const elements = new Map()"));
    assert!(
        js.contains("DynWinRtElementFactory.create((__get_IID_UIElement()),"),
        "CJS IElementFactory.create must resolve IID_UIElement via lazy ref-marker getter:\n{js}"
    );
    assert!(
        !js.contains("const { IID_UIElement }"),
        "IID_UIElement must stay lazily loaded in CJS to avoid circular require cycles:\n{js}"
    );
    assert!(
        esm_js.contains("DynWinRtElementFactory.create(IID_UIElement,"),
        "ESM IElementFactory.create must import IID_UIElement directly:\n{esm_js}"
    );
    assert!(js.contains("nativeElement.identityRaw()"));
    assert!(!js.contains("nativeElement = _unwrap(element).cast("));
    assert!(js.contains("Object.defineProperty(recycleArgs, 'element'"));
    assert!(js.contains("ElementFactoryGetArgs"));
    assert!(js.contains("ElementFactoryRecycleArgs"));
    assert!(dts.contains(
        "static create(getElement: (args: ElementFactoryGetArgs) => UIElement, recycleElement: (args: ElementFactoryRecycleArgs) => void): IElementFactory & { releaseCallbacks(): void };",
    ));
    assert!(py.contains("from dynwinrt import DynWinRtElementFactory"));
    assert!(py.contains("def create(get_element, recycle_element):"));
    assert!(py.contains("native_element = native.cast("));
    assert!(py.contains("elements[native_element.identity_raw()] = element"));
    assert!(py.contains("element = elements.pop(native.identity_raw(), projected_element)"));
    assert!(py.contains("callback_state = [True]"));
    assert!(py.contains("callback_state[0] = False"));
    assert!(py.contains("factory = IElementFactory._from_native(implementation.to_value())"));
    assert!(
        py.matches("IElementFactory callbacks have been released.")
            .count()
            >= 5
    );
    assert!(py.contains("def __setattr__(self, name, value):"));
    assert!(py.contains("setattr(self._source, name, value)"));
    assert!(py.contains("DynWinRtElementFactory.create("));
    assert!(py.contains("'IID_IUIElement'"));
    assert!(py.contains("def release_callbacks(self):"));
    assert!(pyi.contains("get_element: Callable[['ElementFactoryGetArgs'], 'UIElement']"));
    assert!(pyi.contains("def release_callbacks(self) -> None: ..."));

    // Execute generated IElementFactory.create() in Node under BOTH CJS and ESM
    // against a mock runtime to prove IID_UIElement resolves cleanly at runtime.
    let tmp = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-element-factory-node-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    for (label, is_esm, rendered) in [("cjs", false, &js), ("esm", true, &esm_js)] {
        let dir = tmp.join(label);
        let mock_pkg = dir.join("node_modules/@microsoft/dynwinrt");
        std::fs::create_dir_all(&mock_pkg).unwrap();
        if is_esm {
            std::fs::write(dir.join("package.json"), r#"{"type":"module"}"#).unwrap();
            std::fs::write(
                mock_pkg.join("package.json"),
                r#"{"name":"@microsoft/dynwinrt","type":"module","main":"index.js","exports":{".":"./index.js"}}"#,
            )
            .unwrap();
            std::fs::write(
                mock_pkg.join("index.js"),
                r#"
export const state = { seenIid: null, released: false, getCb: null, recycleCb: null };
export const WinGuid = { parse: (s) => s };
export class DynWinRtMethodSig { addIn() { return this; } addOut() { return this; } }
export const DynWinRtType = {
  interface: (g) => g,
  runtimeClass: (n, d) => [n, d],
  registerInterface: () => ({ addMethod() { return this; }, method() { return {}; } }),
};
export class DynWinRtValue {}
export class DynWinRtArray {}
export class DynWinRtDelegate {}
export const DynWinRtInterfacePlan = { create: () => ({}) };
export const DynWinRtImplementation = {};
export const DynWinRtImplementationHandle = {};
export const DynWinRtElementFactory = {
  create(iid, getCb, recycleCb) {
    state.seenIid = iid;
    state.getCb = getCb;
    state.recycleCb = recycleCb;
    return {
      toValue: () => ({ release() {} }),
      releaseCallbacks: () => { state.released = true; },
    };
  },
};
"#,
            )
            .unwrap();
            std::fs::write(
                dir.join("lifetime.js"),
                dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_ESM_JS,
            )
            .unwrap();
            std::fs::write(
                dir.join("UIElement.js"),
                "export const IID_UIElement = 'iid-ui-element';\nexport class UIElement { constructor(o) { this._obj = o; } }\n",
            )
            .unwrap();
            std::fs::write(
                dir.join("ElementFactoryGetArgs.js"),
                "export class ElementFactoryGetArgs { static _fromNative(v) { return { raw: v }; } }\n",
            )
            .unwrap();
            std::fs::write(
                dir.join("ElementFactoryRecycleArgs.js"),
                "export class ElementFactoryRecycleArgs { static _fromNative(v) { return { element: v }; } }\n",
            )
            .unwrap();
        } else {
            std::fs::write(
                mock_pkg.join("package.json"),
                r#"{"name":"@microsoft/dynwinrt","main":"index.js"}"#,
            )
            .unwrap();
            std::fs::write(
                mock_pkg.join("index.js"),
                r#"
'use strict';
const state = { seenIid: null, released: false, getCb: null, recycleCb: null };
module.exports = {
  state,
  WinGuid: { parse: (s) => s },
  DynWinRtMethodSig: class { addIn() { return this; } addOut() { return this; } },
  DynWinRtType: {
    interface: (g) => g,
    runtimeClass: (n, d) => [n, d],
    registerInterface: () => ({ addMethod() { return this; }, method() { return {}; } }),
  },
  DynWinRtValue: class {},
  DynWinRtArray: class {},
  DynWinRtDelegate: class {},
  DynWinRtInterfacePlan: { create: () => ({}) },
  DynWinRtImplementation: {},
  DynWinRtImplementationHandle: {},
  DynWinRtElementFactory: {
    create(iid, getCb, recycleCb) {
      state.seenIid = iid;
      state.getCb = getCb;
      state.recycleCb = recycleCb;
      return {
        toValue: () => ({ release() {} }),
        releaseCallbacks: () => { state.released = true; },
      };
    },
  },
};
"#,
            )
            .unwrap();
            std::fs::write(
                dir.join("lifetime.js"),
                dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS,
            )
            .unwrap();
            std::fs::write(
                dir.join("UIElement.js"),
                "exports.IID_UIElement = 'iid-ui-element';\nexports.UIElement = class UIElement { constructor(o) { this._obj = o; } };\n",
            )
            .unwrap();
            std::fs::write(
                dir.join("ElementFactoryGetArgs.js"),
                "exports.ElementFactoryGetArgs = class ElementFactoryGetArgs { static _fromNative(v) { return { raw: v }; } };\n",
            )
            .unwrap();
            std::fs::write(
                dir.join("ElementFactoryRecycleArgs.js"),
                "exports.ElementFactoryRecycleArgs = class ElementFactoryRecycleArgs { static _fromNative(v) { return { element: v }; } };\n",
            )
            .unwrap();
        }
        std::fs::write(dir.join("IElementFactory.js"), rendered).unwrap();

        let script = if is_esm {
            r#"
import assert from 'node:assert/strict';
import { state } from '@microsoft/dynwinrt';
import { IElementFactory } from './IElementFactory.js';

const nativeElem = { identityRaw: () => 42n };
const wrapper = { _obj: nativeElem, tag: 'custom-elem' };
let recycled = null;
const factory = IElementFactory.create(
  (args) => { assert.equal(args.raw, 'arg-in'); return wrapper; },
  (args) => { recycled = args.element; },
);
assert.equal(state.seenIid, 'iid-ui-element');
assert.equal(state.getCb('arg-in'), nativeElem);
state.recycleCb({ _obj: { identityRaw: () => 42n } });
assert.equal(recycled, wrapper);
factory.releaseCallbacks();
assert.equal(state.released, true);
"#
        } else {
            r#"
'use strict';
const assert = require('node:assert/strict');
const { state } = require('@microsoft/dynwinrt');
const { IElementFactory } = require('./IElementFactory.js');

const nativeElem = { identityRaw: () => 42n };
const wrapper = { _obj: nativeElem, tag: 'custom-elem' };
let recycled = null;
const factory = IElementFactory.create(
  (args) => { assert.equal(args.raw, 'arg-in'); return wrapper; },
  (args) => { recycled = args.element; },
);
assert.equal(state.seenIid, 'iid-ui-element');
assert.equal(state.getCb('arg-in'), nativeElem);
state.recycleCb({ _obj: { identityRaw: () => 42n } });
assert.equal(recycled, wrapper);
factory.releaseCallbacks();
assert.equal(state.released, true);
"#
        };
        let mut cmd = std::process::Command::new("node");
        if is_esm {
            cmd.arg("--input-type=module");
        }
        let out = cmd
            .args(["-e", script])
            .current_dir(&dir)
            .output()
            .expect("run node");
        assert!(
            out.status.success(),
            "IElementFactory.create() Node test ({label}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn sealed_vs_unsealed_exact_iid_and_slot_handle_caching() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let make_class = |name: &str, is_sealed: bool| ClassMeta {
        name: name.into(),
        namespace: "Contoso".into(),
        full_name: format!("Contoso.{name}"),
        is_sealed,
        has_default_constructor: true,
        default_interface: Some(InterfaceMeta {
            name: format!("I{name}"),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![MethodMeta {
                name: "get_Port".into(),
                raw_name: "get_Port".into(),
                vtable_index: 6,
                return_type: Some(TypeMeta::I32),
                is_property_getter: true,
                ..Default::default()
            }],
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: format!("I{name}Factory"),
            namespace: "Contoso".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
            methods: vec![MethodMeta {
                name: "CreateFromText".into(),
                raw_name: "CreateFromText".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "text".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::RuntimeClass {
                    namespace: "Contoso".into(),
                    name: name.into(),
                    default_interface: Some(Box::new(TypeMeta::Interface {
                        namespace: "Contoso".into(),
                        name: format!("I{name}"),
                        iid: "11111111-1111-1111-1111-111111111111".into(),
                    })),
                }),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let sealed_js = render_js::render(&project::project_class(
        &Default::default(),
        &make_class("SealedItem", true),
        &HashSet::from(["SealedItem".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    assert!(sealed_js.contains("static _fromNativeExact(obj)"));
    assert!(
        sealed_js.contains("SealedItem._fromNativeExact(SealedItem.f_ISealedItemFactory(__factory => _mISealedItemFactory(6).invokeHstring(")
    );
    // ActivateInstance returns IInspectable*, so createDefault() MUST keep _fromNative (full QI).
    assert!(sealed_js.contains("SealedItem._fromNative(SealedItem._defaultActivationFactory(__factory => __get_ActivateInstance().invoke("));
    // static from() borrows an untrusted input, so it MUST keep _fromNativeBorrowed.
    assert!(sealed_js.contains("SealedItem._fromNativeBorrowed("));

    let unsealed_js = render_js::render(&project::project_class(
        &Default::default(),
        &make_class("OpenItem", false),
        &HashSet::from(["OpenItem".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    assert!(
        !unsealed_js.contains("_fromNativeExact"),
        "unsealed class must never emit or call _fromNativeExact:\n{unsealed_js}"
    );

    // Execute generated sealed class in Node to prove lazy registration + 1x method(slot) caching
    // + zero cast() on factory exact-IID return.
    let node_script = format!(
        r#"
const assert = require('node:assert/strict');
const lifetime = {{}};
new Function('exports', {})(lifetime);

let regCalls = 0;
let methodCalls = 0;
let castCalls = 0;
const released = [];
const makeVal = (tag) => ({{
  tag,
  cast(iid) {{ castCalls += 1; return makeVal(tag + ':cast:' + iid); }},
  release() {{ released.push(tag); }},
}});
class FakeMethodHandle {{
  constructor(slot) {{ this.slot = slot; }}
  invoke() {{ return makeVal('invoked'); }}
  getString() {{ return ''; }}
  getI32() {{ return 8080; }}
  getU32() {{ return 0; }}
  getI64() {{ return 0n; }}
  getU64() {{ return 0n; }}
  getF32() {{ return 0; }}
  getF64() {{ return 0; }}
  getBool() {{ return false; }}
  getObj() {{ return makeVal('obj'); }}
  getStringOnIid() {{ return ''; }}
  getI32OnIid() {{ return 0; }}
  getBoolOnIid() {{ return false; }}
  getU32OnIid() {{ return 0; }}
  getF64OnIid() {{ return 0; }}
  getObjOnIid() {{ return makeVal('obj'); }}
  setHstring() {{}}
  setBool() {{}}
  setI32() {{}}
  setU32() {{}}
  setI64() {{}}
  setU64() {{}}
  setF32() {{}}
  setF64() {{}}
  setObj() {{}}
  invokeHstring(_o, s) {{ return makeVal('exact:' + s); }}
  invokeHstringToString() {{ return ''; }}
  invoke2Hstring() {{ return makeVal('2s'); }}
  invokeI32() {{ return makeVal('i32'); }}
  invokeU32() {{ return makeVal('u32'); }}
  invokeF64() {{ return makeVal('f64'); }}
  invokeBool() {{ return makeVal('bool'); }}
  invokeObj() {{ return makeVal('obj'); }}
  invokeObjToBool() {{ return true; }}
}}
const runtime = {{
  WinGuid: {{ parse: (s) => s }},
  DynWinRtMethodSig: class {{ addIn() {{ return this; }} addOut() {{ return this; }} }},
  DynWinRtType: {{
    i32: () => 'i32', hstring: () => 'hstring', object: () => 'obj',
    interface: (g) => g, runtimeClass: (n, d) => [n, d],
    registerInterface(name) {{
      if (name !== 'IActivationFactory') regCalls += 1;
      return {{
        addMethod() {{ return this; }},
        method(slot) {{
          if (name !== 'IActivationFactory') methodCalls += 1;
          return new FakeMethodHandle(slot);
        }},
      }};
    }},
  }},
  DynWinRtValue: {{ activationFactory: () => makeVal('fac') }},
  DynWinRtArray: class {{}},
  DynWinRtDelegate: class {{}},
}};
const mod = {{}};
new Function('exports', 'require', {})(mod, (id) => id === './lifetime.js' ? lifetime : runtime);
assert.equal(regCalls, 0, 'interfaces must remain lazily unregistered at module load');

const item = mod.SealedItem.createFromText('hello');
assert.equal(item._obj.tag, 'exact:hello');
assert.equal(castCalls, 1, 'only the fallback factory cast should run, zero cast on _fromNativeExact');
assert.equal(released.length, 2);
assert.equal(released[0], 'fac');
assert.match(released[1], /^fac:cast:/);
assert.throws(() => mod.SealedItem.f_ISealedItemFactory(() => {{ throw new Error('failed'); }}), /failed/);
assert.deepEqual(released.slice(2), released.slice(0, 2));
for (let i = 0; i < 5; i++) assert.equal(item.port, 8080);
assert.equal(regCalls, 2, 'factory and default interfaces register once each');
assert.equal(methodCalls, 2, 'method(slot) must be cached after first call per slot');
"#,
        serde_json::to_string(
            dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS
        )
        .unwrap(),
        serde_json::to_string(&sealed_js).unwrap(),
    );
    let mut child = Command::new("node")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn node");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(node_script.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "node caching test failed:\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn interface_registration_variables_do_not_collide_for_ifoo_and_ifoom() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let class = ClassMeta {
        name: "PairHost".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.PairHost".into(),
        is_sealed: true,
        default_interface: Some(InterfaceMeta {
            name: "IFoo".into(),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![MethodMeta {
                name: "get_Alpha".into(),
                raw_name: "get_Alpha".into(),
                vtable_index: 6,
                return_type: Some(TypeMeta::I32),
                is_property_getter: true,
                ..Default::default()
            }],
            ..Default::default()
        }),
        required_interfaces: vec![InterfaceMeta {
            name: "IFooM".into(),
            namespace: "Contoso".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
            methods: vec![MethodMeta {
                name: "get_Beta".into(),
                raw_name: "get_Beta".into(),
                vtable_index: 6,
                return_type: Some(TypeMeta::I32),
                is_property_getter: true,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let js = render_js::render(&project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["PairHost".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    assert!(js.contains("let _c_IFoo, _s_IFoo;"), "{js}");
    assert!(js.contains("let _c_IFooM, _s_IFooM;"), "{js}");
    assert!(js.contains("const _mIFoo = (s) =>"), "{js}");
    assert!(js.contains("const _mIFooM = (s) =>"), "{js}");

    // Syntax check via `node --check` (catches duplicate top-level let/const declarations).
    let tmp = std::env::temp_dir().join(format!(
        "dynwinrt-codegen-ifoo-collision-{}.js",
        std::process::id()
    ));
    std::fs::write(&tmp, &js).unwrap();
    let check = Command::new("node")
        .args(["--check", tmp.to_str().unwrap()])
        .output()
        .expect("run node --check");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        check.status.success(),
        "node --check failed:\n{}\n{js}",
        String::from_utf8_lossy(&check.stderr)
    );

    // Runtime verification: IFoo and IFooM bind and cache distinct MethodHandles.
    let node_script = format!(
        r#"
const assert = require('node:assert/strict');
const lifetime = {{}};
new Function('exports', {})(lifetime);
const registered = [];
const runtime = {{
  WinGuid: {{ parse: (s) => s }},
  DynWinRtMethodSig: class {{ addOut() {{ return this; }} }},
  DynWinRtType: {{
    i32: () => 'i32',
    registerInterface(name, iid) {{
      registered.push(name);
      return {{
        addMethod() {{ return this; }},
        method(slot) {{
          return {{
            invoke() {{ return {{ toNumber: () => (name === 'IFoo' ? 100 : 200) + slot }}; }},
            getI32() {{ return (name === 'IFoo' ? 100 : 200) + slot; }},
            getI32OnIid(_obj, targetIid) {{
              assert.equal(targetIid, iid);
              return (name === 'IFoo' ? 100 : 200) + slot;
            }},
          }};
        }},
      }};
    }},
  }},
  DynWinRtValue: class {{}},
  DynWinRtArray: class {{}},
  DynWinRtDelegate: class {{}},
}};
const mod = {{}};
new Function('exports', 'require', {})(mod, (id) => id === './lifetime.js' ? lifetime : runtime);
const host = mod.PairHost._fromNativeExact({{ cast() {{ return this; }}, release() {{}} }});
assert.equal(host.alpha, 106);
assert.equal(host.beta, 206);
assert.equal(host.alpha, 106);
assert.equal(host.beta, 206);
assert.deepEqual(registered, ['IFoo', 'IFooM']);
"#,
        serde_json::to_string(
            dynwinrt_codegen::codegen::winrt::javascript::lifetime::LIFETIME_MODULE_JS
        )
        .unwrap(),
        serde_json::to_string(&js).unwrap(),
    );
    let mut child = Command::new("node")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn node");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(node_script.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "IFoo/IFooM runtime check failed:\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
