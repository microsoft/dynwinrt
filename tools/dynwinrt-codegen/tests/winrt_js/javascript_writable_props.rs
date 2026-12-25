// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end and strict `tsc --noEmit` tests for additive `.d.ts`
//! `<ClassName>WritableProps` companion interfaces on generated WinRT classes.

use crate::support;

use std::fs;
use std::path::Path;
use std::process::Command;

use windows_metadata::{
    MethodAttributes, MethodCallAttributes, MethodImplAttributes, ParamAttributes, Signature, Type,
    TypeAttributes, Value, writer,
};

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
            Value::U16(0x7200),
            Value::U16(0x4000),
            Value::U8(0x80),
            Value::U8(0x20),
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

fn add_static_attr(file: &mut writer::File, target: writer::HasAttribute, iface_full_name: &str) {
    let attr = file.TypeRef("Windows.Foundation.Metadata", "StaticAttribute");
    let ctor = file.MemberRef(
        ".ctor",
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![Type::named("System", "Type"), Type::U32],
        },
        writer::MemberRefParent::TypeRef(attr),
    );
    file.Attribute(
        target,
        writer::AttributeType::MemberRef(ctor),
        &[
            (String::new(), Value::Utf8(iface_full_name.into())),
            (String::new(), Value::U32(0x10000)),
        ],
    );
}

fn add_ro_prop(file: &mut writer::File, name: &str, ty: Type) {
    let flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot
        | MethodAttributes::SpecialName;
    file.MethodDef(
        &format!("get_{name}"),
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: ty,
            types: vec![],
        },
        flags,
        MethodImplAttributes::default(),
    );
}

#[test]
fn factory_bindings_preserve_root_imports_and_static_getters() {
    let tmp = support::TempDir::new("factory-bindings");
    let winmd = tmp.path().join("Factories.winmd");
    let mut file = writer::File::new("Factories");
    let ns = "Contoso";
    let object = file.TypeRef("System", "Object");
    let flags = TypeAttributes::Public | TypeAttributes::WindowsRuntime;
    let iface = flags | TypeAttributes::Abstract | TypeAttributes::Interface;
    for (id, name, statics, prop, ty) in [
        (1, "Zoo", "IZooStatics", "Current", Type::named(ns, "Zoo")),
        (2, "Widget", "_IWidgetStatics", "Count", Type::I32),
        (3, "Button", "IButtonStatics", "_activate", Type::I32),
        (
            4,
            "Gadget",
            "IGadgetStatics",
            "_s_IGadgetStatics",
            Type::I32,
        ),
    ] {
        let default = format!("I{name}");
        let def = file.TypeDef(ns, &default, writer::TypeDefOrRef::default(), iface);
        add_guid(&mut file, writer::HasAttribute::TypeDef(def), id);
        let stat = file.TypeDef(ns, statics, writer::TypeDefOrRef::default(), iface);
        add_guid(&mut file, writer::HasAttribute::TypeDef(stat), id + 10);
        add_ro_prop(&mut file, prop, ty);
        let class = file.TypeDef(
            ns,
            name,
            writer::TypeDefOrRef::TypeRef(object),
            flags | TypeAttributes::Sealed,
        );
        add_static_attr(
            &mut file,
            writer::HasAttribute::TypeDef(class),
            &format!("{ns}.{statics}"),
        );
        let implementation = file.InterfaceImpl(class, &Type::named(ns, &default));
        add_default_attr(
            &mut file,
            writer::HasAttribute::InterfaceImpl(implementation),
        );
        if name == "Button" {
            let attr = file.TypeRef("Windows.Foundation.Metadata", "ActivatableAttribute");
            let ctor = file.MemberRef(
                ".ctor",
                &Signature {
                    flags: MethodCallAttributes::HASTHIS,
                    return_type: Type::Void,
                    types: vec![Type::U32],
                },
                writer::MemberRefParent::TypeRef(attr),
            );
            file.Attribute(
                writer::HasAttribute::TypeDef(class),
                writer::AttributeType::MemberRef(ctor),
                &[(String::new(), Value::U32(0x10000))],
            );
        }
    }
    fs::write(&winmd, file.into_stream()).unwrap();
    for format in ["cjs", "esm"] {
        for (selection, value) in [("--namespace", ns), ("--class-name", "Contoso.Widget")] {
            let out = tmp.path().join(format!("{format}{selection}"));
            let result = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
                .args(["generate", "--winmd"])
                .arg(&winmd)
                .args([selection, value, "--module-format", format, "--output"])
                .arg(&out)
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
            super::javascript_bundle_dedup::write_mock_runtime(&out, format == "esm");
            // Import the barrel first: importing Zoo directly hides the ESM cycle.
            let result = Command::new("node").current_dir(&out).args(["--input-type=module", "-e", r#"
                import assert from 'node:assert/strict';
                const root = await import('./index.js');
                const api = root.default ?? root;
                const runtime = await import('@microsoft/dynwinrt');
                const { DynWinRtValue } = runtime.default ?? runtime;
                DynWinRtValue._cachedActivationFactory = () => ({ release() {} });
                assert.equal(api.Widget.count, -1);
                if (process.argv[1] === 'namespace') {
                    for (const [type, key] of [[api.Zoo, 'current'], [api.Button, '_activate'], [api.Gadget, '_s_IGadgetStatics']]) {
                        assert.equal(typeof Object.getOwnPropertyDescriptor(type, key)?.get, 'function', key);
                    }
                    assert.equal(api.Button._activate, -1);
                    assert.equal(api.Gadget._s_IGadgetStatics, -1);
                }
            "#, selection.trim_start_matches('-')]).output().unwrap();
            assert!(
                result.status.success(),
                "{format} {selection}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}

fn add_rw_prop(file: &mut writer::File, name: &str, ty: Type) {
    let flags = MethodAttributes::Public
        | MethodAttributes::Virtual
        | MethodAttributes::Abstract
        | MethodAttributes::NewSlot
        | MethodAttributes::SpecialName;
    file.MethodDef(
        &format!("get_{name}"),
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: ty.clone(),
            types: vec![],
        },
        flags,
        MethodImplAttributes::default(),
    );
    file.MethodDef(
        &format!("put_{name}"),
        &Signature {
            flags: MethodCallAttributes::HASTHIS,
            return_type: Type::Void,
            types: vec![ty],
        },
        flags,
        MethodImplAttributes::default(),
    );
    file.Param("value", 1, ParamAttributes::In);
}

fn assert_no_runtime_js_mentions_writable_props(root: &Path) {
    fn visit(dir: &Path) {
        for entry in fs::read_dir(dir).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|n| n.to_str()) == Some("node_modules") {
                    continue;
                }
                visit(&path);
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if matches!(ext, "js" | "mjs" | "cjs") {
                let content = fs::read_to_string(&path).expect("read js file");
                assert!(
                    !content.contains("WritableProps"),
                    "runtime JS file {} must not reference WritableProps",
                    path.display()
                );
            }
        }
    }
    visit(root);
}

fn run_strict_tsc_verbatim(tsc: &Path, dir: &Path, consumer_file: &str) {
    let tsconfig = dir.join("tsconfig.writable-props.json");
    fs::write(
        &tsconfig,
        format!(
            r#"{{
  "compilerOptions": {{
    "target": "ES2022",
    "module": "Node16",
    "moduleResolution": "Node16",
    "strict": true,
    "verbatimModuleSyntax": true,
    "isolatedModules": true,
    "noEmit": true,
    "skipLibCheck": false,
    "types": []
  }},
  "include": ["**/*.d.ts", "{consumer_file}"],
  "exclude": ["node_modules"]
}}"#
        ),
    )
    .expect("write tsconfig");
    let output = support::tsc_command(tsc)
        .args(["--noEmit", "-p"])
        .arg(&tsconfig)
        .current_dir(dir)
        .output()
        .expect("spawn tsc");
    assert!(
        output.status.success(),
        "strict tsc (verbatimModuleSyntax) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn real_sdk_classes_emit_writable_props_and_pass_strict_tsc() {
    let Some(windows_winmd) = support::resolve_windows_winmd() else {
        return;
    };
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");
    let tmp = support::TempDir::new("writable-props-sdk");
    let classes = [
        "Windows.Foundation.Uri",
        "Windows.Foundation.PropertyValue",
        "Windows.Data.Xml.Dom.XmlDocument",
        "Windows.Globalization.Calendar",
        "Windows.ApplicationModel.Contacts.ContactDate",
        "Windows.UI.Xaml.DependencyObject",
        "Windows.UI.Xaml.UIElement",
        "Windows.UI.Xaml.FrameworkElement",
        "Windows.UI.Xaml.Controls.Panel",
        "Windows.UI.Xaml.Controls.StackPanel",
        "Windows.UI.Xaml.Controls.TextBlock",
        "Windows.UI.Xaml.Controls.Control",
        "Windows.UI.Xaml.Controls.ContentControl",
        "Windows.UI.Xaml.Controls.Primitives.ButtonBase",
        "Windows.UI.Xaml.Controls.Button",
        "Windows.UI.Xaml.Media.Brush",
        "Windows.UI.Xaml.Media.SolidColorBrush",
    ]
    .join(",");

    let output = Command::new(exe)
        .args([
            "generate",
            "--lang",
            "js",
            "--class-name",
            &classes,
            "--output",
        ])
        .arg(tmp.path())
        .arg("--winmd")
        .arg(&windows_winmd)
        .output()
        .expect("spawn dynwinrt-codegen");
    assert!(
        output.status.success(),
        "codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert_no_runtime_js_mentions_writable_props(tmp.path());

    // Static-only class must NOT emit WritableProps.
    let prop_val_dts = fs::read_to_string(tmp.path().join("windows/foundation/PropertyValue.d.ts"))
        .expect("read PropertyValue.d.ts");
    assert!(
        !prop_val_dts.contains("WritableProps"),
        "static-only PropertyValue must not emit WritableProps:\n{prop_val_dts}"
    );

    // Root class with zero writable properties emits empty interface.
    let uri_dts =
        fs::read_to_string(tmp.path().join("windows/foundation/Uri.d.ts")).expect("read Uri.d.ts");
    assert!(
        uri_dts.contains("export interface UriWritableProps {}"),
        "{uri_dts}"
    );

    // Derived class extends base WritableProps via `import type` without duplicating inherited props.
    let text_block_dts =
        fs::read_to_string(tmp.path().join("windows/ui/xaml/controls/TextBlock.d.ts"))
            .expect("read TextBlock.d.ts");
    assert!(
        text_block_dts.contains(
            "import type { FrameworkElementWritableProps } from '../FrameworkElement.js';"
        ),
        "TextBlock.d.ts must import FrameworkElementWritableProps via import type:\n{text_block_dts}"
    );
    assert!(
        text_block_dts.contains(
            "export interface TextBlockWritableProps extends FrameworkElementWritableProps {"
        ),
        "TextBlockWritableProps must extend FrameworkElementWritableProps:\n{text_block_dts}"
    );
    let tb_wp_section = text_block_dts
        .split("export interface TextBlockWritableProps")
        .nth(1)
        .expect("TextBlockWritableProps section");
    assert!(
        tb_wp_section.contains("text?: string;")
            && tb_wp_section.contains("fontSize?: number;")
            && !tb_wp_section.contains("width?:")
            && !tb_wp_section.contains("opacity?:")
            && !tb_wp_section.contains("tag?:"),
        "TextBlockWritableProps should not duplicate inherited FrameworkElement/UIElement props:\n{tb_wp_section}"
    );

    // Barrel index.d.ts re-exports companion types via `export type`, excluding static-only classes.
    let index_dts = fs::read_to_string(tmp.path().join("index.d.ts")).expect("read index.d.ts");
    for expected in [
        "export type { UriWritableProps } from './windows/foundation/Uri.js';",
        "export type { CalendarWritableProps } from './windows/globalization/Calendar.js';",
        "export type { ContactDateWritableProps } from './windows/application-model/contacts/ContactDate.js';",
        "export type { XmlDocumentWritableProps } from './windows/data/xml/dom/XmlDocument.js';",
        "export type { TextBlockWritableProps } from './windows/ui/xaml/controls/TextBlock.js';",
        "export type { ButtonWritableProps } from './windows/ui/xaml/controls/Button.js';",
    ] {
        assert!(
            index_dts.contains(expected),
            "index.d.ts missing `{expected}`"
        );
    }
    assert!(
        !index_dts.contains("PropertyValueWritableProps"),
        "static-only PropertyValue must not have WritableProps in index.d.ts"
    );

    fs::write(
        tmp.path().join("writable-props-consumer.ts"),
        r#"import type {
  Brush,
  BrushWritableProps,
  ButtonWritableProps,
  CalendarWritableProps,
  ContactDateWritableProps,
  DependencyObjectWritableProps,
  FrameworkElementWritableProps,
  IReference_UInt32,
  PanelWritableProps,
  SolidColorBrushWritableProps,
  StackPanelWritableProps,
  TextBlockWritableProps,
  UIElementWritableProps,
  UriWritableProps,
  XmlDocumentWritableProps,
} from './index.js';

declare const brush: Brush;
declare const boxedDay: IReference_UInt32;

// Empty root class has keyof === never
type AssertNever<T extends never> = T;
type _UriKeys = AssertNever<keyof UriWritableProps>;
type _DepKeys = AssertNever<keyof DependencyObjectWritableProps>;

// Calendar writable props
const calProps: CalendarWritableProps = {
  year: 2026,
  month: 12,
  day: 10,
  numeralSystem: 'Latn',
};
// @ts-expect-error dayOfWeek is readonly on Calendar
const badCalReadonly: CalendarWritableProps = { dayOfWeek: 1 };
// @ts-expect-error year setter requires number
const badCalType: CalendarWritableProps = { year: '2026' };

// ContactDate nullable IReference<T> setters
const dateProps: ContactDateWritableProps = {
  day: 17,
  month: null,
  year: null,
  description: 'birthday',
};
const datePropsBoxed: ContactDateWritableProps = { day: boxedDay };
// @ts-expect-error day setter does not accept string
const badDateType: ContactDateWritableProps = { day: '17' };

// XmlDocument auto-boxed Object setters
const xmlProps: XmlDocumentWritableProps = {
  nodeValue: 'hello',
  prefix: null,
  innerText: '<root />',
};
// @ts-expect-error plain JS object is not WinRtAutoBoxable
const badXmlObj: XmlDocumentWritableProps = { nodeValue: { nested: true } };

// XAML inheritance chains: TextBlock -> FrameworkElement -> UIElement -> DependencyObject
const tbProps: TextBlockWritableProps = {
  text: 'Hello',
  fontSize: 16,
  foreground: brush,
  width: 240,
  height: 32,
  tag: 'tb-tag',
  opacity: 0.9,
};
const btnProps: ButtonWritableProps = {
  content: 'Click',
  isEnabled: true,
  width: 120,
  opacity: 1,
};
const spProps: StackPanelWritableProps = {
  background: brush,
  width: 400,
  opacity: 1,
};
const scbProps: SolidColorBrushWritableProps = {
  color: { a: 255, r: 10, g: 20, b: 30 },
  opacity: 0.5,
};

// Structural subtype compatibility along the inheritance chain
const _fe: FrameworkElementWritableProps = tbProps;
const _ui: UIElementWritableProps = btnProps;
const _dep: DependencyObjectWritableProps = scbProps;
const _panel: PanelWritableProps = spProps;
const _brush: BrushWritableProps = scbProps;

// Readonly properties are excluded across inherited levels
// @ts-expect-error actualWidth is readonly on FrameworkElement
const badTbReadonly: TextBlockWritableProps = { actualWidth: 100 };
// @ts-expect-error children is readonly on Panel
const badSpReadonly: StackPanelWritableProps = { children: [] };
// @ts-expect-error fontSize expects number
const badTbFontSize: TextBlockWritableProps = { fontSize: '16px' };
// @ts-expect-error static properties are excluded from WritableProps
const badStatic: TextBlockWritableProps = { textProperty: null };

void [
  calProps,
  badCalReadonly,
  badCalType,
  dateProps,
  datePropsBoxed,
  badDateType,
  xmlProps,
  badXmlObj,
  tbProps,
  btnProps,
  spProps,
  scbProps,
  _fe,
  _ui,
  _dep,
  _panel,
  _brush,
  badTbReadonly,
  badSpReadonly,
  badTbFontSize,
  badStatic,
];
"#,
    )
    .expect("write writable-props-consumer.ts");

    support::write_winrt_runtime_stub(tmp.path());
    run_strict_tsc_verbatim(&tsc, tmp.path(), "writable-props-consumer.ts");
}

fn build_shadowing_hierarchy_winmd() -> Vec<u8> {
    let mut file = writer::File::new("WritablePropsHierarchy");
    let ns = "Contoso.Ui";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let unsealed_flags = TypeAttributes::Public | TypeAttributes::WindowsRuntime;
    let sealed_flags =
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime;

    // IBaseControlStatics (static writable property — must be excluded from WritableProps)
    let ibase_statics = file.TypeDef(
        ns,
        "IBaseControlStatics",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(
        &mut file,
        writer::HasAttribute::TypeDef(ibase_statics),
        0x2000,
    );
    add_rw_prop(&mut file, "GlobalTheme", Type::String);

    // IBaseControl: rw Label(string), rw Size(i32), rw Mode(i32), ro Id(string)
    let ibase = file.TypeDef(
        ns,
        "IBaseControl",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ibase), 0x2001);
    add_rw_prop(&mut file, "Label", Type::String);
    add_rw_prop(&mut file, "Size", Type::I32);
    add_rw_prop(&mut file, "Mode", Type::I32);
    add_ro_prop(&mut file, "Id", Type::String);

    // IMidControl: shadows Size(string), hides Mode as readonly(i32), adds rw Accent(string)
    let imid = file.TypeDef(
        ns,
        "IMidControl",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(imid), 0x2002);
    add_rw_prop(&mut file, "Size", Type::String);
    add_ro_prop(&mut file, "Mode", Type::I32);
    add_rw_prop(&mut file, "Accent", Type::String);

    // ILeafControl: adds rw Tooltip(string)
    let ileaf = file.TypeDef(
        ns,
        "ILeafControl",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ileaf), 0x2003);
    add_rw_prop(&mut file, "Tooltip", Type::String);

    // IEmptyDerived: zero own properties
    let iempty = file.TypeDef(
        ns,
        "IEmptyDerived",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(iempty), 0x2004);

    let base_cls = file.TypeDef(
        ns,
        "BaseControl",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        unsealed_flags,
    );
    add_static_attr(
        &mut file,
        writer::HasAttribute::TypeDef(base_cls),
        "Contoso.Ui.IBaseControlStatics",
    );
    let base_impl = file.InterfaceImpl(base_cls, &Type::named(ns, "IBaseControl"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(base_impl));

    let mid_cls = file.TypeDef(
        ns,
        "MidControl",
        writer::TypeDefOrRef::TypeDef(base_cls),
        unsealed_flags,
    );
    let mid_impl = file.InterfaceImpl(mid_cls, &Type::named(ns, "IMidControl"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(mid_impl));

    let leaf_cls = file.TypeDef(
        ns,
        "LeafControl",
        writer::TypeDefOrRef::TypeDef(mid_cls),
        sealed_flags,
    );
    let leaf_impl = file.InterfaceImpl(leaf_cls, &Type::named(ns, "ILeafControl"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(leaf_impl));

    let empty_cls = file.TypeDef(
        ns,
        "EmptyDerived",
        writer::TypeDefOrRef::TypeDef(base_cls),
        sealed_flags,
    );
    let empty_impl = file.InterfaceImpl(empty_cls, &Type::named(ns, "IEmptyDerived"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(empty_impl));

    file.into_stream()
}

#[test]
fn shadowed_and_readonly_hidden_base_properties_use_omit_and_pass_strict_tsc() {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let tmp = support::TempDir::new("writable-props-shadowing");
    let winmd = tmp.path().join("hierarchy.winmd");
    fs::write(&winmd, build_shadowing_hierarchy_winmd()).expect("write winmd");
    let out = tmp.path().join("out");

    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--lang", "js", "--namespace", "Contoso.Ui"])
        .arg("--winmd")
        .arg(&winmd)
        .arg("--output")
        .arg(&out)
        .output()
        .expect("spawn codegen");
    assert!(
        output.status.success(),
        "codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert_no_runtime_js_mentions_writable_props(&out);

    let mid_dts = fs::read_to_string(out.join("contoso/ui/MidControl.d.ts")).expect("read Mid");
    assert!(
        mid_dts.contains("import type { BaseControlWritableProps } from './BaseControl.js';"),
        "{mid_dts}"
    );
    assert!(
        mid_dts.contains(
            "export interface MidControlWritableProps extends _DynWinRtOmit<BaseControlWritableProps, 'mode' | 'size'> {"
        ),
        "expected _DynWinRtOmit<'mode' | 'size'> on MidControlWritableProps:\n{mid_dts}"
    );

    let leaf_dts = fs::read_to_string(out.join("contoso/ui/LeafControl.d.ts")).expect("read Leaf");
    assert!(
        leaf_dts.contains(
            "export interface LeafControlWritableProps extends MidControlWritableProps {"
        ),
        "LeafControl should extend MidControlWritableProps cleanly without Omit:\n{leaf_dts}"
    );
    assert!(leaf_dts.contains("tooltip?: string;"), "{leaf_dts}");

    let empty_dts =
        fs::read_to_string(out.join("contoso/ui/EmptyDerived.d.ts")).expect("read EmptyDerived");
    assert!(
        empty_dts.contains(
            "export interface EmptyDerivedWritableProps extends BaseControlWritableProps {}"
        ),
        "{empty_dts}"
    );

    fs::write(
        out.join("shadowing-consumer.ts"),
        r#"import type {
  BaseControlWritableProps,
  EmptyDerivedWritableProps,
  LeafControlWritableProps,
  MidControlWritableProps,
} from './index.js';

const baseProps: BaseControlWritableProps = { label: 'a', size: 10, mode: 1 };
// @ts-expect-error id is readonly
const badBaseRo: BaseControlWritableProps = { id: 'x' };
// @ts-expect-error globalTheme is static
const badBaseStatic: BaseControlWritableProps = { globalTheme: 'dark' };

// MidControl shadows size (number -> string) and hides mode as readonly
const midProps: MidControlWritableProps = { label: 'b', size: 'large', accent: 'blue' };
// @ts-expect-error size was shadowed to string on MidControl
const badMidSize: MidControlWritableProps = { size: 10 };
// @ts-expect-error mode was hidden as readonly on MidControl
const badMidMode: MidControlWritableProps = { mode: 1 };

// LeafControl inherits MidControl's effective types
const leafProps: LeafControlWritableProps = {
  label: 'c',
  size: 'xl',
  accent: 'green',
  tooltip: 'hi',
};
// @ts-expect-error mode remains excluded on LeafControl
const badLeafMode: LeafControlWritableProps = { mode: 2 };
// @ts-expect-error size remains string on LeafControl
const badLeafSize: LeafControlWritableProps = { size: 42 };

// EmptyDerived inherits all BaseControl writable props
const emptyProps: EmptyDerivedWritableProps = { label: 'd', size: 12, mode: 3 };
const _asBase: BaseControlWritableProps = emptyProps;

void [baseProps, badBaseRo, badBaseStatic, midProps, badMidSize, badMidMode, leafProps, badLeafMode, badLeafSize, emptyProps, _asBase];
"#,
    )
    .expect("write shadowing-consumer.ts");

    support::write_winrt_runtime_stub(&out);
    run_strict_tsc_verbatim(&tsc, &out, "shadowing-consumer.ts");
}

#[test]
fn standalone_derived_class_without_generated_base_flattens_inherited_writable_props() {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let tmp = support::TempDir::new("writable-props-standalone-derived");
    let winmd = tmp.path().join("hierarchy.winmd");
    fs::write(&winmd, build_shadowing_hierarchy_winmd()).expect("write winmd");
    let out = tmp.path().join("out");

    // Generate ONLY LeafControl (no BaseControl or MidControl generated).
    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--lang",
            "js",
            "--namespace",
            "Contoso.Ui",
            "--class-name",
            "LeafControl",
        ])
        .arg("--winmd")
        .arg(&winmd)
        .arg("--output")
        .arg(&out)
        .output()
        .expect("spawn codegen");
    assert!(
        output.status.success(),
        "codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(!out.join("contoso/ui/MidControl.d.ts").exists());
    assert!(!out.join("contoso/ui/BaseControl.d.ts").exists());

    let leaf_dts = fs::read_to_string(out.join("contoso/ui/LeafControl.d.ts")).expect("read Leaf");
    assert!(
        leaf_dts.contains("export interface LeafControlWritableProps {"),
        "standalone LeafControlWritableProps must not extend an ungenerated base:\n{leaf_dts}"
    );
    assert!(
        leaf_dts.contains("tooltip?: string;")
            && leaf_dts.contains("size?: string;")
            && leaf_dts.contains("accent?: string;")
            && leaf_dts.contains("label?: string;")
            && !leaf_dts.contains("mode?:")
            && !leaf_dts.contains("id?:"),
        "standalone LeafControlWritableProps must flatten inherited writable props accurately:\n{leaf_dts}"
    );

    fs::write(
        out.join("standalone-consumer.ts"),
        r#"import type { LeafControlWritableProps } from './index.js';
const props: LeafControlWritableProps = {
  tooltip: 'tip',
  size: 'medium',
  accent: 'teal',
  label: 'hello',
};
// @ts-expect-error mode is readonly on MidControl
const badMode: LeafControlWritableProps = { mode: 1 };
void [props, badMode];
"#,
    )
    .expect("write standalone-consumer.ts");

    support::write_winrt_runtime_stub(&out);
    run_strict_tsc_verbatim(&tsc, &out, "standalone-consumer.ts");
}

fn build_collision_winmd() -> Vec<u8> {
    let mut file = writer::File::new("WritablePropsCollision");
    let ns = "Contoso";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let sealed_flags =
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime;

    let iwidget = file.TypeDef(ns, "IWidget", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(iwidget), 0x3001);
    add_rw_prop(&mut file, "Title", Type::String);

    let icolliding = file.TypeDef(
        ns,
        "IWidgetWritableProps",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(icolliding), 0x3002);
    add_rw_prop(&mut file, "Count", Type::I32);

    let widget = file.TypeDef(
        ns,
        "Widget",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        sealed_flags,
    );
    let wi = file.InterfaceImpl(widget, &Type::named(ns, "IWidget"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(wi));

    let colliding = file.TypeDef(
        ns,
        "WidgetWritableProps",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        sealed_flags,
    );
    let ci = file.InterfaceImpl(colliding, &Type::named(ns, "IWidgetWritableProps"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(ci));

    file.into_stream()
}

#[test]
fn writable_props_name_collision_with_real_winrt_type_resolves_deterministically_and_incrementally()
{
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let tmp = support::TempDir::new("writable-props-collision");
    let winmd = tmp.path().join("collision.winmd");
    fs::write(&winmd, build_collision_winmd()).expect("write winmd");

    let clean = tmp.path().join("clean");
    let incremental = tmp.path().join("incremental");
    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");

    // Clean single-pass with both Widget and real class WidgetWritableProps
    let out_clean = Command::new(exe)
        .args([
            "generate",
            "--lang",
            "js",
            "--namespace",
            "Contoso",
            "--class-name",
            "Widget,WidgetWritableProps",
        ])
        .arg("--winmd")
        .arg(&winmd)
        .arg("--output")
        .arg(&clean)
        .output()
        .expect("spawn clean codegen");
    assert!(
        out_clean.status.success(),
        "clean codegen failed:\n{}",
        String::from_utf8_lossy(&out_clean.stderr)
    );

    // Incremental 2-pass: Pass 1 = Widget, Pass 2 = WidgetWritableProps
    let out_p1 = Command::new(exe)
        .args([
            "generate",
            "--lang",
            "js",
            "--namespace",
            "Contoso",
            "--class-name",
            "Widget",
        ])
        .arg("--winmd")
        .arg(&winmd)
        .arg("--output")
        .arg(&incremental)
        .output()
        .expect("spawn pass 1");
    assert!(
        out_p1.status.success(),
        "pass 1 failed:\n{}",
        String::from_utf8_lossy(&out_p1.stderr)
    );

    let out_p2 = Command::new(exe)
        .args([
            "generate",
            "--lang",
            "js",
            "--namespace",
            "Contoso",
            "--class-name",
            "WidgetWritableProps",
        ])
        .arg("--winmd")
        .arg(&winmd)
        .arg("--output")
        .arg(&incremental)
        .output()
        .expect("spawn pass 2");
    assert!(
        out_p2.status.success(),
        "pass 2 failed:\n{}",
        String::from_utf8_lossy(&out_p2.stderr)
    );

    let clean_index = fs::read_to_string(clean.join("index.d.ts")).expect("read clean index");
    let inc_index =
        fs::read_to_string(incremental.join("index.d.ts")).expect("read incremental index");
    assert_eq!(
        inc_index, clean_index,
        "incremental and clean index.d.ts must match identically on helper collision"
    );
    assert!(
        clean_index
            .contains("export { WidgetWritableProps } from './contoso/WidgetWritableProps.js';"),
        "real metadata class WidgetWritableProps must keep its name:\n{clean_index}"
    );
    assert!(
        clean_index.contains(
            "export type { ContosoWidgetClassWritablePropsHelper } from './contoso/Widget.js';"
        ),
        "Widget's companion type must disambiguate cleanly:\n{clean_index}"
    );

    let consumer = r#"import { Widget, WidgetWritableProps, type ContosoWidgetClassWritablePropsHelper, type WidgetWritablePropsWritableProps } from './index.js';
declare const w: Widget;
declare const realClass: WidgetWritableProps;
const _t: string = w.title;
const _c: number = realClass.count;
const widgetProps: ContosoWidgetClassWritablePropsHelper = { title: 'hello' };
const realClassProps: WidgetWritablePropsWritableProps = { count: 42 };
// @ts-expect-error title expects string
const badWidgetProps: ContosoWidgetClassWritablePropsHelper = { title: 123 };
// @ts-expect-error count expects number
const badRealClassProps: WidgetWritablePropsWritableProps = { count: '42' };
void [_t, _c, widgetProps, realClassProps, badWidgetProps, badRealClassProps];
"#;

    for dir in [&clean, &incremental] {
        fs::write(dir.join("collision-consumer.mts"), consumer).expect("write consumer");
        support::write_winrt_runtime_stub(dir);
        run_strict_tsc_verbatim(&tsc, dir, "collision-consumer.mts");
    }
}

fn build_class_named_omit_winmd() -> Vec<u8> {
    let mut file = writer::File::new("WritablePropsOmitClass");
    let ns = "Contoso.Shadow";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let unsealed_flags = TypeAttributes::Public | TypeAttributes::WindowsRuntime;
    let sealed_flags =
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime;

    let ibase = file.TypeDef(
        ns,
        "IBaseNode",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ibase), 0x4001);
    add_rw_prop(&mut file, "Label", Type::String);
    add_rw_prop(&mut file, "Size", Type::I32);
    add_rw_prop(&mut file, "Mode", Type::I32);

    let iomit = file.TypeDef(ns, "IOmit", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(iomit), 0x4002);
    add_rw_prop(&mut file, "Size", Type::String);
    add_ro_prop(&mut file, "Mode", Type::I32);
    add_rw_prop(&mut file, "Extra", Type::String);

    let base_cls = file.TypeDef(
        ns,
        "BaseNode",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        unsealed_flags,
    );
    let base_impl = file.InterfaceImpl(base_cls, &Type::named(ns, "IBaseNode"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(base_impl));

    let omit_cls = file.TypeDef(
        ns,
        "Omit",
        writer::TypeDefOrRef::TypeDef(base_cls),
        sealed_flags,
    );
    let omit_impl = file.InterfaceImpl(omit_cls, &Type::named(ns, "IOmit"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(omit_impl));

    file.into_stream()
}

#[test]
fn class_named_omit_shadowing_base_property_passes_strict_tsc() {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let tmp = support::TempDir::new("writable-props-omit-class");
    let winmd = tmp.path().join("omit-class.winmd");
    fs::write(&winmd, build_class_named_omit_winmd()).expect("write winmd");
    let out = tmp.path().join("out");

    let output = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args([
            "generate",
            "--lang",
            "js",
            "--namespace",
            "Contoso.Shadow",
            "--class-name",
            "BaseNode,Omit",
        ])
        .arg("--winmd")
        .arg(&winmd)
        .arg("--output")
        .arg(&out)
        .output()
        .expect("spawn codegen");
    assert!(
        output.status.success(),
        "codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let omit_dts = fs::read_to_string(out.join("contoso/shadow/Omit.d.ts")).expect("read Omit");
    assert!(
        omit_dts.contains("type _DynWinRtOmit<T, K extends keyof T>"),
        "expected local _DynWinRtOmit helper in Omit.d.ts:\n{omit_dts}"
    );
    assert!(
        omit_dts.contains(
            "export interface OmitWritableProps extends _DynWinRtOmit<BaseNodeWritableProps, 'mode' | 'size'> {"
        ),
        "OmitWritableProps must not reference shadowed global Omit:\n{omit_dts}"
    );

    fs::write(
        out.join("omit-consumer.mts"),
        r#"import type { BaseNodeWritableProps, Omit, OmitWritableProps } from './index.js';

declare const inst: Omit;
const _size: string = inst.size;
const _mode: number = inst.mode;

const baseProps: BaseNodeWritableProps = { label: 'a', size: 1, mode: 2 };
const omitProps: OmitWritableProps = { label: 'b', size: 'wide', extra: 'ok' };
// @ts-expect-error size was shadowed from number to string on Omit
const badSize: OmitWritableProps = { size: 10 };
// @ts-expect-error mode was hidden as readonly on Omit
const badMode: OmitWritableProps = { mode: 2 };

void [_size, _mode, baseProps, omitProps, badSize, badMode];
"#,
    )
    .expect("write omit-consumer.mts");

    support::write_winrt_runtime_stub(&out);
    run_strict_tsc_verbatim(&tsc, &out, "omit-consumer.mts");
}

fn build_three_pass_winmd() -> Vec<u8> {
    let mut file = writer::File::new("WritablePropsThreePass");
    let ns = "Contoso";
    let other_ns = "Other";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let unsealed_flags = TypeAttributes::Public | TypeAttributes::WindowsRuntime;
    let sealed_flags =
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime;

    let ibase = file.TypeDef(ns, "IBase", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(ibase), 0x5001);
    add_rw_prop(&mut file, "Title", Type::String);

    let iderived = file.TypeDef(ns, "IDerived", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(iderived), 0x5002);
    add_rw_prop(&mut file, "Subtitle", Type::String);

    let ibase_wp = file.TypeDef(
        ns,
        "IBaseWritableProps",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(ibase_wp), 0x5003);
    add_rw_prop(&mut file, "Count", Type::I32);

    let iother_base = file.TypeDef(
        other_ns,
        "IBase",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(
        &mut file,
        writer::HasAttribute::TypeDef(iother_base),
        0x5004,
    );
    add_rw_prop(&mut file, "Tag", Type::String);

    let base_cls = file.TypeDef(
        ns,
        "Base",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        unsealed_flags,
    );
    let base_impl = file.InterfaceImpl(base_cls, &Type::named(ns, "IBase"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(base_impl));

    let derived_cls = file.TypeDef(
        ns,
        "Derived",
        writer::TypeDefOrRef::TypeDef(base_cls),
        sealed_flags,
    );
    let derived_impl = file.InterfaceImpl(derived_cls, &Type::named(ns, "IDerived"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(derived_impl));

    let base_wp_cls = file.TypeDef(
        ns,
        "BaseWritableProps",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        sealed_flags,
    );
    let base_wp_impl = file.InterfaceImpl(base_wp_cls, &Type::named(ns, "IBaseWritableProps"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(base_wp_impl));

    let other_base_cls = file.TypeDef(
        other_ns,
        "Base",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        sealed_flags,
    );
    let other_base_impl = file.InterfaceImpl(other_base_cls, &Type::named(other_ns, "IBase"));
    add_default_attr(
        &mut file,
        writer::HasAttribute::InterfaceImpl(other_base_impl),
    );

    file.into_stream()
}

#[test]
fn three_pass_incremental_regeneration_preserves_subpath_writable_props_aliases() {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let tmp = support::TempDir::new("writable-props-three-pass");
    let winmd = tmp.path().join("three-pass.winmd");
    fs::write(&winmd, build_three_pass_winmd()).expect("write winmd");
    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");

    // Scenario A: Pass 1 (Base + Derived) -> Pass 2 (add real class BaseWritableProps) ->
    // Pass 3 (regenerate Base only while Derived stays retained) -> Pass 4 (idempotent Base regen).
    let dir_a = tmp.path().join("helper-collision");
    for args in [
        vec!["--namespace", "Contoso", "--class-name", "Base,Derived"],
        vec![
            "--namespace",
            "Contoso",
            "--class-name",
            "BaseWritableProps",
        ],
        vec!["--namespace", "Contoso", "--class-name", "Base"],
        vec!["--namespace", "Contoso", "--class-name", "Base"],
    ] {
        let out = Command::new(exe)
            .args(["generate", "--lang", "js"])
            .args(&args)
            .arg("--winmd")
            .arg(&winmd)
            .arg("--output")
            .arg(&dir_a)
            .output()
            .expect("spawn codegen");
        assert!(
            out.status.success(),
            "Scenario A ({args:?}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let base_dts_a = fs::read_to_string(dir_a.join("contoso/Base.d.ts")).expect("read Base.d.ts");
    assert!(
        base_dts_a.contains("export interface ContosoBaseClassWritablePropsHelper"),
        "{base_dts_a}"
    );
    assert!(
        base_dts_a
            .contains("export type { ContosoBaseClassWritablePropsHelper as BaseWritableProps };"),
        "regenerated Base.d.ts must preserve subpath alias BaseWritableProps for retained Derived.d.ts:\n{base_dts_a}"
    );
    let derived_dts_a =
        fs::read_to_string(dir_a.join("contoso/Derived.d.ts")).expect("read Derived.d.ts");
    assert!(
        derived_dts_a.contains("import type { BaseWritableProps } from './Base.js';"),
        "{derived_dts_a}"
    );
    let index_a = fs::read_to_string(dir_a.join("index.d.ts")).expect("read index.d.ts");
    assert!(
        index_a.contains("export { BaseWritableProps } from './contoso/BaseWritableProps.js';")
            && index_a.contains(
                "export type { ContosoBaseClassWritablePropsHelper } from './contoso/Base.js';"
            ),
        "{index_a}"
    );

    fs::write(
        dir_a.join("consumer.mts"),
        r#"import {
  Base,
  BaseWritableProps,
  Derived,
  type BaseWritablePropsWritableProps,
  type ContosoBaseClassWritablePropsHelper,
  type DerivedWritableProps,
} from './index.js';

declare const base: Base;
declare const derived: Derived;
declare const realCls: BaseWritableProps;
const _t: string = base.title;
const _s: string = derived.subtitle;
const _c: number = realCls.count;

const derivedProps: DerivedWritableProps = { title: 'hi', subtitle: 'there' };
const baseProps: ContosoBaseClassWritablePropsHelper = derivedProps;
const realClsProps: BaseWritablePropsWritableProps = { count: 7 };
// @ts-expect-error title expects string
const badDerived: DerivedWritableProps = { title: 123 };

void [_t, _s, _c, derivedProps, baseProps, realClsProps, badDerived];
"#,
    )
    .expect("write Scenario A consumer");
    support::write_winrt_runtime_stub(&dir_a);
    run_strict_tsc_verbatim(&tsc, &dir_a, "consumer.mts");

    // Scenario B: Pass 1 (Contoso.Base + Contoso.Derived) -> Pass 2 (add Other.Base) ->
    // Pass 3 (regenerate Contoso.Base only while Contoso.Derived stays retained).
    let dir_b = tmp.path().join("class-collision");
    for args in [
        vec!["--namespace", "Contoso", "--class-name", "Base,Derived"],
        vec!["--namespace", "Other", "--class-name", "Base"],
        vec!["--namespace", "Contoso", "--class-name", "Base"],
    ] {
        let out = Command::new(exe)
            .args(["generate", "--lang", "js"])
            .args(&args)
            .arg("--winmd")
            .arg(&winmd)
            .arg("--output")
            .arg(&dir_b)
            .output()
            .expect("spawn codegen");
        assert!(
            out.status.success(),
            "Scenario B ({args:?}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let base_dts_b = fs::read_to_string(dir_b.join("contoso/Base.d.ts")).expect("read Base.d.ts");
    assert!(
        base_dts_b.contains("export type { ContosoBaseWritableProps as BaseWritableProps };"),
        "regenerated colliding Base.d.ts must preserve subpath alias BaseWritableProps for retained Derived.d.ts:\n{base_dts_b}"
    );

    fs::write(
        dir_b.join("consumer.mts"),
        r#"import type {
  ContosoBaseWritableProps,
  DerivedWritableProps,
  OtherBaseWritableProps,
} from './index.js';

const derivedProps: DerivedWritableProps = { title: 'a', subtitle: 'b' };
const baseProps: ContosoBaseWritableProps = derivedProps;
const otherProps: OtherBaseWritableProps = { tag: 'x' };
// @ts-expect-error subtitle does not exist on OtherBaseWritableProps
const badOther: OtherBaseWritableProps = { subtitle: 'b' };
void [derivedProps, baseProps, otherProps, badOther];
"#,
    )
    .expect("write Scenario B consumer");
    support::write_winrt_runtime_stub(&dir_b);
    run_strict_tsc_verbatim(&tsc, &dir_b, "consumer.mts");
}

fn build_namespace_helper_collision_winmd() -> Vec<u8> {
    let mut file = writer::File::new("NamespaceHelperCollision");
    let ns = "PropsWritable";
    let other_ns = "Other";
    let obj_ref = file.TypeRef("System", "Object");
    let iface_flags = TypeAttributes::Public
        | TypeAttributes::Abstract
        | TypeAttributes::Interface
        | TypeAttributes::WindowsRuntime;
    let unsealed_flags = TypeAttributes::Public | TypeAttributes::WindowsRuntime;
    let sealed_flags =
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime;

    let iprops = file.TypeDef(ns, "IProps", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(iprops), 0x6001);
    add_rw_prop(&mut file, "Title", Type::String);

    let iderived = file.TypeDef(ns, "IDerived", writer::TypeDefOrRef::default(), iface_flags);
    add_guid(&mut file, writer::HasAttribute::TypeDef(iderived), 0x6002);
    add_rw_prop(&mut file, "Subtitle", Type::String);

    let iother = file.TypeDef(
        other_ns,
        "IProps",
        writer::TypeDefOrRef::default(),
        iface_flags,
    );
    add_guid(&mut file, writer::HasAttribute::TypeDef(iother), 0x6003);
    add_rw_prop(&mut file, "Tag", Type::String);

    let props_cls = file.TypeDef(
        ns,
        "Props",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        unsealed_flags,
    );
    let props_impl = file.InterfaceImpl(props_cls, &Type::named(ns, "IProps"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(props_impl));

    let derived_cls = file.TypeDef(
        ns,
        "Derived",
        writer::TypeDefOrRef::TypeDef(props_cls),
        sealed_flags,
    );
    let derived_impl = file.InterfaceImpl(derived_cls, &Type::named(ns, "IDerived"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(derived_impl));

    let other_cls = file.TypeDef(
        other_ns,
        "Props",
        writer::TypeDefOrRef::TypeRef(obj_ref),
        sealed_flags,
    );
    let other_impl = file.InterfaceImpl(other_cls, &Type::named(other_ns, "IProps"));
    add_default_attr(&mut file, writer::HasAttribute::InterfaceImpl(other_impl));

    file.into_stream()
}

#[test]
fn disambiguated_class_name_does_not_steal_own_writable_props_helper_across_three_passes() {
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };
    let tmp = support::TempDir::new("writable-props-ns-self-collision");
    let winmd = tmp.path().join("ns-self-collision.winmd");
    fs::write(&winmd, build_namespace_helper_collision_winmd()).expect("write winmd");
    let exe = env!("CARGO_BIN_EXE_dynwinrt-codegen");

    let inc = tmp.path().join("incremental");
    let clean = tmp.path().join("clean");

    // Pass 1: PropsWritable.Props + PropsWritable.Derived
    // Pass 2: Other.Props (disambiguating PropsWritable.Props must NOT claim `PropsWritableProps`)
    // Pass 3: regenerate PropsWritable.Props only while PropsWritable.Derived stays retained
    for args in [
        vec![
            "--namespace",
            "PropsWritable",
            "--class-name",
            "Props,Derived",
        ],
        vec!["--namespace", "Other", "--class-name", "Props"],
        vec!["--namespace", "PropsWritable", "--class-name", "Props"],
    ] {
        let out = Command::new(exe)
            .args(["generate", "--lang", "js"])
            .args(&args)
            .arg("--winmd")
            .arg(&winmd)
            .arg("--output")
            .arg(&inc)
            .output()
            .expect("spawn incremental codegen");
        assert!(
            out.status.success(),
            "incremental ({args:?}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Clean single-pass of the same three classes must match index.d.ts byte-for-byte.
    let out_clean = Command::new(exe)
        .args([
            "generate",
            "--lang",
            "js",
            "--class-name",
            "PropsWritable.Props,PropsWritable.Derived,Other.Props",
        ])
        .arg("--winmd")
        .arg(&winmd)
        .arg("--output")
        .arg(&clean)
        .output()
        .expect("spawn clean codegen");
    assert!(
        out_clean.status.success(),
        "clean codegen failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out_clean.stdout),
        String::from_utf8_lossy(&out_clean.stderr)
    );

    let inc_index = fs::read_to_string(inc.join("index.d.ts")).expect("read inc index.d.ts");
    let clean_index = fs::read_to_string(clean.join("index.d.ts")).expect("read clean index.d.ts");
    assert_eq!(
        inc_index, clean_index,
        "incremental and clean index.d.ts must match identically"
    );

    let props_dts =
        fs::read_to_string(inc.join("props-writable/Props.d.ts")).expect("read Props.d.ts");
    assert!(
        props_dts.contains("export declare class PropsWritablePropsClass {")
            && props_dts.contains("export interface PropsWritablePropsClassWritableProps {")
            && props_dts.contains(
                "export type { PropsWritablePropsClassWritableProps as PropsWritableProps };"
            ),
        "PropsWritable.Props must step to PropsWritablePropsClass and preserve PropsWritableProps alias:\n{props_dts}"
    );

    let consumer = r#"import type {
  DerivedWritableProps,
  OtherPropsWritableProps,
  PropsWritablePropsClass,
  PropsWritablePropsClassWritableProps,
} from './index.js';

declare const baseInst: PropsWritablePropsClass;
const _t: string = baseInst.title;

const derivedProps: DerivedWritableProps = { title: 'hello', subtitle: 'world' };
const baseProps: PropsWritablePropsClassWritableProps = derivedProps;
const otherProps: OtherPropsWritableProps = { tag: 'other' };
// @ts-expect-error title expects string
const badDerived: DerivedWritableProps = { title: 42 };
// @ts-expect-error _obj is not a writable property (DerivedWritableProps must extend interface, not class)
const badObj: DerivedWritableProps = { _obj: baseInst._obj };

void [_t, derivedProps, baseProps, otherProps, badDerived, badObj];
"#;

    for dir in [&inc, &clean] {
        fs::write(dir.join("consumer.mts"), consumer).expect("write consumer.mts");
        support::write_winrt_runtime_stub(dir);
        run_strict_tsc_verbatim(&tsc, dir, "consumer.mts");
    }
}
