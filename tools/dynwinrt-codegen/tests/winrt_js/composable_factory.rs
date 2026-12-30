// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;
use crate::support;

use std::collections::{HashMap, HashSet};

use dynwinrt_codegen::codegen::{javascript, project, render_dts, render_js};
use dynwinrt_codegen::meta::{
    ClassMeta, ConstructorKind, ConstructorMeta, InterfaceMeta, MethodMeta, ParamDirection,
    ParamMeta,
};
use dynwinrt_codegen::types::{TypeKind, TypeMeta, TypeRef};

#[test]
fn composable_factory_returns_public_instance() {
    let factory = InterfaceMeta {
        name: "IWidgetFactory".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        methods: vec![MethodMeta {
            name: "CreateInstance".into(),
            raw_name: "CreateInstance".into(),
            vtable_index: 6,
            params: vec![
                ParamMeta {
                    name: "outer".into(),
                    typ: TypeMeta::Object,
                    direction: ParamDirection::In,
                },
                ParamMeta {
                    name: "inner".into(),
                    typ: TypeMeta::Object,
                    direction: ParamDirection::Out,
                },
            ],
            return_type: Some(TypeMeta::RuntimeClass {
                namespace: "Contoso".into(),
                name: "Widget".into(),
                default_interface: Some(Box::new(TypeMeta::Interface {
                    namespace: "Contoso".into(),
                    name: "IWidget".into(),
                    iid: "22222222-2222-2222-2222-222222222222".into(),
                })),
            }),
            ..Default::default()
        }],
        ..Default::default()
    };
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
        factory_interfaces: vec![factory],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IWidgetOverrides".into(),
            namespace: "Contoso".into(),
            iid: "33333333-3333-3333-3333-333333333333".into(),
            methods: vec![MethodMeta {
                name: "MeasureOverride".into(),
                raw_name: "MeasureOverride".into(),
                vtable_index: 6,
                ..Default::default()
            }],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::PublicComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IWidgetFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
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
    let dts = render_dts::render(&projected);

    assert!(
        js.contains(
            "Widget._fromNative(Widget.f_IWidgetFactory(__factory => __rt.withOwnedInputs((_own) => _mIWidgetFactory(6).invokeAll(__factory,"
        ) && js.contains("])[1])))"),
        "composable factory must select the final public-instance output:\n{js}"
    );
    assert!(js.contains("static _fromNative(obj)"));
    assert!(js.contains("Object.create(Widget.prototype)"));
    assert!(!js.contains("Object.assign(Object.create("));
    assert!(!js.contains("_fromNativeExact"));
    assert!(js.contains("castProjectedValue"));
    assert!(js.contains("lifetime.js"));
    assert!(js.contains("constructor(...args)"));
    assert!(js.contains("this._obj = Widget.createInstance(null)._obj;"));
    assert!(js.contains("__rt.composeWinRtSubclass("));
    assert!(js.contains("invokeComposed("));
    let mut requirements =
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::SupportCapabilities::default();
    requirements.include_module(&js);
    assert!(
        requirements
            .shim(dynwinrt_codegen::codegen::winrt::javascript::JavaScriptModuleFormat::Cjs)
            .contains(r#"["composition"]"#)
    );
    assert!(js.contains("measureOverride()"));
    assert!(js.contains("__rt.withBaseCast(this._obj, IID_IWidgetOverrides"));
    assert!(js.contains("bindSlot(6)"));
    assert!(js.contains("dispose()"));
    assert!(js.contains("__rt.defineSymbolDispose("));
    assert!(!dts.contains("_fromNative"));
    assert!(dts.contains("constructor();"));
    assert!(dts.contains("protected measureOverride(): void;"));
    assert!(dts.contains("dispose(): void;"));
    assert!(dts.contains("export interface Widget {"));
    assert!(
        dts.contains(
            "declare const __WidgetMembers: abstract new () => Widget & _WinRtDisposable;"
        )
    );
    assert!(dts.contains("declare class __WidgetComposable extends __WidgetMembers {"));
    assert!(dts.contains("export declare const Widget: typeof __WidgetComposable;"));
    assert!(
        dts.contains("static createInstance(outer: WinRtAutoBoxable): Widget.Composable;"),
        "factory declaration must return the composable runtime class:\n{dts}"
    );

    let py = common::generate_class(
        &class,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
    );
    let pyi = common::generate_class_stub(
        &class,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
    );
    assert!(
        py.contains("(_s_IWidgetFactory[6] or _m_IWidgetFactory(6)).invoke_all(")
            && py.contains("return Widget._from_native(_results[1])"),
        "Python composable factory must select the final public-instance output:\n{py}"
    );
    assert!(!py.contains("_f_IWidgetFactory = None"));
    assert!(py.contains("return _dynwinrt_cached_factory('Contoso.Widget', IID_IWidgetFactory)"));
    assert!(
        py.contains(
            "self._set_native(type(self).create_instance(DynWinRTValue.null_value())._obj)"
        ),
        "Python composable constructor must pass an explicit null WinRT value for outer:\n{py}"
    );
    assert!(py.contains("if _is_python_subclass:"));
    assert!(py.contains(
        "(_s_IWidgetFactory[6] or _m_IWidgetFactory(6)).invoke_composed_with_plan(_factory, [], 0, 0, 1, False, _override_interfaces)"
    ));
    assert!(py.contains("_override_make_interface("));
    assert!(py.contains(
        "_dynwinrt_override_specs = ((_dynwinrt_override_spec_0, _dynwinrt_override_plan_0),)"
    ));
    assert!(py.contains("if _type is Widget:"));
    assert!(py.contains("'measure_override'"));
    assert!(py.contains("def measure_override(self):"));
    assert!(py.contains("self._obj.cast_base(IID_IWidgetOverrides)"));
    assert!(py.contains("self._dynwinrt_composition_owner = _composition_owner"));
    assert!(py.contains("native overrides require composable construction"));
    assert!(py.contains(
        "def register_xaml_runtime_class(cls, runtime_class_name: str, control_type: type):"
    ));
    assert!(py.contains(
        "_dynwinrt_register_xaml_runtime_class(runtime_class_name, 'Contoso.Widget', IID_IWidget, control_type, _native_overrides)"
    ));
    assert!(py.contains("control_type must be a Python subclass of Widget"));
    assert!(
        pyi.contains("def __init__(self) -> None: ..."),
        "Python composable constructor stub must hide the ABI-only outer argument:\n{pyi}"
    );
    assert!(pyi.contains("def measure_override(self) -> None: ..."));
    assert!(pyi.contains("def create_instance(outer: _DynWinRTObjectInput) -> 'Widget': ..."));
    assert!(pyi.contains(
        "native overrides are registered during construction; unsupported ABI shapes fail closed"
    ));
    assert!(pyi.contains(
        "def register_xaml_runtime_class(cls, runtime_class_name: str, control_type: type[Self]) -> DynWinRTXamlRegistration: ..."
    ));

    let mut duplicate_signature = class.clone();
    duplicate_signature.constructors.insert(
        0,
        ConstructorMeta {
            kind: ConstructorKind::DefaultActivation,
            factory_interface: None,
        },
    );
    let duplicate_js = render_js::render(&project::project_class(
        &Default::default(),
        &duplicate_signature,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    assert!(
        duplicate_js.contains("invokeComposed(")
            && duplicate_js.contains("__rt.composeWinRtSubclass("),
        "same-signature JS activation must retain composable subclass support:\n{duplicate_js}"
    );
    let duplicate_py = common::generate_class(
        &duplicate_signature,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
    );
    assert!(
        duplicate_py.contains(
            "(_s_IWidgetFactory[6] or _m_IWidgetFactory(6)).invoke_composed_with_plan(_factory, [], 0, 0, 1, False, _override_interfaces)"
        ),
        "same-signature activation must retain composable subclass support:\n{duplicate_py}"
    );

    // Rich WinRT types (like Object) are now supported by the generalized engine!
    let mut object_override = class.clone();
    object_override.overridable_interfaces[0].methods[0]
        .params
        .push(ParamMeta {
            name: "value".into(),
            typ: TypeMeta::Object,
            direction: ParamDirection::In,
        });
    let object_py = common::generate_class(
        &object_override,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
    );
    assert!(object_py.contains("_dynwinrt_override_spec_0"));
    assert!(object_py.contains("def measure_override(self, value):"));

    // An overridable interface with invalid/unresolved IID fails closed cleanly.
    let mut unsupported_override = class.clone();
    unsupported_override.overridable_interfaces[0].iid = String::new();
    let unsupported_js = render_js::render(&project::project_class(
        &Default::default(),
        &unsupported_override,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    assert!(
        unsupported_js.contains("const __allOverrides_Widget = [\"measureOverride\"];")
            && unsupported_js.contains("const __overrideSpecs_Widget = [];"),
        "JS unsupported overridable interface must fail closed via empty specs:\n{unsupported_js}"
    );
    let unsupported_py = common::generate_class(
        &unsupported_override,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
    );
    assert!(unsupported_py.contains("Widget native override ABI is unsupported: "));
    assert!(unsupported_py.contains("difference(())"));
    assert!(!unsupported_py.contains("_dynwinrt_override_spec_0"));

    let mut protected = class.clone();
    protected.constructors[0].kind = ConstructorKind::ProtectedComposition;
    let projected = project::project_class(
        &Default::default(),
        &protected,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let protected_js = render_js::render(&projected);
    let protected_dts = render_dts::render(&projected);
    assert!(
        protected_js.contains(
            "Widget cannot be constructed directly; subclass it to use its protected constructor."
        ),
        "direct instantiation of protected JS composable class must fail closed:\n{protected_js}"
    );
    assert!(
        protected_js.contains("invokeComposed(")
            && protected_js.contains("__rt.composeWinRtSubclass("),
        "protected JS composable class must support subclass composition:\n{protected_js}"
    );
    assert!(
        protected_dts.contains("protected constructor();")
            && !protected_dts.contains("private constructor();")
            && protected_dts.contains("protected measureOverride(): void;"),
        "protected JS composable class .d.ts must emit protected constructor and overridable methods:\n{protected_dts}"
    );
    assert!(
        protected_dts
            .contains("static createInstance(outer: WinRtAutoBoxable): Widget.Composable;")
    );

    let protected_py = common::generate_class(
        &protected,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
    );
    let protected_pyi = common::generate_class_stub(
        &protected,
        &HashSet::from(["Widget".into()]),
        &HashSet::new(),
        &HashSet::new(),
    );
    assert!(
        !protected_py.contains("self._set_native(type(self).create_instance("),
        "protected composition must not become a public Python constructor:\n{protected_py}"
    );
    assert!(
        protected_py.contains(
            "Widget cannot be constructed directly; subclass it to use its protected constructor"
        ),
        "direct instantiation of protected composable class must fail closed:\n{protected_py}"
    );
    assert!(
        protected_py.contains("invoke_composed_with_plan("),
        "protected composable class must allow subclass composition:\n{protected_py}"
    );
    assert!(
        !protected_py.contains("def create() -> 'Widget':"),
        "protected composable class must not expose static create() alias:\n{protected_py}"
    );
    assert!(
        protected_pyi.contains("Protected composable constructor")
            && protected_pyi.contains("def __init__(self) -> None: ...")
            && protected_pyi.contains("def measure_override(self) -> None: ..."),
        "protected composition stub must support subclass super().__init__() and super().measure_override():\n{protected_pyi}"
    );
}

#[test]
fn python_zero_arg_create_instance_gets_typed_create_alias() {
    let factory = InterfaceMeta {
        name: "IWidgetFactory".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        methods: vec![MethodMeta {
            name: "CreateInstance".into(),
            raw_name: "CreateInstance".into(),
            vtable_index: 6,
            return_type: Some(TypeMeta::RuntimeClass {
                namespace: "Contoso".into(),
                name: "Widget".into(),
                default_interface: None,
            }),
            ..Default::default()
        }],
        ..Default::default()
    };
    let class = ClassMeta {
        name: "Widget".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Widget".into(),
        factory_interfaces: vec![factory],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::FactoryActivation,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IWidgetFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };
    let known = HashSet::from(["Widget".into()]);

    let py = common::generate_class(&class, &known, &HashSet::new(), &HashSet::new());
    let pyi = common::generate_class_stub(&class, &known, &HashSet::new(), &HashSet::new());

    assert!(py.contains("def create() -> 'Widget':"));
    assert!(py.contains("return Widget.create_instance()"));
    assert!(pyi.contains("def create() -> 'Widget': ..."));
}

#[test]
fn class_without_default_interface_tracks_each_ownership_path_once() {
    let class = ClassMeta {
        name: "Opaque".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Opaque".into(),
        ..Default::default()
    };
    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["Opaque".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    assert_eq!(
        js.matches("__rt.trackProjectedValue(obj, 'Opaque')")
            .count(),
        2,
        "owned and borrowed raw values must each be tracked once:\n{js}"
    );
    assert!(js.contains("static _fromNative(obj)"));
    assert!(js.contains("static _fromNativeBorrowed(obj)"));
}

#[test]
fn parameterized_default_interface_uses_computed_iid() {
    let piid = "913337e9-11a1-4345-a3a2-4e7f956e222d";
    let row_type = TypeMeta::RuntimeClass {
        namespace: "Microsoft.UI.Xaml.Controls".into(),
        name: "RowDefinition".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Microsoft.UI.Xaml.Controls".into(),
            name: "IRowDefinition".into(),
            iid: "fe870f2f-89ef-5dac-9f33-968d0dc577c3".into(),
        })),
    };
    let vector_view_name = javascript::parameterized_name(
        "Windows.Foundation.Collections",
        "IVectorView",
        "bbe1fa4c-b0e3-4583-baef-1f1b2e483e56",
        std::slice::from_ref(&row_type),
    );
    let class = ClassMeta {
        name: "RowDefinitionCollection".into(),
        namespace: "Microsoft.UI.Xaml.Controls".into(),
        full_name: "Microsoft.UI.Xaml.Controls.RowDefinitionCollection".into(),
        default_interface: Some(InterfaceMeta {
            name: "IVector_RowDefinition".into(),
            namespace: "Windows.Foundation.Collections".into(),
            iid: piid.into(),
            generic_piid: Some(piid.into()),
            generic_args: vec![row_type.clone()],
            methods: vec![
                MethodMeta {
                    name: "GetView".into(),
                    raw_name: "GetView".into(),
                    vtable_index: 8,
                    return_type: Some(TypeMeta::Parameterized {
                        namespace: "Windows.Foundation.Collections".into(),
                        name: "IVectorView`1".into(),
                        piid: "bbe1fa4c-b0e3-4583-baef-1f1b2e483e56".into(),
                        args: vec![row_type.clone()],
                    }),
                    ..Default::default()
                },
                MethodMeta {
                    name: "IndexOf".into(),
                    raw_name: "IndexOf".into(),
                    vtable_index: 9,
                    params: vec![
                        ParamMeta {
                            name: "value".into(),
                            typ: row_type.clone(),
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "index".into(),
                            typ: TypeMeta::U32,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Append".into(),
                    raw_name: "Append".into(),
                    vtable_index: 12,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: row_type.clone(),
                        direction: ParamDirection::In,
                    }],
                    ..Default::default()
                },
                MethodMeta {
                    name: "GetMany".into(),
                    raw_name: "GetMany".into(),
                    vtable_index: 16,
                    params: vec![
                        ParamMeta {
                            name: "startIndex".into(),
                            typ: TypeMeta::U32,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "items".into(),
                            typ: TypeMeta::Array(Box::new(row_type.clone())),
                            direction: ParamDirection::OutFill,
                        },
                    ],
                    return_type: Some(TypeMeta::U32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "ReplaceAll".into(),
                    raw_name: "ReplaceAll".into(),
                    vtable_index: 17,
                    params: vec![ParamMeta {
                        name: "items".into(),
                        typ: TypeMeta::Array(Box::new(row_type)),
                        direction: ParamDirection::In,
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from([
            "RowDefinition".into(),
            "RowDefinitionCollection".into(),
            vector_view_name.clone(),
        ]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);

    let expected = "DynWinRtType.parameterized(WinGuid.parse('913337e9-11a1-4345-a3a2-4e7f956e222d'), [DynWinRtType.runtimeClass('Microsoft.UI.Xaml.Controls.RowDefinition', DynWinRtType.interface(WinGuid.parse('fe870f2f-89ef-5dac-9f33-968d0dc577c3')))]).iid()";
    assert!(js.contains(&format!("const IID_IVector_RowDefinition = {expected};")));
    assert!(js.contains(&format!("const IID_RowDefinitionCollection = {expected};")));
    assert!(js.contains("exports.IID_RowDefinitionCollection = IID_RowDefinitionCollection;"));
    assert!(!js.contains("require('./IVector_RowDefinition.js')"));
    assert!(js.contains(&format!("require('./{vector_view_name}.js')")));
    assert!(js.contains("_mIVector_RowDefinition(9).invokeAll(this._obj"));
    assert!(dts.contains("indexOf(value: RowDefinition): number;"));
    assert!(dts.contains("append(value: RowDefinition): void;"));
    assert!(dts.contains("getMany(startIndex: number, items: RowDefinition[]): RowDefinition[];"));
    assert!(dts.contains("replaceAll(items: RowDefinition[]): void;"));

    let py = common::generate_class(
        &class,
        &HashSet::from([
            "RowDefinition".into(),
            "RowDefinitionCollection".into(),
            "IVectorView_RowDefinition".into(),
        ]),
        &HashSet::new(),
        &HashSet::new(),
    );
    assert!(py.contains("IID_IVector_RowDefinition = DynWinRTType.parameterized("));
    assert!(py.contains("_dynwinrt_default_iid = IID_IVector_RowDefinition"));
    assert!(py.contains("def index_of(self, value: 'RowDefinitionLike') -> tuple[int, bool]:"));
    assert!(
        py.contains("(_s_IVector_RowDefinition[9] or _m_IVector_RowDefinition(9)).invoke_all(")
    );
}

#[test]
fn winui_application_projects_fluent_bootstrap_helpers() {
    let application = ClassMeta {
        name: "Application".into(),
        namespace: "Microsoft.UI.Xaml".into(),
        full_name: "Microsoft.UI.Xaml.Application".into(),
        default_interface: Some(InterfaceMeta {
            name: "IApplication".into(),
            namespace: "Microsoft.UI.Xaml".into(),
            iid: "33333333-3333-3333-3333-333333333333".into(),
            ..Default::default()
        }),
        static_interfaces: vec![InterfaceMeta {
            name: "IApplicationStatics".into(),
            namespace: "Microsoft.UI.Xaml".into(),
            iid: "44444444-4444-4444-4444-444444444444".into(),
            methods: vec![MethodMeta {
                name: "Start".into(),
                raw_name: "Start".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "callback".into(),
                    typ: TypeMeta::Interface {
                        namespace: "Microsoft.UI.Xaml".into(),
                        name: "ApplicationInitializationCallback".into(),
                        iid: "d8eef1c9-1234-56f1-9963-45dd9c80a661".into(),
                    },
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::DefaultActivation,
            factory_interface: None,
        }],
        ..Default::default()
    };
    let known_types = HashSet::from([
        "Application".into(),
        "ApplicationInitializationCallback".into(),
        "XamlControlsXamlMetaDataProvider".into(),
        "Microsoft.UI.Xaml.XamlTypeInfo.XamlControlsXamlMetaDataProvider".into(),
        "XamlControlsResources".into(),
        "Microsoft.UI.Xaml.Controls.XamlControlsResources".into(),
        "ResourceManager".into(),
        "Microsoft.Windows.ApplicationModel.Resources.ResourceManager".into(),
    ]);
    let delegate_names = HashSet::from(["ApplicationInitializationCallback".into()]);
    let delegate_sigs = HashMap::from([(
        "ApplicationInitializationCallback".into(),
        "(p: DynWinRtValue) => void".into(),
    )]);

    let projected = project::project_class(
        &Default::default(),
        &application,
        &known_types,
        &delegate_names,
        &HashSet::new(),
        &delegate_sigs,
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);

    assert!(js.contains("static createWithMetadataProvider(metadataProvider, onLaunched)"));
    assert!(js.contains("static create(onLaunched)"));
    assert!(js.contains("const _callback_d = (__get_ApplicationInitializationCallbackCreate())("));
    assert!(js.contains("ApplicationInitializationCallback.js"));
    assert!(js.contains("f81c4e72-7a18-4a30-9126-6f62b6bdac83"));
    assert!(js.contains("DynWinRtValue.createXamlApplication"));
    assert!(
        js.contains("_launched?.release(); _launchedOwner?.release();"),
        "{js}"
    );
    assert!(
        js.contains("_launchedValue?.release(); _launchedOwner?.release(); __rt.releaseProjected(_provider);"),
        "{js}"
    );
    assert!(js.contains("static startScheduled(callback)"));
    assert!(js.contains(".invokeScheduled("));
    let mut requirements =
        dynwinrt_codegen::codegen::winrt::javascript::lifetime::SupportCapabilities::default();
    requirements.include_module(&js);
    assert!(
        requirements
            .shim(dynwinrt_codegen::codegen::winrt::javascript::JavaScriptModuleFormat::Cjs)
            .contains(r#""scheduled""#)
    );
    assert!(!js.contains("registerWinuiDispatcherQueue"));
    assert!(!js.contains("setWinuiDispatcherLoopActive"));
    assert!(js.contains("let _resourcesInitialized = false"));
    assert!(js.contains("getWinappsdkResourcePriPath"));
    assert!(js.contains("hasPackageIdentity"));
    assert!(js.contains("onResourceManagerRequested"));
    assert!(js.contains("(__get_ResourceManager()).createInstance"));
    assert!(
        js.contains(
            "resources.mergedDictionaries.append((__get_XamlControlsResources()).create())"
        )
    );
    assert!(dts.contains(
        "static createWithMetadataProvider(metadataProvider: XamlControlsXamlMetaDataProvider, onLaunched?: () => void): Application;"
    ));
    assert!(dts.contains("static startScheduled(callback:"));
    assert!(dts.contains("): Promise<void>;"));
    assert!(dts.contains("static create(onLaunched?: () => void): Application;"));
    assert!(dts.contains("private constructor();"));

    let py = common::generate_class(&application, &known_types, &delegate_names, &HashSet::new());
    let pyi =
        common::generate_class_stub(&application, &known_types, &delegate_names, &HashSet::new());
    assert!(py.contains("def create_with_metadata_provider("));
    assert!(py.contains("def create(on_launched: Callable[[], object] | None = None)"));
    assert!(
        !py.contains("_factory = Application._get_s_IApplicationStatics()")
            && py.contains("(_s_IApplicationStatics[6] or _m_IApplicationStatics(6)).set_obj("),
        "Python Application.Start should use unified GIL-releasing fast setter:\n{py}"
    );
    assert!(
        !py.contains(".invoke_detached("),
        "Python codegen should not emit legacy invoke_detached() special cases:\n{py}"
    );
    assert!(py.contains("_app = Application.get_current()"));
    assert!(!py.contains("_app = Application.current"));
    assert!(py.contains("[DynWinRTType.object()], lambda _args: on_launched()).to_value()"));
    assert!(!py.contains("[DynWinRTType.object(), DynWinRTType.object()], lambda _sender, _args"));
    assert!(pyi.contains(
        "def create_with_metadata_provider(metadata_provider: 'XamlControlsXamlMetaDataProvider', on_launched: Callable[[], object] | None = ...) -> 'Application': ..."
    ));
    assert!(pyi.contains(
        "def create(on_launched: Callable[[], object] | None = ...) -> 'Application': ..."
    ));
}

#[test]
fn winui_application_without_extension_dependencies_has_no_bootstrap_helpers() {
    let application = ClassMeta {
        name: "Application".into(),
        namespace: "Microsoft.UI.Xaml".into(),
        full_name: "Microsoft.UI.Xaml.Application".into(),
        ..Default::default()
    };
    let known_types = HashSet::from(["Application".into()]);
    let projected = project::project_class(
        &Default::default(),
        &application,
        &known_types,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);
    let py = common::generate_class(&application, &known_types, &HashSet::new(), &HashSet::new());
    let pyi =
        common::generate_class_stub(&application, &known_types, &HashSet::new(), &HashSet::new());

    assert!(!js.contains("createWithMetadataProvider"));
    assert!(!dts.contains("createWithMetadataProvider"));
    assert!(!py.contains("create_with_metadata_provider"));
    assert!(!pyi.contains("create_with_metadata_provider"));
}

#[test]
fn protected_composable_python_subclass_and_super_pass_strict_mypy_and_pyright() {
    use dynwinrt_codegen::codegen::{python, python_stub};
    use dynwinrt_codegen::types::{FieldMeta, TypeIdentity, TypeIdentityKind};
    use std::process::Command;

    let mypy_python = common::resolve_mypy();
    let pyright = common::resolve_pyright();
    if mypy_python.is_none() && pyright.is_none() {
        return;
    }

    let size_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Size".into(),
        fields: vec![
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let panel_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "Panel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IPanel".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
        })),
    };
    let panel = ClassMeta {
        name: "Panel".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Panel".into(),
        is_agile: true,
        default_interface: Some(InterfaceMeta {
            name: "IPanel".into(),
            namespace: "Contoso".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
            methods: vec![MethodMeta {
                name: "get_Tag".into(),
                raw_name: "get_Tag".into(),
                vtable_index: 6,
                is_property_getter: true,
                return_type: Some(TypeMeta::String),
                ..Default::default()
            }],
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IPanelFactory".into(),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![
                MethodMeta {
                    name: "CreateInstance".into(),
                    raw_name: "CreateInstance".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "CreateInstanceWithTag".into(),
                    raw_name: "CreateInstanceWithTag".into(),
                    vtable_index: 7,
                    params: vec![
                        ParamMeta {
                            name: "tag".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IPanelOverrides".into(),
            namespace: "Contoso".into(),
            iid: "33333333-3333-3333-3333-333333333333".into(),
            methods: vec![
                MethodMeta {
                    name: "MeasureOverride".into(),
                    raw_name: "MeasureOverride".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "availableSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "OnApplyTemplate".into(),
                    raw_name: "OnApplyTemplate".into(),
                    vtable_index: 7,
                    ..Default::default()
                },
                MethodMeta {
                    name: "GoToElementStateCore".into(),
                    raw_name: "GoToElementStateCore".into(),
                    vtable_index: 8,
                    params: vec![
                        ParamMeta {
                            name: "stateName".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "useTransitions".into(),
                            typ: TypeMeta::Bool,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::ProtectedComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IPanelFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let scratch = std::env::temp_dir().join(format!(
        "dynwinrt-composable-typecheck-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    let pkg = common::python_fixture_package(&scratch.join("pkg"));
    std::fs::create_dir_all(&pkg).unwrap();
    let context = python::PythonProjectionContext::packaged([
        TypeIdentity::named(TypeIdentityKind::Class, "Contoso", "Panel"),
        size_struct.type_identity(),
    ])
    .unwrap();

    std::fs::write(
        pkg.join("_typing.pyi"),
        python_stub::generate_typing_support_module(),
    )
    .unwrap();
    std::fs::write(
        pkg.join("_runtime.pyi"),
        python_stub::generate_runtime_support_stub(),
    )
    .unwrap();
    std::fs::write(
        pkg.join("_runtime.py"),
        python::generate_runtime_support_module(),
    )
    .unwrap();
    let size_mod = context.implementation_module_for_type(&size_struct);
    common::write_python_module_file(
        &pkg,
        &size_mod,
        "py",
        &python::generate_struct(&context, &size_struct).unwrap(),
    );
    common::write_python_module_file(
        &pkg,
        &size_mod,
        "pyi",
        &python_stub::generate_struct_stub(&context, &size_struct).unwrap(),
    );
    let panel_mod =
        context.implementation_module_for_named(TypeIdentityKind::Class, "Contoso", "Panel");
    common::write_python_module_file(
        &pkg,
        &panel_mod,
        "py",
        &python::generate_class(&context, &panel, &HashSet::new()),
    );
    common::write_python_module_file(
        &pkg,
        &panel_mod,
        "pyi",
        &python_stub::generate_class_stub(&context, &panel, &HashSet::new()),
    );
    std::fs::write(
        pkg.join("__init__.py"),
        python::generate_index(&context, std::slice::from_ref(&panel), &[], &[]),
    )
    .unwrap();
    std::fs::write(
        pkg.join("__init__.pyi"),
        python_stub::generate_index_stub(&context, std::slice::from_ref(&panel), &[], &[]),
    )
    .unwrap();

    let positive = scratch.join("positive.py");
    std::fs::write(
        &positive,
        format!(
            r#"from __future__ import annotations
from pkg import Panel
from pkg.{size_mod} import Size

class MyPanel(Panel):
    def __init__(self, tag: str) -> None:
        super().__init__(tag)

    def measure_override(self, available_size: Size) -> Size:
        base: Size = super().measure_override(available_size)
        return Size(base.width + 10.0, base.height + 20.0)

    def on_apply_template(self) -> None:
        super().on_apply_template()

    def go_to_element_state_core(self, state_name: str, use_transitions: bool) -> bool:
        return super().go_to_element_state_core(state_name, use_transitions)

class SubPanel(MyPanel):
    def __init__(self) -> None:
        super().__init__("sub")

    def measure_override(self, available_size: Size) -> Size:
        return super().measure_override(available_size)

p: Panel = SubPanel()
_tag: str = p.tag
_reg = Panel.register_xaml_runtime_class("Contoso.SubPanel", SubPanel)
"#
        ),
    )
    .unwrap();

    let negative_cases = [
        (
            "bad_param.py",
            format!(
                r#"from __future__ import annotations
from pkg import Panel
from pkg.{size_mod} import Size

class BadOverrideParam(Panel):
    def measure_override(self, available_size: int) -> Size:
        return Size(1.0, 2.0)
"#
            ),
        ),
        (
            "bad_return.py",
            format!(
                r#"from __future__ import annotations
from pkg import Panel
from pkg.{size_mod} import Size

class BadOverrideReturn(Panel):
    def measure_override(self, available_size: Size) -> str:
        return "wrong"
"#
            ),
        ),
        (
            "bad_super.py",
            format!(
                r#"from __future__ import annotations
from pkg import Panel
from pkg.{size_mod} import Size

class BadSuperCall(Panel):
    def measure_override(self, available_size: Size) -> Size:
        return super().measure_override("not-a-size")
"#
            ),
        ),
    ];
    for (file, content) in &negative_cases {
        std::fs::write(scratch.join(file), content).unwrap();
    }

    if let Some(python_exe) = mypy_python {
        let mypy_path = common::python_fixture_mypy_path(&scratch, true);
        let mut cmd = Command::new(&python_exe);
        cmd.args(["-m", "mypy", "--strict", "--no-pretty", "positive.py"])
            .args(negative_cases.iter().map(|(file, _)| *file))
            .current_dir(&scratch)
            .env("MYPYPATH", &mypy_path);
        let output = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "mypy --strict unexpectedly accepted negative cases:\n{stdout}\n{stderr}"
        );
        let mut error_files = std::collections::HashSet::new();
        for line in stdout.lines().filter(|line| line.contains(": error:")) {
            let prefix = line.split_once(": error:").unwrap().0;
            let file_part = prefix.rsplit_once(':').map(|(p, _)| p).unwrap_or(prefix);
            let file_name = std::path::Path::new(file_part)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(file_part);
            assert_ne!(
                file_name, "positive.py",
                "mypy --strict positive failed:\n{stdout}\n{stderr}"
            );
            assert!(
                negative_cases.iter().any(|(f, _)| *f == file_name),
                "mypy --strict reported unexpected error outside negative cases:\n{line}\nfull:\n{stdout}\n{stderr}"
            );
            error_files.insert(file_name.to_string());
        }
        for (file, _) in &negative_cases {
            assert!(
                error_files.contains(*file),
                "mypy --strict unexpectedly accepted {file}:\n{stdout}\n{stderr}"
            );
        }
    }

    if let Some(pyright_exe) = pyright {
        common::python_fixture_pyright_config(&scratch);
        let mut cmd = Command::new(&pyright_exe);
        cmd.arg("--outputjson")
            .arg(&positive)
            .args(negative_cases.iter().map(|(file, _)| scratch.join(file)))
            .current_dir(&scratch);
        let output = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "pyright unexpectedly accepted negative cases:\n{stdout}\n{stderr}"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
                panic!("failed to parse pyright JSON ({err}):\n{stdout}\n{stderr}");
            });
        let mut error_files = std::collections::HashSet::new();
        for diag in report["generalDiagnostics"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["severity"].as_str() == Some("error"))
        {
            let file_name = diag["file"]
                .as_str()
                .and_then(|f| std::path::Path::new(f).file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("");
            assert_ne!(
                file_name, "positive.py",
                "pyright positive failed:\n{stdout}\n{stderr}"
            );
            assert!(
                negative_cases.iter().any(|(f, _)| *f == file_name),
                "pyright reported unexpected error outside negative cases:\n{diag}\nfull:\n{stdout}"
            );
            error_files.insert(file_name.to_string());
        }
        for (file, _) in &negative_cases {
            assert!(
                error_files.contains(*file),
                "pyright unexpectedly accepted {file}:\n{stdout}\n{stderr}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn generated_python_composable_class_executes_against_real_com_fixture() {
    use dynwinrt_codegen::codegen::python;
    use dynwinrt_codegen::types::{FieldMeta, TypeIdentity, TypeIdentityKind};
    use std::process::Command;

    let python_exe = common::resolve_python();
    let probe = Command::new(&python_exe)
        .args([
            "-c",
            "import dynwinrt; assert hasattr(dynwinrt.dynwinrt, '_TestComposablePanelFixture')",
        ])
        .output();
    if !probe.is_ok_and(|out| out.status.success()) {
        eprintln!(
            "Skipping generated runtime composition test: dynwinrt with test-hooks unavailable under {}",
            python_exe.display()
        );
        return;
    }

    let size_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Size".into(),
        fields: vec![
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let i32_array = TypeMeta::Array(Box::new(TypeMeta::I32));
    let panel_type = TypeMeta::RuntimeClass {
        namespace: "Tests".into(),
        name: "ComposablePanel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Tests".into(),
            name: "IComposablePanel".into(),
            iid: "7a2b1c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into(),
        })),
    };
    let class = ClassMeta {
        name: "ComposablePanel".into(),
        namespace: "Tests".into(),
        full_name: "Tests.ComposablePanel".into(),
        is_agile: true,
        default_interface: Some(InterfaceMeta {
            name: "IComposablePanel".into(),
            namespace: "Tests".into(),
            iid: "7a2b1c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into(),
            methods: vec![
                MethodMeta {
                    name: "get_Tag".into(),
                    raw_name: "get_Tag".into(),
                    vtable_index: 6,
                    is_property_getter: true,
                    return_type: Some(TypeMeta::String),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerMeasure".into(),
                    raw_name: "TriggerMeasure".into(),
                    vtable_index: 7,
                    params: vec![ParamMeta {
                        name: "availableSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerArrange".into(),
                    raw_name: "TriggerArrange".into(),
                    vtable_index: 8,
                    params: vec![ParamMeta {
                        name: "finalSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerApplyTemplate".into(),
                    raw_name: "TriggerApplyTemplate".into(),
                    vtable_index: 9,
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerGoToState".into(),
                    raw_name: "TriggerGoToState".into(),
                    vtable_index: 10,
                    params: vec![
                        ParamMeta {
                            name: "stateName".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "useTransitions".into(),
                            typ: TypeMeta::Bool,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerSlot15".into(),
                    raw_name: "TriggerSlot15".into(),
                    vtable_index: 11,
                    params: vec![
                        ParamMeta {
                            name: "code".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "text".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::String),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerTransformArray".into(),
                    raw_name: "TriggerTransformArray".into(),
                    vtable_index: 12,
                    params: vec![ParamMeta {
                        name: "values".into(),
                        typ: i32_array.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(i32_array.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerEchoObject".into(),
                    raw_name: "TriggerEchoObject".into(),
                    vtable_index: 13,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(TypeMeta::Object),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IPanelFactory".into(),
            namespace: "Tests".into(),
            iid: "9c4d3e5f-6071-4c8d-ae9f-1a2b3c4d5e6f".into(),
            methods: vec![
                MethodMeta {
                    name: "CreateInstance".into(),
                    raw_name: "CreateInstance".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "CreateInstanceWithTag".into(),
                    raw_name: "CreateInstanceWithTag".into(),
                    vtable_index: 7,
                    params: vec![
                        ParamMeta {
                            name: "tag".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IPanelOverrides".into(),
            namespace: "Tests".into(),
            iid: "8b3c2d4e-5f60-4b7c-9d8e-0f1a2b3c4d5e".into(),
            methods: vec![
                MethodMeta {
                    name: "MeasureOverride".into(),
                    raw_name: "MeasureOverride".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "availableSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "ArrangeOverride".into(),
                    raw_name: "ArrangeOverride".into(),
                    vtable_index: 7,
                    params: vec![ParamMeta {
                        name: "finalSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "OnApplyTemplate".into(),
                    raw_name: "OnApplyTemplate".into(),
                    vtable_index: 8,
                    ..Default::default()
                },
                MethodMeta {
                    name: "GoToElementStateCore".into(),
                    raw_name: "GoToElementStateCore".into(),
                    vtable_index: 9,
                    params: vec![
                        ParamMeta {
                            name: "stateName".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "useTransitions".into(),
                            typ: TypeMeta::Bool,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved10".into(),
                    raw_name: "Reserved10".into(),
                    vtable_index: 10,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved11".into(),
                    raw_name: "Reserved11".into(),
                    vtable_index: 11,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved12".into(),
                    raw_name: "Reserved12".into(),
                    vtable_index: 12,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved13".into(),
                    raw_name: "Reserved13".into(),
                    vtable_index: 13,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved14".into(),
                    raw_name: "Reserved14".into(),
                    vtable_index: 14,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "FormatAtSlot15".into(),
                    raw_name: "FormatAtSlot15".into(),
                    vtable_index: 15,
                    params: vec![
                        ParamMeta {
                            name: "code".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "text".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::String),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TransformArray".into(),
                    raw_name: "TransformArray".into(),
                    vtable_index: 16,
                    params: vec![ParamMeta {
                        name: "values".into(),
                        typ: i32_array.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(i32_array.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "EchoObject".into(),
                    raw_name: "EchoObject".into(),
                    vtable_index: 17,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(TypeMeta::Object),
                    ..Default::default()
                },
                MethodMeta {
                    name: "FillAndSplit".into(),
                    raw_name: "FillAndSplit".into(),
                    vtable_index: 18,
                    params: vec![
                        ParamMeta {
                            name: "outCount".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::Out,
                        },
                        ParamMeta {
                            name: "buffer".into(),
                            typ: i32_array.clone(),
                            direction: ParamDirection::OutFill,
                        },
                        ParamMeta {
                            name: "scale".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::ProtectedComposition,
            factory_interface: Some(TypeRef {
                namespace: "Tests".into(),
                name: "IPanelFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let scratch = std::env::temp_dir().join(format!(
        "dynwinrt-generated-composable-rt-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    let pkg = scratch.join("genpkg");
    std::fs::create_dir_all(&pkg).unwrap();
    let overrides_iface = class.overridable_interfaces[0].clone();
    let context = python::PythonProjectionContext::packaged([
        TypeIdentity::named(TypeIdentityKind::Class, "Tests", "ComposablePanel"),
        TypeIdentity::named(TypeIdentityKind::Interface, "Tests", "IPanelOverrides"),
        size_struct.type_identity(),
    ])
    .unwrap();
    std::fs::write(
        pkg.join("_runtime.py"),
        python::generate_runtime_support_module(),
    )
    .unwrap();
    let size_mod = context.implementation_module_for_type(&size_struct);
    common::write_python_module_file(
        &pkg,
        &size_mod,
        "py",
        &python::generate_struct(&context, &size_struct).unwrap(),
    );
    let overrides_mod = context.implementation_module_for_named(
        TypeIdentityKind::Interface,
        "Tests",
        "IPanelOverrides",
    );
    common::write_python_module_file(
        &pkg,
        &overrides_mod,
        "py",
        &python::generate_interface(&context, &overrides_iface),
    );
    let panel_mod = context.implementation_module_for_named(
        TypeIdentityKind::Class,
        "Tests",
        "ComposablePanel",
    );
    common::write_python_module_file(
        &pkg,
        &panel_mod,
        "py",
        &python::generate_class(&context, &class, &HashSet::new()),
    );
    std::fs::write(
        pkg.join("__init__.py"),
        python::generate_index(
            &context,
            std::slice::from_ref(&class),
            std::slice::from_ref(&overrides_iface),
            &[],
        ),
    )
    .unwrap();

    let runner = scratch.join("run_generated.py");
    std::fs::write(
        &runner,
        format!(
            r#"import gc, sys, weakref
sys.path.insert(0, r"{root}")
import dynwinrt
from dynwinrt import projected_lifetime_scope, release_projected, ro_initialize
# Import standalone IPanelOverrides FIRST so its In-before-Out reordered signature
# claims IID_PANEL_OVERRIDES in the global MetadataTable before ComposablePanel loads!
import genpkg.{overrides_mod}
from genpkg.{panel_mod} import ComposablePanel
from genpkg.{size_mod} import Size

ro_initialize(1)
fixture = dynwinrt.dynwinrt._TestComposablePanelFixture(protected_only=True)
ComposablePanel._get_f_IPanelFactory = staticmethod(lambda: fixture.factory())

# 1. Direct instantiation of ProtectedComposition class must fail closed!
try:
    ComposablePanel()
except TypeError as exc:
    assert "cannot be constructed directly" in str(exc)
else:
    raise AssertionError("Direct ProtectedComposition construction should have failed")

# 2. Multi-level Python subclassing + super().__init__(tag) + super().measure_override(Size)!
class BasePanel(ComposablePanel):
    def __init__(self, tag: str) -> None:
        super().__init__(tag)

    def measure_override(self, available_size: Size) -> Size:
        assert isinstance(available_size, Size)
        base = super().measure_override(available_size)
        return Size(base.width + 10.0, base.height + 20.0)

    def go_to_element_state_core(self, state_name: str, use_transitions: bool) -> bool:
        return state_name == "Custom" or super().go_to_element_state_core(state_name, use_transitions)

    def format_at_slot15(self, code: int, text: str) -> str:
        return f"gen:{{super().format_at_slot15(code, text)}}"

    def transform_array(self, values: list[int]) -> list[int]:
        return [x + 1 for x in super().transform_array(values)]

class DerivedPanel(BasePanel):
    def measure_override(self, available_size: Size) -> Size:
        mid = super().measure_override(available_size)
        return Size(mid.width * 2.0, mid.height * 2.0)

with projected_lifetime_scope():
    p = DerivedPanel("real-gen")
    assert p.tag == "real-gen"
    res = p.trigger_measure(Size(80.0, 40.0))
    assert (res.width, res.height) == (100.0, 80.0)
    assert fixture.base_measure_calls == 1
    arr = p.trigger_arrange(Size(12.0, 34.0))
    assert (arr.width, arr.height) == (13.0, 36.0)
    assert fixture.base_arrange_calls == 1
    p.trigger_apply_template()
    assert fixture.base_apply_template_calls == 1
    assert p.trigger_go_to_state("Custom", False) is True
    assert p.trigger_go_to_state("Pressed", True) is True
    assert p.trigger_slot15(9, "ok") == "gen:base:9:ok"
    assert p.trigger_transform_array([2, 3]) == [5, 7]
    # Interleaved [out] i32 + [out_fill] i32[] before [in] i32 via super()
    # must succeed over real libffi + MetadataTable even though standalone
    # IPanelOverrides registered its reordered signature first!
    assert p.fill_and_split(3, 10) == {{"out_count": 3, "buffer": [0, 10, 20], "result": True}}
assert fixture.inner_drops == 1

# 3. Self-release inside generated override callback does not UAF!
class SelfReleasing(ComposablePanel):
    def measure_override(self, available_size: Size) -> Size:
        release_projected(self)
        return Size(available_size.width + 1.0, available_size.height + 2.0)

sr = SelfReleasing()
out = sr.trigger_measure(Size(5.0, 6.0))
assert (out.width, out.height) == (6.0, 8.0)
assert fixture.inner_drops == 2

# 4. Cyclic GC cleans up standalone generated subclass automatically!
ep = BasePanel("gc")
ep_ref = weakref.ref(ep)
del ep
gc.collect()
assert ep_ref() is None
assert fixture.inner_drops == 3

# 5. External Python alias to generated subclass's `._obj` keeps overrides alive
#    across gc.collect(), then collects cleanly once the alias drops!
ap = BasePanel("alias")
ap_ref = weakref.ref(ap)
alias = ap._obj
del ap
gc.collect()
assert ap_ref() is not None
assert fixture.inner_drops == 3
assert ap_ref().trigger_measure(Size(10.0, 20.0)).width == 15.0
del alias
gc.collect()
assert ap_ref() is None
assert fixture.inner_drops == 4

# 6. If `_set_native` raises midway during composed construction, `_composed_owner`
#    disconnects, native handles are released immediately (no GC needed), and
#    `_dynwinrt_native_ready` is reset to False on any retained `self`.
retained = []
class FailingSetNativePanel(BasePanel):
    def _set_native(self, obj, _allow_native_overrides=False, _composition_owner=None):
        retained.append(self)
        super()._set_native(
            obj,
            _allow_native_overrides=_allow_native_overrides,
            _composition_owner=_composition_owner,
        )
        raise RuntimeError("boom after _set_native")

try:
    FailingSetNativePanel("fail-init")
except RuntimeError as exc:
    assert "boom after _set_native" in str(exc)
else:
    raise AssertionError("FailingSetNativePanel should have raised")
assert fixture.inner_drops == 5
assert getattr(retained[0], "_dynwinrt_native_ready", False) is False
print("GENERATED_COMPOSABLE_RUNTIME_OK")
"#,
            root = scratch.display(),
        ),
    )
    .unwrap();

    let run = Command::new(&python_exe).arg(&runner).output().unwrap();
    assert!(
        run.status.success(),
        "Generated Python composable runtime test (standalone-first import order) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).contains("GENERATED_COMPOSABLE_RUNTIME_OK"));

    // Also run the reverse import order in a fresh process: ComposablePanel FIRST,
    // then standalone IPanelOverrides, verifying both coexist without IID collisions.
    let runner_rev = scratch.join("run_generated_reverse_order.py");
    std::fs::write(
        &runner_rev,
        format!(
            r#"import sys
sys.path.insert(0, r"{root}")
import dynwinrt
from dynwinrt import projected_lifetime_scope, ro_initialize
from genpkg.{panel_mod} import ComposablePanel
import genpkg.{overrides_mod}

ro_initialize(1)
fixture = dynwinrt.dynwinrt._TestComposablePanelFixture(protected_only=True)
ComposablePanel._get_f_IPanelFactory = staticmethod(lambda: fixture.factory())

class SubPanel(ComposablePanel):
    def __init__(self) -> None:
        super().__init__()

with projected_lifetime_scope():
    p = SubPanel()
    assert p.fill_and_split(4, 5) == {{"out_count": 4, "buffer": [0, 5, 10, 15], "result": True}}
assert fixture.inner_drops == 1
print("REVERSE_IMPORT_ORDER_OK")
"#,
            root = scratch.display(),
        ),
    )
    .unwrap();
    let run_rev = Command::new(&python_exe).arg(&runner_rev).output().unwrap();
    let _ = std::fs::remove_dir_all(&scratch);
    assert!(
        run_rev.status.success(),
        "Generated Python composable runtime test (subclass-first import order) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run_rev.stdout),
        String::from_utf8_lossy(&run_rev.stderr)
    );
    assert!(String::from_utf8_lossy(&run_rev.stdout).contains("REVERSE_IMPORT_ORDER_OK"));
}

#[test]
fn composable_overrides_capability_is_conditional_and_preserved_incrementally() {
    use std::process::Command;

    let Some(winmd) = common::resolve_windows_winmd() else {
        return;
    };
    let scratch =
        std::env::temp_dir().join(format!("dynwinrt-composable-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let out_dir = scratch.join("uri_only");
    std::fs::create_dir_all(&out_dir).unwrap();

    // 1. Non-composable package (Windows.Foundation.Uri) must NOT require composable-overrides.
    let gen_uri = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "Uri",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(
        gen_uri.status.success(),
        "{}",
        String::from_utf8_lossy(&gen_uri.stderr)
    );
    let pkg_dir = common::python_package_dir(&out_dir);
    let runtime_py = std::fs::read_to_string(pkg_dir.join("_runtime.py")).unwrap();
    let root_init = std::fs::read_to_string(pkg_dir.join("__init__.py")).unwrap();
    assert!(
        !runtime_py.contains("composable-overrides"),
        "non-composable _runtime.py must not require composable-overrides:\n{runtime_py}"
    );
    assert!(
        !root_init.contains("composable-overrides"),
        "non-composable __init__.py must not require composable-overrides:\n{root_init}"
    );

    // Verify the generated Uri package imports cleanly against a baseline runtime
    // that intentionally does NOT advertise `composable-overrides`.
    let python_exe = common::resolve_python();
    let probe = format!(
        r#"import sys, types
BASELINE = frozenset({{"winrt-core", "projected-lifetime-scope", "interface-implementations", "try-query-interface", "collection-views", "projection-support-v1"}})
seen_caps = []
def _req(min_abi, max_abi, caps=()):
    seen_caps.append(tuple(caps))
    missing = set(caps) - BASELINE
    if missing:
        raise RuntimeError(f"missing: {{sorted(missing)}}")
try:
    import dynwinrt
    dynwinrt._require_runtime_contract = _req
except ModuleNotFoundError:
    stub = types.ModuleType("dynwinrt")
    stub._require_runtime_contract = _req
    sys.modules["dynwinrt"] = stub
sys.path.insert(0, r"{root}")
import {pkg}
assert seen_caps, "expected _check_runtime_contract() to run on import"
assert all("composable-overrides" not in c for c in seen_caps)
if hasattr(sys.modules["dynwinrt"], "DynWinRTType"):
    assert hasattr({pkg}, "Uri")
print("BASELINE_COMPAT_OK")
"#,
        root = pkg_dir.parent().unwrap().display(),
        pkg = pkg_dir.file_name().unwrap().to_string_lossy(),
    );
    let import_check = Command::new(&python_exe)
        .args(["-c", &probe])
        .output()
        .unwrap();
    assert!(
        import_check.status.success(),
        "non-composable Uri package failed baseline import check:\n{}\n{}",
        String::from_utf8_lossy(&import_check.stdout),
        String::from_utf8_lossy(&import_check.stderr)
    );

    // 2. Incrementally add a composable class (Windows.UI.Xaml.Controls.Panel)
    //    -> both _runtime.py and __init__.py must now require composable-overrides.
    let gen_panel = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.UI.Xaml.Controls",
            "--class-name",
            "Panel",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(
        gen_panel.status.success(),
        "{}",
        String::from_utf8_lossy(&gen_panel.stderr)
    );
    let runtime_after_panel = std::fs::read_to_string(pkg_dir.join("_runtime.py")).unwrap();
    let root_after_panel = std::fs::read_to_string(pkg_dir.join("__init__.py")).unwrap();
    assert!(runtime_after_panel.contains("composable-overrides"));
    assert!(root_after_panel.contains("composable-overrides"));

    // 3. Incrementally add another non-composable class (WwwFormUrlDecoder) into
    //    the same package -> composable-overrides must remain required!
    let gen_www = Command::new(env!("CARGO_BIN_EXE_dynwinrt-codegen"))
        .args(["generate", "--winmd"])
        .arg(&winmd)
        .args([
            "--namespace",
            "Windows.Foundation",
            "--class-name",
            "WwwFormUrlDecoder",
            "--lang",
            "py",
            "--output",
        ])
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(
        gen_www.status.success(),
        "{}",
        String::from_utf8_lossy(&gen_www.stderr)
    );
    let runtime_after_www = std::fs::read_to_string(pkg_dir.join("_runtime.py")).unwrap();
    let root_after_www = std::fs::read_to_string(pkg_dir.join("__init__.py")).unwrap();
    assert!(runtime_after_www.contains("composable-overrides"));
    assert!(root_after_www.contains("composable-overrides"));

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn overridable_super_registration_preserves_interleaved_winmd_param_order_and_releases_base() {
    use dynwinrt_codegen::codegen::python;
    use dynwinrt_codegen::types::{TypeIdentity, TypeIdentityKind};
    use std::process::Command;

    let i32_array = TypeMeta::Array(Box::new(TypeMeta::I32));
    let widget_type = TypeMeta::RuntimeClass {
        namespace: "Tests".into(),
        name: "InterleavedWidget".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Tests".into(),
            name: "IInterleavedWidget".into(),
            iid: "11111111-2222-3333-4444-555555555551".into(),
        })),
    };
    let class = ClassMeta {
        name: "InterleavedWidget".into(),
        namespace: "Tests".into(),
        full_name: "Tests.InterleavedWidget".into(),
        default_interface: Some(InterfaceMeta {
            name: "IInterleavedWidget".into(),
            namespace: "Tests".into(),
            iid: "11111111-2222-3333-4444-555555555551".into(),
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IInterleavedWidgetFactory".into(),
            namespace: "Tests".into(),
            iid: "11111111-2222-3333-4444-555555555552".into(),
            methods: vec![MethodMeta {
                name: "CreateInstance".into(),
                raw_name: "CreateInstance".into(),
                vtable_index: 6,
                params: vec![
                    ParamMeta {
                        name: "baseInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "innerInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::Out,
                    },
                ],
                return_type: Some(widget_type),
                ..Default::default()
            }],
            ..Default::default()
        }],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IInterleavedOverrides".into(),
            namespace: "Tests".into(),
            iid: "11111111-2222-3333-4444-555555555553".into(),
            methods: vec![MethodMeta {
                name: "FillAndSplit".into(),
                raw_name: "FillAndSplit".into(),
                vtable_index: 6,
                params: vec![
                    ParamMeta {
                        name: "outCount".into(),
                        typ: TypeMeta::I32,
                        direction: ParamDirection::Out,
                    },
                    ParamMeta {
                        name: "buffer".into(),
                        typ: i32_array.clone(),
                        direction: ParamDirection::OutFill,
                    },
                    ParamMeta {
                        name: "scale".into(),
                        typ: TypeMeta::I32,
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::Bool),
                ..Default::default()
            }],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::ProtectedComposition,
            factory_interface: Some(TypeRef {
                namespace: "Tests".into(),
                name: "IInterleavedWidgetFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let context = python::PythonProjectionContext::packaged([TypeIdentity::named(
        TypeIdentityKind::Class,
        "Tests",
        "InterleavedWidget",
    )])
    .unwrap();
    let py = python::generate_class(&context, &class, &HashSet::new());

    // Exact WinMD parameter order must be bound privately via `_bind_slot` (immune to
    // first-wins global IID table collisions) AND match the override spec:
    // out(i32) -> out_fill(i32[]) -> in(i32) -> out(bool).
    let expected_sig = "DynWinRTMethodSig().add_out(DynWinRTType.i32_type()).add_out_fill(DynWinRTType.array_type(DynWinRTType.i32_type())).add_in(DynWinRTType.i32_type()).add_out(DynWinRTType.bool_type())";
    assert!(
        py.contains(&format!("6: {expected_sig}._bind_slot(6),")),
        "overridable base handle must bind privately in exact WinMD parameter order:\n{py}"
    );
    assert!(
        !py.contains("register_interface(\n    \"IInterleavedOverrides\""),
        "overridable base handle must not mutate global IID registration table:\n{py}"
    );
    assert!(
        py.contains(&format!("lambda: {expected_sig}")),
        "override spec must use identical WinMD parameter order:\n{py}"
    );
    // Base super() method must deterministically release `_base` in finally.
    assert!(
        py.contains("_base = self._obj.cast_base(IID_IInterleavedOverrides)"),
        "super() base method should bind `_base`:\n{py}"
    );
    assert!(
        py.contains("finally:\n            _base.release()"),
        "super() base method should release `_base` in finally:\n{py}"
    );
    // Composed constructor must disconnect owner, release handles, and reset `_dynwinrt_native_ready` on failure.
    assert!(
        py.contains("_composed_owner.disconnect()"),
        "composed __init__ should disconnect `_composed_owner` on failure:\n{py}"
    );
    assert!(
        py.contains("self._dynwinrt_native_ready = False"),
        "composed __init__ should reset `_dynwinrt_native_ready` on failure:\n{py}"
    );

    // Execute generated module against a minimal Python fake verifying private `_bind_slot`
    // signature order, `super().fill_and_split(capacity, scale)` call + `_base.release()`
    // (on both success and error), and composed `__init__` cleanup + `_dynwinrt_native_ready = False`.
    let scratch =
        std::env::temp_dir().join(format!("dynwinrt-interleaved-super-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let pkg = scratch.join("interpkg");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("_runtime.py"),
        python::generate_runtime_support_module(),
    )
    .unwrap();
    let widget_mod = context.implementation_module_for_named(
        TypeIdentityKind::Class,
        "Tests",
        "InterleavedWidget",
    );
    common::write_python_module_file(&pkg, &widget_mod, "py", &py);
    std::fs::write(
        pkg.join("__init__.py"),
        python::generate_index(&context, std::slice::from_ref(&class), &[], &[]),
    )
    .unwrap();

    let python_exe = common::resolve_python();
    let probe = format!(
        r#"import sys, types

bound_slots = {{}}
registered = {{}}
base_releases = []
owner_disconnects = []
handle_releases = []
invoke_should_raise = False

class FakeSig:
    def __init__(self):
        self.steps = []
    def add_in(self, t):
        self.steps.append(("in", t)); return self
    def add_out(self, t):
        self.steps.append(("out", t)); return self
    def add_out_fill(self, t):
        self.steps.append(("out_fill", t)); return self
    def _bind_slot(self, slot):
        m = FakeMethod(self)
        bound_slots[slot] = self
        return m

class FakeMethod:
    def __init__(self, sig):
        self.sig = sig
    def invoke_all(self, obj, args):
        if invoke_should_raise:
            raise RuntimeError("native boom")
        # args[0] is fill buffer array (len=3), args[1] is scale=10
        assert len(args) == 2
        cap = len(args[0].values)
        scale = args[1].val
        return [
            FakeValue(cap),
            FakeValue([FakeValue(i * scale) for i in range(cap)], is_array=True),
            FakeValue(True),
        ]
    def invoke_composed_with_plan(self, factory, args, outer_idx, inner_idx, inst_idx, agile, overrides):
        return (FakeValue("raw", tag="composed_obj"), FakeOwner())

class FakeReg:
    def __init__(self, name):
        self.name = name
        self.methods = {{}}
        self.next_slot = 6
    def add_method(self, name, sig):
        self.methods[self.next_slot] = (name, sig)
        self.next_slot += 1
        return self
    def method(self, slot):
        return FakeMethod(self.methods[slot][1])

class FakeType:
    @staticmethod
    def register_interface(name, iid):
        r = FakeReg(name)
        registered[name] = r
        return r
    @staticmethod
    def i32_type(): return "i32"
    @staticmethod
    def bool_type(): return "bool"
    @staticmethod
    def object(): return "object"
    @staticmethod
    def array_type(elem): return f"array({{elem}})"
    @staticmethod
    def interface(iid): return f"iface({{iid}})"
    @staticmethod
    def runtime_class(name, default): return f"rc({{name}})"

class FakeArray:
    def __init__(self, values):
        self.values = list(values)
    @staticmethod
    def from_object_values(values, elem_type):
        return FakeArray(values)
    def to_value(self):
        return FakeValue(self.values, is_array=True)
    def to_values(self):
        return list(self.values)

class FakeValue:
    def __init__(self, val, *, is_array=False, tag="val"):
        self.val = val
        self.values = val if is_array else []
        self.tag = tag
        self.released = False
    @staticmethod
    def from_i32(v): return FakeValue(v)
    @staticmethod
    def from_bool(v): return FakeValue(v)
    @staticmethod
    def null_value(): return FakeValue(None)
    def to_i32(self): return self.val
    def to_number(self): return self.val
    def to_bool(self): return self.val
    def as_array(self): return FakeArray(self.values)
    def is_null(self): return self.val is None
    def cast(self, iid): return FakeValue("casted", tag="casted_obj")
    def cast_base(self, iid):
        return FakeValue("base", tag="base_view")
    def release(self):
        self.released = True
        if self.tag == "base_view":
            base_releases.append(self)
        else:
            handle_releases.append(self.tag)
    def _transfer_composition_gc(self, src): pass
    def _attach_composition_gc(self, owner): pass

class FakeOwner:
    def disconnect(self):
        owner_disconnects.append(True)

stub_mod = types.ModuleType("dynwinrt")
enable_projection(stub_mod)
stub_mod._require_runtime_contract = lambda *a, **kw: None
stub_mod.register_xaml_runtime_class = lambda *a, **kw: None
stub_mod.DynWinRTType = FakeType
stub_mod.DynWinRTMethodSig = FakeSig
stub_mod.DynWinRTValue = FakeValue
stub_mod.DynWinRTArray = FakeArray
stub_mod.DynWinRTStruct = object
stub_mod.DynWinRtDelegate = object
stub_mod.DynWinRTOverrideInterface = object
stub_mod.WinGUID = types.SimpleNamespace(parse=lambda s: s)
stub_mod.DynWinRTInterfacePlan = object
stub_mod.DynWinRTImplementationMethod = object
stub_mod.DynWinRTImplementation = object
stub_mod.DynWinRTImplementationDescriptor = object
stub_inner = types.ModuleType("dynwinrt.dynwinrt")
for name in [
    "_dynwinrt_array", "_dynwinrt_datetime_to_ticks", "_dynwinrt_guid",
    "_dynwinrt_map", "_dynwinrt_map_view", "_dynwinrt_new_map", "_dynwinrt_new_vector",
    "_dynwinrt_ticks_to_datetime", "_dynwinrt_ticks_to_timedelta", "_dynwinrt_timedelta_to_ticks",
    "_dynwinrt_cache_projected", "_dynwinrt_projected_from_native",
    "_dynwinrt_track_projected", "_dynwinrt_uuid", "_dynwinrt_vector", "_dynwinrt_vector_view",
    "_dynwinrt_wrap_delegate_callback", "_active_projected_lifetime_scope",
]:
    setattr(stub_inner, name, lambda *a, **kw: None)
stub_inner._dynwinrt_bind_overload = lambda params, args, kwargs: () if not args and not kwargs else None
stub_impl = types.ModuleType("dynwinrt._implementation")
stub_impl._implementation_check = lambda value, cond, label: value if cond else (_ for _ in ()).throw(TypeError(label))
stub_impl._implementation_scalar = lambda value, kind, label: value
stub_impl._implementation_field = lambda d, key, label: d[key]
stub_impl._implementation_array = lambda values, *a, **kw: list(values)
stub_impl._implementation_make_factory = lambda *a, **kw: None
stub_impl._implementation_sync = lambda value, label: value
stub_impl._implementation_void = lambda value, label: []
stub_impl._override_make_interface = lambda *a, **kw: None
stub_mod.dynwinrt = stub_inner
sys.modules["dynwinrt"] = stub_mod
sys.modules["dynwinrt.dynwinrt"] = stub_inner
sys.modules["dynwinrt._implementation"] = stub_impl

sys.path.insert(0, r"{root}")
from interpkg import InterleavedWidget

# 1. Verify exact WinMD order bound privately without polluting global interface registration.
assert "IInterleavedOverrides" not in registered
assert bound_slots[6].steps == [("out", "i32"), ("out_fill", "array(i32)"), ("in", "i32"), ("out", "bool")], bound_slots[6].steps

# 2. Verify super().fill_and_split(3, 10) works and releases `_base` on both success and failure.
w = object.__new__(InterleavedWidget)
w._obj = FakeValue("primary", tag="primary")
res = w.fill_and_split(3, 10)
assert res == {{"out_count": 3, "buffer": [0, 10, 20], "result": True}}, res
assert len(base_releases) == 1

invoke_should_raise = True
try:
    w.fill_and_split(2, 5)
except RuntimeError:
    pass
else:
    raise AssertionError("expected native boom")
assert len(base_releases) == 2

# 3. Verify composed __init__ cleans up owner + partial `_obj` + `_composed_obj` and resets `_dynwinrt_native_ready`.
retained = []
class BrokenSub(InterleavedWidget):
    def _set_native(self, obj, _allow_native_overrides=False, _composition_owner=None):
        retained.append(self)
        super()._set_native(obj, _allow_native_overrides=_allow_native_overrides, _composition_owner=_composition_owner)
        raise RuntimeError("set_native failed")

InterleavedWidget._get_f_IInterleavedWidgetFactory = staticmethod(lambda: FakeValue("factory", tag="factory"))
try:
    BrokenSub()
except RuntimeError as exc:
    assert "set_native failed" in str(exc)
else:
    raise AssertionError("expected set_native failed")
assert owner_disconnects == [True]
assert "casted_obj" in handle_releases
assert "composed_obj" in handle_releases
assert getattr(retained[0], "_dynwinrt_native_ready", False) is False
print("INTERLEAVED_SUPER_AND_CLEANUP_OK")
"#,
        root = scratch.display(),
    );
    let run = Command::new(&python_exe)
        .args(["-c", &common::with_projection_stub(&probe)])
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&scratch);
    assert!(
        run.status.success(),
        "Interleaved super() & cleanup probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).contains("INTERLEAVED_SUPER_AND_CLEANUP_OK"));
}

#[test]
fn protected_composable_js_subclass_and_super_pass_strict_tsc() {
    use dynwinrt_codegen::types::FieldMeta;

    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let size_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Size".into(),
        fields: vec![
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let i32_array = TypeMeta::Array(Box::new(TypeMeta::I32));
    let panel_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "Panel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IPanel".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
        })),
    };
    let panel = ClassMeta {
        name: "Panel".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Panel".into(),
        is_agile: false,
        default_interface: Some(InterfaceMeta {
            name: "IPanel".into(),
            namespace: "Contoso".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
            methods: vec![MethodMeta {
                name: "get_Tag".into(),
                raw_name: "get_Tag".into(),
                vtable_index: 6,
                is_property_getter: true,
                return_type: Some(TypeMeta::String),
                ..Default::default()
            }],
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IPanelFactory".into(),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![
                MethodMeta {
                    name: "CreateInstance".into(),
                    raw_name: "CreateInstance".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "CreateInstanceWithTag".into(),
                    raw_name: "CreateInstanceWithTag".into(),
                    vtable_index: 7,
                    params: vec![
                        ParamMeta {
                            name: "tag".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IPanelOverrides".into(),
            namespace: "Contoso".into(),
            iid: "33333333-3333-3333-3333-333333333333".into(),
            methods: vec![
                MethodMeta {
                    name: "MeasureOverride".into(),
                    raw_name: "MeasureOverride".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "availableSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct),
                    ..Default::default()
                },
                MethodMeta {
                    name: "OnApplyTemplate".into(),
                    raw_name: "OnApplyTemplate".into(),
                    vtable_index: 7,
                    ..Default::default()
                },
                MethodMeta {
                    name: "TransformArray".into(),
                    raw_name: "TransformArray".into(),
                    vtable_index: 8,
                    params: vec![ParamMeta {
                        name: "values".into(),
                        typ: i32_array.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(i32_array.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "FillAndSplit".into(),
                    raw_name: "FillAndSplit".into(),
                    vtable_index: 9,
                    params: vec![
                        ParamMeta {
                            name: "outCount".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::Out,
                        },
                        ParamMeta {
                            name: "buffer".into(),
                            typ: i32_array,
                            direction: ParamDirection::OutFill,
                        },
                        ParamMeta {
                            name: "scale".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::ProtectedComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IPanelFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let mut public_panel = panel.clone();
    public_panel.name = "PublicPanel".into();
    public_panel.full_name = "Contoso.PublicPanel".into();
    public_panel.constructors[0].kind = ConstructorKind::PublicComposition;
    for method in &mut public_panel.factory_interfaces[0].methods {
        method.return_type = Some(TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "PublicPanel".into(),
            default_interface: Some(Box::new(TypeMeta::Interface {
                namespace: "Contoso".into(),
                name: "IPanel".into(),
                iid: "22222222-2222-2222-2222-222222222222".into(),
            })),
        });
    }

    let tmp = support::TempDir::new("composable-tsc");
    support::write_winrt_runtime_stub(tmp.path());
    std::fs::write(
        tmp.path().join("lifetime.d.ts"),
        javascript::lifetime::LIFETIME_MODULE_DTS,
    )
    .unwrap();
    let known = HashSet::from(["Panel".into(), "PublicPanel".into()]);
    let panel_dts = render_dts::render(&project::project_class(
        &Default::default(),
        &panel,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let public_dts = render_dts::render(&project::project_class(
        &Default::default(),
        &public_panel,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    std::fs::write(tmp.path().join("Panel.d.ts"), &panel_dts).unwrap();
    std::fs::write(tmp.path().join("PublicPanel.d.ts"), &public_dts).unwrap();

    std::fs::write(
        tmp.path().join("consumer.ts"),
        r#"import { Panel } from './Panel.js';
import { PublicPanel } from './PublicPanel.js';
import { disposeComposition, getCompositionOwner } from './lifetime.js';

class BasePanel extends Panel {
  constructor(tag?: string) {
    if (tag !== undefined) {
      super(tag);
    } else {
      super();
    }
  }

  protected override measureOverride(availableSize: { width: number; height: number }): { width: number; height: number } {
    const base = super.measureOverride(availableSize);
    return { width: base.width + 10, height: base.height + 20 };
  }

  override onApplyTemplate(): void {
    super.onApplyTemplate();
  }

  protected override transformArray(values: number[]): number[] {
    return super.transformArray(values).map((n) => n + 1);
  }

  protected override fillAndSplit(bufferCapacity: number, scale: number): { outCount: number; buffer: number[]; result: boolean } {
    return super.fillAndSplit(bufferCapacity, scale);
  }
}

class GrandChildPanel extends BasePanel {
  protected override measureOverride(availableSize: { width: number; height: number }): { width: number; height: number } {
    const mid = super.measureOverride(availableSize);
    return { width: mid.width * 2, height: mid.height * 2 };
  }
}

const g = new GrandChildPanel('hero');
const tag: string = g.tag;
const owner = getCompositionOwner(g);
owner?.disconnect();
const errText: string | null | undefined = owner?.takeError();
disposeComposition(g);
g.dispose();
void tag;
void errText;

{
  using scopedPanel = new GrandChildPanel('scoped');
  void scopedPanel.tag;
}

// Public composable class supports both direct construction and subclassing.
const directPublic = new PublicPanel();
directPublic.dispose();

class CustomPublicPanel extends PublicPanel {
  override onApplyTemplate(): void {
    super.onApplyTemplate();
  }
}
const customPublic = new CustomPublicPanel();
customPublic.dispose();

// --- Negative checks ---

// @ts-expect-error Protected composable constructor cannot be called directly.
const badDirect = new Panel();
void badDirect;

const asPanel: Panel = g;
// @ts-expect-error Protected overridable method cannot be invoked from outside subclasses.
asPanel.measureOverride({ width: 1, height: 2 });

class BadOverrideReturn extends Panel {
  // @ts-expect-error Return type must match Size structural contract.
  protected override measureOverride(_availableSize: { width: number; height: number }): string {
    return 'wrong';
  }
}
void BadOverrideReturn;

class BadSuperArg extends Panel {
  constructor() {
    // @ts-expect-error Protected constructor does not accept a number argument.
    super(123);
  }
}
void BadSuperArg;
"#,
    )
    .unwrap();

    let tsconfig = serde_json::json!({
        "compilerOptions": {
            "target": "ESNext",
            "lib": ["ESNext"],
            "module": "Node16",
            "moduleResolution": "Node16",
            "strict": true,
            "noImplicitOverride": true,
            "noEmit": true,
            "skipLibCheck": false,
            "types": []
        },
        "include": ["globals.d.ts", "lifetime.d.ts", "Panel.d.ts", "PublicPanel.d.ts", "consumer.ts"],
        "exclude": ["node_modules"]
    });
    let tsconfig_path = tmp.path().join("tsconfig.json");
    std::fs::write(
        &tsconfig_path,
        serde_json::to_vec_pretty(&tsconfig).unwrap(),
    )
    .unwrap();
    let output = support::tsc_command(&tsc)
        .args(["--noEmit", "-p"])
        .arg(&tsconfig_path)
        .current_dir(tmp.path())
        .output()
        .expect("spawn tsc");
    assert!(
        output.status.success(),
        "strict tsc failed on composable JS/TS declarations!\nstdout:\n{}\nstderr:\n{}\nPanel.d.ts:\n{panel_dts}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cjs_lazy_barrel_forwards_new_target_for_subclassing() {
    use std::process::Command;

    let esm_index = "export { Panel } from './Panel.js';\n";
    let cjs_barrel = javascript::generator::esm_index_to_cjs_lazy(esm_index);
    let tmp = support::TempDir::new("cjs-barrel-subclass");
    std::fs::write(
        tmp.path().join("Panel.js"),
        r#"'use strict';
class Panel {
    constructor(tag) {
        this.targetName = new.target.name;
        this.isDirect = new.target === Panel;
        this.tag = tag;
    }
}
exports.Panel = Panel;
"#,
    )
    .unwrap();
    std::fs::write(tmp.path().join("index.cjs"), &cjs_barrel).unwrap();
    std::fs::write(
        tmp.path().join("check.cjs"),
        r#"'use strict';
const assert = require('node:assert/strict');
const { Panel } = require('./index.cjs');
const direct = new Panel('direct');
assert.equal(direct.isDirect, true);
assert.equal(direct.targetName, 'Panel');

class CustomPanel extends Panel {
    constructor(tag) { super(tag); }
}
const sub = new CustomPanel('sub');
assert.equal(sub instanceof CustomPanel, true);
assert.equal(sub.isDirect, false);
assert.equal(sub.targetName, 'CustomPanel');
assert.equal(sub.tag, 'sub');
console.log('CJS_BARREL_SUBCLASS_OK');
"#,
    )
    .unwrap();
    let output = Command::new("node")
        .arg(tmp.path().join("check.cjs"))
        .output()
        .expect("run node");
    assert!(
        output.status.success(),
        "CJS lazy barrel subclass check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("CJS_BARREL_SUBCLASS_OK"));
}

fn require_js_test_hooks() -> bool {
    std::env::var("DYNWINRT_REQUIRE_JS_TEST_HOOKS").as_deref() == Ok("1")
}

#[test]
fn generated_js_composable_class_executes_against_real_com_fixture() {
    use dynwinrt_codegen::types::FieldMeta;
    use std::process::Command;

    let runtime_dist = support::repo_root()
        .join("bindings")
        .join("js")
        .join("dist");
    let winrt_js = runtime_dist.join("winrt.js");
    if !winrt_js.is_file() {
        assert!(
            !require_js_test_hooks(),
            "DYNWINRT_REQUIRE_JS_TEST_HOOKS=1 requires built JS runtime at {}",
            winrt_js.display()
        );
        eprintln!(
            "Skipping generated JS composable runtime test: {} is not built",
            winrt_js.display()
        );
        return;
    }

    // Check if the built addon has test-hooks (TestComposablePanelFixture).
    let probe_hooks = Command::new("node")
        .args([
            "-e",
            &format!(
                "const rt = require({}); process.exit(typeof rt.TestComposablePanelFixture === 'function' ? 0 : 2);",
                serde_json::to_string(&winrt_js.to_string_lossy()).unwrap()
            ),
        ])
        .output()
        .expect("probe node addon");
    if !probe_hooks.status.success() {
        assert!(
            !require_js_test_hooks(),
            "DYNWINRT_REQUIRE_JS_TEST_HOOKS=1 requires bindings/js addon built with --features test-hooks"
        );
        eprintln!("Skipping generated JS composable runtime test: addon built without test-hooks");
        return;
    }

    let size_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Size".into(),
        fields: vec![
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let i32_array = TypeMeta::Array(Box::new(TypeMeta::I32));
    let panel_type = TypeMeta::RuntimeClass {
        namespace: "Tests".into(),
        name: "ComposablePanel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Tests".into(),
            name: "IPanel".into(),
            iid: "7a2b1c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into(),
        })),
    };
    let class = ClassMeta {
        name: "ComposablePanel".into(),
        namespace: "Tests".into(),
        full_name: "Tests.ComposablePanel".into(),
        is_agile: false,
        default_interface: Some(InterfaceMeta {
            name: "IPanel".into(),
            namespace: "Tests".into(),
            iid: "7a2b1c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into(),
            methods: vec![
                MethodMeta {
                    name: "get_Tag".into(),
                    raw_name: "get_Tag".into(),
                    vtable_index: 6,
                    is_property_getter: true,
                    return_type: Some(TypeMeta::String),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerMeasure".into(),
                    raw_name: "TriggerMeasure".into(),
                    vtable_index: 7,
                    params: vec![ParamMeta {
                        name: "availableSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerArrange".into(),
                    raw_name: "TriggerArrange".into(),
                    vtable_index: 8,
                    params: vec![ParamMeta {
                        name: "finalSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerApplyTemplate".into(),
                    raw_name: "TriggerApplyTemplate".into(),
                    vtable_index: 9,
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerGoToState".into(),
                    raw_name: "TriggerGoToState".into(),
                    vtable_index: 10,
                    params: vec![
                        ParamMeta {
                            name: "stateName".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "useTransitions".into(),
                            typ: TypeMeta::Bool,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerSlot15".into(),
                    raw_name: "TriggerSlot15".into(),
                    vtable_index: 11,
                    params: vec![
                        ParamMeta {
                            name: "code".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "text".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::String),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerTransformArray".into(),
                    raw_name: "TriggerTransformArray".into(),
                    vtable_index: 12,
                    params: vec![ParamMeta {
                        name: "values".into(),
                        typ: i32_array.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(i32_array.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TriggerEchoObject".into(),
                    raw_name: "TriggerEchoObject".into(),
                    vtable_index: 13,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(TypeMeta::Object),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IPanelFactory".into(),
            namespace: "Tests".into(),
            iid: "9c4d3e5f-6071-4c8d-ae9f-1a2b3c4d5e6f".into(),
            methods: vec![
                MethodMeta {
                    name: "CreateInstance".into(),
                    raw_name: "CreateInstance".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "CreateInstanceWithTag".into(),
                    raw_name: "CreateInstanceWithTag".into(),
                    vtable_index: 7,
                    params: vec![
                        ParamMeta {
                            name: "tag".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IPanelOverrides".into(),
            namespace: "Tests".into(),
            iid: "8b3c2d4e-5f60-4b7c-9d8e-0f1a2b3c4d5e".into(),
            methods: vec![
                MethodMeta {
                    name: "MeasureOverride".into(),
                    raw_name: "MeasureOverride".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "availableSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "ArrangeOverride".into(),
                    raw_name: "ArrangeOverride".into(),
                    vtable_index: 7,
                    params: vec![ParamMeta {
                        name: "finalSize".into(),
                        typ: size_struct.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(size_struct.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "OnApplyTemplate".into(),
                    raw_name: "OnApplyTemplate".into(),
                    vtable_index: 8,
                    ..Default::default()
                },
                MethodMeta {
                    name: "GoToElementStateCore".into(),
                    raw_name: "GoToElementStateCore".into(),
                    vtable_index: 9,
                    params: vec![
                        ParamMeta {
                            name: "stateName".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "useTransitions".into(),
                            typ: TypeMeta::Bool,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved10".into(),
                    raw_name: "Reserved10".into(),
                    vtable_index: 10,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved11".into(),
                    raw_name: "Reserved11".into(),
                    vtable_index: 11,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved12".into(),
                    raw_name: "Reserved12".into(),
                    vtable_index: 12,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved13".into(),
                    raw_name: "Reserved13".into(),
                    vtable_index: 13,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Reserved14".into(),
                    raw_name: "Reserved14".into(),
                    vtable_index: 14,
                    return_type: Some(TypeMeta::I32),
                    ..Default::default()
                },
                MethodMeta {
                    name: "FormatAtSlot15".into(),
                    raw_name: "FormatAtSlot15".into(),
                    vtable_index: 15,
                    params: vec![
                        ParamMeta {
                            name: "code".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "text".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::String),
                    ..Default::default()
                },
                MethodMeta {
                    name: "TransformArray".into(),
                    raw_name: "TransformArray".into(),
                    vtable_index: 16,
                    params: vec![ParamMeta {
                        name: "values".into(),
                        typ: i32_array.clone(),
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(i32_array.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "EchoObject".into(),
                    raw_name: "EchoObject".into(),
                    vtable_index: 17,
                    params: vec![ParamMeta {
                        name: "value".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(TypeMeta::Object),
                    ..Default::default()
                },
                MethodMeta {
                    name: "FillAndSplit".into(),
                    raw_name: "FillAndSplit".into(),
                    vtable_index: 18,
                    params: vec![
                        ParamMeta {
                            name: "outCount".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::Out,
                        },
                        ParamMeta {
                            name: "buffer".into(),
                            typ: i32_array,
                            direction: ParamDirection::OutFill,
                        },
                        ParamMeta {
                            name: "scale".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::ProtectedComposition,
            factory_interface: Some(TypeRef {
                namespace: "Tests".into(),
                name: "IPanelFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let tmp = support::TempDir::new("js-composable-live");
    let runtime_spec = winrt_js.to_string_lossy().replace('\\', "/");
    let runtime_pkg = tmp
        .path()
        .join("node_modules")
        .join("@microsoft")
        .join("dynwinrt");
    std::fs::create_dir_all(&runtime_pkg).unwrap();
    std::fs::write(
        runtime_pkg.join("package.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "name": "@microsoft/dynwinrt",
            "version": "0.0.0",
            "main": "./index.js",
            "types": "./index.d.ts",
            "exports": {
                ".": {
                    "require": "./index.js",
                    "types": "./index.d.ts"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        runtime_pkg.join("index.js"),
        format!(
            "module.exports = require({});\n",
            serde_json::to_string(&runtime_spec).unwrap()
        ),
    )
    .unwrap();
    std::fs::write(
        runtime_pkg.join("index.d.ts"),
        format!(
            "export * from {};\n",
            serde_json::to_string(&runtime_spec).unwrap()
        ),
    )
    .unwrap();

    let context = javascript::JavaScriptProjectionContext::default();
    let known = HashSet::from(["ComposablePanel".into(), "IPanelOverrides".into()]);

    let panel_projected = project::project_class(
        &context,
        &class,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let overrides_projected = project::project_interface(
        &context,
        &class.overridable_interfaces[0],
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );

    std::fs::write(
        tmp.path().join("lifetime.js"),
        javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("lifetime.d.ts"),
        javascript::lifetime::LIFETIME_MODULE_DTS,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("ComposablePanel.js"),
        render_js::render(&panel_projected),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("ComposablePanel.d.ts"),
        render_dts::render(&panel_projected),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("IPanelOverrides.js"),
        render_js::render(&overrides_projected),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("IPanelOverrides.d.ts"),
        render_dts::render(&overrides_projected),
    )
    .unwrap();

    // Verify generated ComposablePanel.d.ts + lifetime.d.ts compile strictly against
    // the REAL built bindings/js/dist/winrt.d.ts!
    if let Some(tsc) = support::resolve_tsc() {
        let mut opts = support::StrictTscOptions::default();
        opts.include = vec![
            "lifetime.d.ts",
            "ComposablePanel.d.ts",
            "IPanelOverrides.d.ts",
            "live-types.ts",
        ];
        let js_root = support::repo_root().join("bindings").join("js");
        if !support::configure_node_types(&mut opts, tmp.path(), &js_root) {
            opts.include.push("globals.d.ts");
        }
        std::fs::write(
            tmp.path().join("live-types.ts"),
            r#"import { ComposablePanel } from './ComposablePanel.js';
import { disposeComposition, getCompositionOwner } from './lifetime.js';

class LivePanel extends ComposablePanel {
  constructor(tag: string) {
    super(tag);
  }
  protected override measureOverride(availableSize: { width: number; height: number }): { width: number; height: number } {
    return super.measureOverride(availableSize);
  }
}

const panel = new LivePanel('live');
const owner = getCompositionOwner(panel);
owner?.disconnect();
disposeComposition(panel);
panel.dispose();

// @ts-expect-error Protected composable constructor cannot be called directly.
new ComposablePanel();
"#,
        )
        .unwrap();
        support::run_strict_tsc_with_options(&tsc, tmp.path(), &opts);
    }

    // Test BOTH import orders: standalone IPanelOverrides first (claiming global IID table
    // with its reordered signature) and ComposablePanel first!
    for (order_name, first_require) in [
        (
            "standalone-first",
            "require('./IPanelOverrides.js'); const { ComposablePanel } = require('./ComposablePanel.js');",
        ),
        (
            "subclass-first",
            "const { ComposablePanel } = require('./ComposablePanel.js'); require('./IPanelOverrides.js');",
        ),
    ] {
        let runner = tmp.path().join(format!("run-{order_name}.cjs"));
        std::fs::write(
            &runner,
            format!(
                r#"'use strict';
const assert = require('node:assert/strict');
const runtime = require({runtime_json});
runtime.roInitialize(1);
{first_require}
const {{ getCompositionOwner, releaseProjected }} = require('./lifetime.js');

const fixture = new runtime.TestComposablePanelFixture(true, true);
ComposablePanel.f_IPanelFactory = fn => {{
  const factory = fixture.factory();
  try {{ return fn(factory); }} finally {{ factory.release(); }}
}};

// 1. Direct ProtectedComposition construction must fail closed!
assert.throws(
    () => new ComposablePanel(),
    /cannot be constructed directly; subclass it to use its protected constructor/,
);

// 2. Multi-level JS subclassing with super(), overrides, un-overridden slot forwarding,
//    high-slot (15), array, object, and interleaved Out+OutFill+In super()!
class BasePanel extends ComposablePanel {{
    constructor(tag) {{
        super(tag);
    }}
    measureOverride(availableSize) {{
        const base = super.measureOverride(availableSize);
        return {{ width: base.width + 10, height: base.height + 20 }};
    }}
    goToElementStateCore(stateName, useTransitions) {{
        return stateName === 'Custom' || super.goToElementStateCore(stateName, useTransitions);
    }}
    formatAtSlot15(code, text) {{
        return `gen:${{super.formatAtSlot15(code, text)}}`;
    }}
    transformArray(values) {{
        return super.transformArray(values).map(x => x + 1);
    }}
}}

class DerivedPanel extends BasePanel {{
    measureOverride(availableSize) {{
        const mid = super.measureOverride(availableSize);
        return {{ width: mid.width * 2, height: mid.height * 2 }};
    }}
}}

const p = new DerivedPanel('js-gen');
assert.equal(p.tag, 'js-gen');
const probe = runtime.winrtCompositionTestProbeInterfaces(p._obj);
assert.equal(probe.hasAgileObject, false, 'DynamicOuter must block IAgileObject even when inner exposes it');
assert.equal(probe.hasMarshal, false, 'DynamicOuter must block IMarshal even when inner exposes it');
assert.equal(probe.hasWeakReferenceSource, true);
assert.equal(probe.foreignWeakResolveHresult, 0x8001010e | 0);

const measured = p.triggerMeasure({{ width: 80, height: 40 }});
assert.deepEqual(measured, {{ width: 100, height: 80 }});
assert.equal(fixture.baseMeasureCalls, 1);

const arranged = p.triggerArrange({{ width: 12, height: 34 }});
assert.deepEqual(arranged, {{ width: 13, height: 36 }});
assert.equal(fixture.baseArrangeCalls, 1);

p.triggerApplyTemplate();
assert.equal(fixture.baseApplyTemplateCalls, 1);

assert.equal(p.triggerGoToState('Custom', false), true);
assert.equal(p.triggerGoToState('Pressed', true), true);
assert.equal(p.triggerSlot15(9, 'ok'), 'gen:base:9:ok');
assert.deepEqual(Array.from(p.triggerTransformArray([2, 3])), [5, 7]);
assert.deepEqual(p.fillAndSplit(3, 10), {{ outCount: 3, buffer: [0, 10, 20], result: true }});

const owner = getCompositionOwner(p);
assert.ok(owner !== null);
assert.equal(owner.isClosed, false);
assert.equal(owner.isAlive, true);
p.dispose();
assert.equal(owner.isClosed, true);
assert.equal(fixture.innerDrops, 1);

// 3. Self-release inside generated override callback does not UAF!
let overrideResult;
class SelfReleasing extends ComposablePanel {{
    measureOverride(availableSize) {{
        releaseProjected(this);
        // Observe only the reverse result, not the forward trigger's input.
        const proto = runtime.DynWinRtStruct.prototype;
        const toValue = proto.toValue;
        proto.toValue = function () {{
            proto.toValue = toValue;
            overrideResult = toValue.call(this);
            return overrideResult;
        }};
        return {{ width: availableSize.width + 1, height: availableSize.height + 2 }};
    }}
}}
const sr = new SelfReleasing();
const srOut = sr.triggerMeasure({{ width: 5, height: 6 }});
assert.deepEqual(srOut, {{ width: 6, height: 8 }});
assert.throws(() => runtime.sameWinrtObject(overrideResult, null), /released/i);
assert.equal(fixture.innerDrops, 2);

// 4. Async override method rejected eagerly at construction!
class AsyncPanel extends ComposablePanel {{
    async onApplyTemplate() {{}}
}}
assert.throws(() => new AsyncPanel(), /async\/generator handlers are not supported/);

// 5. Synchronous override returning a Promise/thenable fails closed without unhandledRejection!
let unhandled = 0;
process.on('unhandledRejection', () => {{ unhandled += 1; }});
class PromisePanel extends ComposablePanel {{
    onApplyTemplate() {{
        return Promise.reject(new Error('override-async-boom'));
    }}
}}
const pp = new PromisePanel();
const ppOwner = getCompositionOwner(pp);
assert.throws(() => pp.triggerApplyTemplate(), (err) => err.hresult === (0x80004005 | 0));
assert.match(ppOwner.takeError() ?? '', /Promise\/thenable/);
pp.dispose();
assert.equal(fixture.innerDrops, 3);

// 6. Symbol.dispose cleans up deterministically and idempotently!
class SymbolDisposePanel extends ComposablePanel {{
    onApplyTemplate() {{}}
}}
const sd = new SymbolDisposePanel();
if (typeof Symbol.dispose === 'symbol') {{
    sd[Symbol.dispose]();
    sd[Symbol.dispose]();
}} else {{
    sd.dispose();
}}
assert.equal(fixture.innerDrops, 4);
setImmediate(() => {{
    assert.equal(unhandled, 0);
    console.log('GENERATED_JS_COMPOSABLE_OK:' + {order_json});
}});
"#,
                runtime_json = serde_json::to_string(&runtime_spec).unwrap(),
                first_require = first_require,
                order_json = serde_json::to_string(order_name).unwrap(),
            ),
        )
        .unwrap();

        let output = Command::new("node")
            .arg(&runner)
            .output()
            .expect("run node");
        assert!(
            output.status.success(),
            "Generated JS composable runtime test ({order_name}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains(&format!("GENERATED_JS_COMPOSABLE_OK:{order_name}"))
        );
    }
}

#[test]
fn js_composable_edge_cases_fail_closed_and_generic_outer_works() {
    use std::process::Command;

    let runtime_dist = support::repo_root()
        .join("bindings")
        .join("js")
        .join("dist");
    let winrt_js = runtime_dist.join("winrt.js");
    if !winrt_js.is_file() {
        assert!(
            !require_js_test_hooks(),
            "DYNWINRT_REQUIRE_JS_TEST_HOOKS=1 requires built JS runtime at {}",
            winrt_js.display()
        );
        return;
    }
    let probe_hooks = Command::new("node")
        .args([
            "-e",
            &format!(
                "const rt = require({}); process.exit(typeof rt.TestComposablePanelFixture === 'function' ? 0 : 2);",
                serde_json::to_string(&winrt_js.to_string_lossy()).unwrap()
            ),
        ])
        .output()
        .expect("probe node addon");
    if !probe_hooks.status.success() {
        assert!(
            !require_js_test_hooks(),
            "DYNWINRT_REQUIRE_JS_TEST_HOOKS=1 requires bindings/js addon built with --features test-hooks"
        );
        return;
    }

    let panel_type = TypeMeta::RuntimeClass {
        namespace: "Tests".into(),
        name: "EdgePanel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Tests".into(),
            name: "IPanel".into(),
            iid: "7a2b1c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into(),
        })),
    };
    let class = ClassMeta {
        name: "EdgePanel".into(),
        namespace: "Tests".into(),
        full_name: "Tests.EdgePanel".into(),
        is_agile: false,
        default_interface: Some(InterfaceMeta {
            name: "IPanel".into(),
            namespace: "Tests".into(),
            iid: "7a2b1c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into(),
            methods: vec![MethodMeta {
                name: "get_Tag".into(),
                raw_name: "get_Tag".into(),
                vtable_index: 6,
                is_property_getter: true,
                return_type: Some(TypeMeta::String),
                ..Default::default()
            }],
            ..Default::default()
        }),
        factory_interfaces: vec![
            InterfaceMeta {
                name: "IPanelFactory".into(),
                namespace: "Tests".into(),
                iid: "9c4d3e5f-6071-4c8d-ae9f-1a2b3c4d5e6f".into(),
                methods: vec![MethodMeta {
                    name: "CreateInstance".into(),
                    raw_name: "CreateInstance".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(panel_type.clone()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            InterfaceMeta {
                name: "INonComposableFactory".into(),
                namespace: "Tests".into(),
                iid: "11112222-3333-4444-5555-666677778888".into(),
                methods: vec![MethodMeta {
                    name: "CreateWithCount".into(),
                    raw_name: "CreateWithCount".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "count".into(),
                        typ: TypeMeta::I32,
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(panel_type),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        overridable_interfaces: vec![
            InterfaceMeta {
                name: "IPanelOverrides".into(),
                namespace: "Tests".into(),
                iid: "8b3c2d4e-5f60-4b7c-9d8e-0f1a2b3c4d5e".into(),
                methods: vec![MethodMeta {
                    name: "OnApplyTemplate".into(),
                    raw_name: "OnApplyTemplate".into(),
                    vtable_index: 6,
                    ..Default::default()
                }],
                ..Default::default()
            },
            InterfaceMeta {
                name: "IUnsupportedOverrides".into(),
                namespace: "Tests".into(),
                iid: String::new(), // invalid IID -> unsupported ABI
                methods: vec![MethodMeta {
                    name: "UnsupportedHook".into(),
                    raw_name: "UnsupportedHook".into(),
                    vtable_index: 6,
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        constructors: vec![
            ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Tests".into(),
                    name: "IPanelFactory".into(),
                    kind: TypeKind::Interface,
                }),
            },
            ConstructorMeta {
                kind: ConstructorKind::FactoryActivation,
                factory_interface: Some(TypeRef {
                    namespace: "Tests".into(),
                    name: "INonComposableFactory".into(),
                    kind: TypeKind::Interface,
                }),
            },
        ],
        ..Default::default()
    };

    let tmp = support::TempDir::new("js-composable-edges");
    let runtime_spec = winrt_js.to_string_lossy().replace('\\', "/");
    let runtime_pkg = tmp
        .path()
        .join("node_modules")
        .join("@microsoft")
        .join("dynwinrt");
    std::fs::create_dir_all(&runtime_pkg).unwrap();
    std::fs::write(
        runtime_pkg.join("package.json"),
        r#"{"name":"@microsoft/dynwinrt","version":"0.0.0","main":"./index.js"}"#,
    )
    .unwrap();
    std::fs::write(
        runtime_pkg.join("index.js"),
        format!(
            "module.exports = require({});\n",
            serde_json::to_string(&runtime_spec).unwrap()
        ),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("lifetime.js"),
        javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["EdgePanel".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    std::fs::write(
        tmp.path().join("EdgePanel.js"),
        render_js::render(&projected),
    )
    .unwrap();

    let runner = tmp.path().join("run-edges.cjs");
    std::fs::write(
        &runner,
        r#"'use strict';
const assert = require('node:assert/strict');
const runtime = require('@microsoft/dynwinrt');
runtime.roInitialize(1);
const { EdgePanel } = require('./EdgePanel.js');
const { getCompositionOwner } = require('./lifetime.js');

const fixture = new runtime.TestComposablePanelFixture(true, false);
EdgePanel.f_IPanelFactory = fn => {
  const factory = fixture.factory();
  try { return fn(factory); } finally { factory.release(); }
};

// 1. Direct invocation of protected constructor on mixed class fails closed.
assert.throws(() => new EdgePanel(), /cannot be constructed directly with this protected constructor/);

// 2. Override-free subclass uses GenericOuter (owner === null) and cleans up cleanly on dispose().
class PlainSub extends EdgePanel {
    constructor() { super(); }
}
const plain = new PlainSub();
assert.equal(plain.tag, 'default');
assert.equal(getCompositionOwner(plain), null);
plain.dispose();
assert.equal(fixture.innerDrops, 1);

// 3. Overriding an unsupported [Overridable] interface method fails closed.
class UnsupportedSub extends EdgePanel {
    constructor() { super(); }
    unsupportedHook() {}
}
assert.throws(() => new UnsupportedSub(), /EdgePanel native override ABI is unsupported: unsupportedHook/);

// 4. Overriding a native method while invoking a non-composable FactoryActivation constructor fails closed.
class NonComposableSub extends EdgePanel {
    constructor() { super(42); }
    onApplyTemplate() {}
}
assert.throws(() => new NonComposableSub(), /EdgePanel native overrides require composable construction: onApplyTemplate/);

// 5. Prototype getter or generator for override name fails closed without invoking getter.
let getterInvoked = false;
class GetterSub extends EdgePanel {
    constructor() { super(); }
    get onApplyTemplate() { getterInvoked = true; return () => {}; }
}
assert.throws(() => new GetterSub(), /must be a synchronous method, not an accessor/);
assert.equal(getterInvoked, false);

class GeneratorSub extends EdgePanel {
    constructor() { super(); }
    *onApplyTemplate() { yield 1; }
}
assert.throws(() => new GeneratorSub(), /async\/generator handlers are not supported/);

console.log('JS_COMPOSABLE_EDGES_OK');
"#,
    )
    .unwrap();
    let output = Command::new("node")
        .arg(&runner)
        .output()
        .expect("run node");
    assert!(
        output.status.success(),
        "JS composable edge cases failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("JS_COMPOSABLE_EDGES_OK"));
}

#[test]
fn non_composable_uri_and_lifetime_dts_compile_against_legacy_runtime_without_composition_exports()
{
    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    assert!(
        !javascript::lifetime::LIFETIME_MODULE_DTS.contains("DynWinRtCompositionOwner"),
        "lifetime.d.ts must not import DynWinRtCompositionOwner from @microsoft/dynwinrt"
    );

    let uri = ClassMeta {
        name: "Uri".into(),
        namespace: "Windows.Foundation".into(),
        full_name: "Windows.Foundation.Uri".into(),
        default_interface: Some(InterfaceMeta {
            name: "IUriRuntimeClass".into(),
            namespace: "Windows.Foundation".into(),
            iid: "9e365e57-48b2-4160-956f-c7385120bbfc".into(),
            methods: vec![MethodMeta {
                name: "get_Host".into(),
                raw_name: "get_Host".into(),
                vtable_index: 6,
                is_property_getter: true,
                return_type: Some(TypeMeta::String),
                ..Default::default()
            }],
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IUriRuntimeClassFactory".into(),
            namespace: "Windows.Foundation".into(),
            iid: "44a9796f-723e-4fdf-a218-033e75b0c084".into(),
            methods: vec![MethodMeta {
                name: "CreateUri".into(),
                raw_name: "CreateUri".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "uri".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::RuntimeClass {
                    namespace: "Windows.Foundation".into(),
                    name: "Uri".into(),
                    default_interface: Some(Box::new(TypeMeta::Interface {
                        namespace: "Windows.Foundation".into(),
                        name: "IUriRuntimeClass".into(),
                        iid: "9e365e57-48b2-4160-956f-c7385120bbfc".into(),
                    })),
                }),
                ..Default::default()
            }],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::FactoryActivation,
            factory_interface: Some(TypeRef {
                namespace: "Windows.Foundation".into(),
                name: "IUriRuntimeClassFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let tmp = support::TempDir::new("legacy-runtime-uri-tsc");
    support::write_node_globals_stub(tmp.path());
    let package = tmp
        .path()
        .join("node_modules")
        .join("@microsoft")
        .join("dynwinrt");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"@microsoft/dynwinrt","version":"0.0.0","types":"./index.d.ts","exports":{".":{"types":"./index.d.ts"}}}"#,
    )
    .unwrap();
    // Deliberately omit DynWinRtCompositionOwner / invokeComposed / castBase / bindSlot.
    std::fs::write(
        package.join("index.d.ts"),
        r#"export declare class WinGuid {
  private constructor();
  static parse(guidStr: string): WinGuid;
}
export declare class DynWinRtValue {
  private constructor();
  release(): void;
}
export interface WinRtObject {
  readonly _obj: DynWinRtValue;
}
export type DynWinRtObject = WinRtObject;
"#,
    )
    .unwrap();

    let uri_dts = render_dts::render(&project::project_class(
        &Default::default(),
        &uri,
        &HashSet::from(["Uri".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    std::fs::write(
        tmp.path().join("lifetime.d.ts"),
        javascript::lifetime::LIFETIME_MODULE_DTS,
    )
    .unwrap();
    std::fs::write(tmp.path().join("Uri.d.ts"), &uri_dts).unwrap();
    std::fs::write(
        tmp.path().join("consumer.ts"),
        r#"import { Uri } from './Uri.js';
import { createProjectedLifetimeScope, releaseProjected } from './lifetime.js';

const scope = createProjectedLifetimeScope();
const u = new Uri('https://example.com');
const host: string = u.host;
releaseProjected(u);
scope.dispose();
void host;
"#,
    )
    .unwrap();

    support::run_strict_tsc(&tsc, tmp.path());
}

#[test]
fn mixed_public_and_protected_composable_constructors_preserve_both_in_dts_and_enforce_runtime() {
    use std::process::Command;

    let widget_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "MixedPanel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IMixedPanel".into(),
            iid: "11111111-1111-1111-1111-111111111101".into(),
        })),
    };
    let class = ClassMeta {
        name: "MixedPanel".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.MixedPanel".into(),
        default_interface: Some(InterfaceMeta {
            name: "IMixedPanel".into(),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111101".into(),
            ..Default::default()
        }),
        factory_interfaces: vec![
            InterfaceMeta {
                name: "IMixedPanelFactory".into(),
                namespace: "Contoso".into(),
                iid: "11111111-1111-1111-1111-111111111102".into(),
                methods: vec![MethodMeta {
                    name: "CreateInstance".into(),
                    raw_name: "CreateInstance".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(widget_type.clone()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            InterfaceMeta {
                name: "IMixedPanelProtectedFactory".into(),
                namespace: "Contoso".into(),
                iid: "11111111-1111-1111-1111-111111111103".into(),
                methods: vec![MethodMeta {
                    name: "CreateWithName".into(),
                    raw_name: "CreateWithName".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "name".into(),
                            typ: TypeMeta::String,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(widget_type),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        constructors: vec![
            ConstructorMeta {
                kind: ConstructorKind::PublicComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Contoso".into(),
                    name: "IMixedPanelFactory".into(),
                    kind: TypeKind::Interface,
                }),
            },
            ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Contoso".into(),
                    name: "IMixedPanelProtectedFactory".into(),
                    kind: TypeKind::Interface,
                }),
            },
        ],
        ..Default::default()
    };

    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["MixedPanel".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);

    assert!(
        dts.contains("constructor();") && dts.contains("constructor(name: string);"),
        "Mixed public+protected composable class must keep both overloads in .d.ts:\n{dts}"
    );
    assert!(
        dts.contains(
            "Protected composable constructor: direct instantiation throws TypeError at runtime"
        ),
        "Protected overload must be clearly documented in .d.ts:\n{dts}"
    );

    if let Some(tsc) = support::resolve_tsc() {
        let tmp = support::TempDir::new("mixed-ctor-tsc");
        support::write_winrt_runtime_stub(tmp.path());
        std::fs::write(
            tmp.path().join("lifetime.d.ts"),
            javascript::lifetime::LIFETIME_MODULE_DTS,
        )
        .unwrap();
        std::fs::write(tmp.path().join("MixedPanel.d.ts"), &dts).unwrap();
        std::fs::write(
            tmp.path().join("consumer.ts"),
            r#"import { MixedPanel } from './MixedPanel.js';

const pub = new MixedPanel();
pub.dispose();

class NamedSub extends MixedPanel {
  constructor(name: string) {
    super(name);
  }
}
const sub = new NamedSub('hero');
sub.dispose();

class BadSub extends MixedPanel {
  constructor() {
    // @ts-expect-error Protected overload expects string, not number.
    super(42);
  }
}
void BadSub;
"#,
        )
        .unwrap();
        support::run_strict_tsc(&tsc, tmp.path());
    }

    // Also verify runtime dispatch: new MixedPanel() works, new MixedPanel('x') throws TypeError,
    // and subclass super('x') invokes invokeComposed!
    let tmp_rt = support::TempDir::new("mixed-ctor-rt");
    std::fs::write(
        tmp_rt.path().join("lifetime.js"),
        javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    std::fs::write(tmp_rt.path().join("MixedPanel.js"), &js).unwrap();
    let probe = tmp_rt.path().join("probe.cjs");
    std::fs::write(
        &probe,
        r#"'use strict';
const assert = require('node:assert/strict');
const Module = require('node:module');
let publicCalls = 0;
let composedCalls = [];
class FakeVal {
    constructor(tag) { this.tag = tag; this.released = false; }
    cast() { return new FakeVal(this.tag + ':cast'); }
    release() { this.released = true; }
    static activationFactory() { return new FakeVal('af'); }
    static hstring(s) { return new FakeVal('hs:' + s); }
    static nullValue() { return new FakeVal('null'); }
}
const fakeRuntime = {
    WinGuid: { parse: (s) => s },
    DynWinRtValue: FakeVal,
    DynWinRtType: {
        object: () => 'obj',
        hstring: () => 'hstr',
        interface: (id) => id,
        runtimeClass: (n, d) => ({ n, d }),
        registerInterface: (name) => ({
            addMethod() { return this; },
            method() {
                return {
                    invokeAll() { publicCalls++; return [new FakeVal('inner'), new FakeVal(name + ':pub')]; },
                    invokeComposed(_f, args) { composedCalls.push([name, args.map(a => a.tag)]); return { value: new FakeVal(name + ':comp'), owner: null }; },
                };
            },
        }),
    },
    DynWinRtMethodSig: class { addIn() { return this; } addOut() { return this; } },
    DynWinRtInterfacePlan: { create() { return {}; } },
};
const origLoad = Module._load;
Module._load = function (req, parent, isMain) {
    if (req === '@microsoft/dynwinrt') return fakeRuntime;
    return origLoad.apply(this, arguments);
};
const { MixedPanel } = require('./MixedPanel.js');
const p = new MixedPanel();
assert.equal(publicCalls, 1);
assert.equal(p._obj.tag, 'IMixedPanelFactory:pub:cast');

assert.throws(() => new MixedPanel('secret'), /cannot be constructed directly with this protected constructor/);

class Sub extends MixedPanel {
    constructor(name) { super(name); }
}
const s = new Sub('secret');
assert.deepEqual(composedCalls, [['IMixedPanelProtectedFactory', ['hs:secret']]]);
assert.equal(s._obj.tag, 'IMixedPanelProtectedFactory:comp:cast');
console.log('MIXED_CTOR_OK');
"#,
    )
    .unwrap();
    let out = Command::new("node").arg(&probe).output().expect("run node");
    assert!(
        out.status.success(),
        "Mixed ctor runtime probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("MIXED_CTOR_OK"));
}

#[test]
fn cross_iid_overridable_method_name_collision_fails_closed_while_preserving_unambiguous_slots() {
    use dynwinrt_codegen::types::FieldMeta;
    use std::process::Command;

    let size_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Size".into(),
        fields: vec![
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let panel_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "DualOverridePanel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IDualOverridePanel".into(),
            iid: "22222222-1111-1111-1111-111111111101".into(),
        })),
    };
    let class = ClassMeta {
        name: "DualOverridePanel".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.DualOverridePanel".into(),
        default_interface: Some(InterfaceMeta {
            name: "IDualOverridePanel".into(),
            namespace: "Contoso".into(),
            iid: "22222222-1111-1111-1111-111111111101".into(),
            methods: vec![MethodMeta {
                name: "ExistingAction".into(),
                raw_name: "ExistingAction".into(),
                vtable_index: 6,
                ..Default::default()
            }],
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IDualOverridePanelFactory".into(),
            namespace: "Contoso".into(),
            iid: "22222222-1111-1111-1111-111111111102".into(),
            methods: vec![MethodMeta {
                name: "CreateInstance".into(),
                raw_name: "CreateInstance".into(),
                vtable_index: 6,
                params: vec![
                    ParamMeta {
                        name: "baseInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "innerInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::Out,
                    },
                ],
                return_type: Some(panel_type),
                ..Default::default()
            }],
            ..Default::default()
        }],
        overridable_interfaces: vec![
            InterfaceMeta {
                name: "IOverridesV1".into(),
                namespace: "Contoso".into(),
                iid: "22222222-1111-1111-1111-111111111103".into(),
                methods: vec![
                    MethodMeta {
                        name: "MeasureOverride".into(),
                        raw_name: "MeasureOverride".into(),
                        vtable_index: 6,
                        params: vec![ParamMeta {
                            name: "availableSize".into(),
                            typ: size_struct.clone(),
                            direction: ParamDirection::In,
                        }],
                        return_type: Some(size_struct),
                        ..Default::default()
                    },
                    MethodMeta {
                        name: "OnApplyTemplate".into(),
                        raw_name: "OnApplyTemplate".into(),
                        vtable_index: 7,
                        ..Default::default()
                    },
                    MethodMeta {
                        name: "ExistingAction".into(),
                        raw_name: "ExistingAction".into(),
                        vtable_index: 8,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            InterfaceMeta {
                name: "IOverridesV2".into(),
                namespace: "Contoso".into(),
                iid: "22222222-1111-1111-1111-111111111104".into(),
                methods: vec![
                    MethodMeta {
                        name: "MeasureOverride".into(),
                        raw_name: "MeasureOverride".into(),
                        vtable_index: 6,
                        params: vec![ParamMeta {
                            name: "limit".into(),
                            typ: TypeMeta::I32,
                            direction: ParamDirection::In,
                        }],
                        return_type: Some(TypeMeta::I32),
                        ..Default::default()
                    },
                    MethodMeta {
                        name: "OnLoaded".into(),
                        raw_name: "OnLoaded".into(),
                        vtable_index: 7,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        ],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::ProtectedComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IDualOverridePanelFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["DualOverridePanel".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);

    assert!(
        !dts.contains("measureOverride"),
        "Colliding cross-IID override must not emit an ambiguous super method in .d.ts:\n{dts}"
    );
    assert!(
        dts.contains("protected onApplyTemplate(): void;")
            && dts.contains("protected onLoaded(): void;"),
        "Unambiguous slots on both overridable interfaces must remain projected:\n{dts}"
    );
    assert!(
        js.contains("conflict: 'ambiguous'") && js.contains("conflict: 'member'"),
        "Colliding slots must distinguish cross-IID ambiguity from class-member collisions:\n{js}"
    );

    let tmp = support::TempDir::new("cross-iid-collision");
    std::fs::write(
        tmp.path().join("lifetime.js"),
        javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    std::fs::write(tmp.path().join("DualOverridePanel.js"), &js).unwrap();
    let probe = tmp.path().join("probe.cjs");
    std::fs::write(
        &probe,
        r#"'use strict';
const assert = require('node:assert/strict');
const Module = require('node:module');
const receivedSpecs = [];
class FakeVal {
    constructor(tag) { this.tag = tag; }
    cast() { return new FakeVal(this.tag + ':cast'); }
    release() {}
    static activationFactory() { return new FakeVal('af'); }
}
const fakeRuntime = {
    WinGuid: { parse: (s) => s },
    DynWinRtValue: FakeVal,
    DynWinRtStruct: {},
    DynWinRtType: {
        object: () => 'obj',
        i32: () => 'i32',
        f32: () => 'f32',
        structType: (n, f) => ({ n, f }),
        interface: (id) => id,
        runtimeClass: (n, d) => ({ n, d }),
        registerInterface: () => ({
            addMethod() { return this; },
            method() {
                return {
                    invokeComposed(_f, _args, _oi, _ii, _inst, _ag, specs) {
                        receivedSpecs.push(specs);
                        return { value: new FakeVal('comp'), owner: null };
                    },
                };
            },
        }),
    },
    DynWinRtMethodSig: class { addIn() { return this; } addOut() { return this; } bindSlot(s) { return { slot: s }; } },
    DynWinRtInterfacePlan: {
        create(name, iid, methods) {
            return { name, iid, slots: methods.map(m => m.vtableIndex) };
        },
    },
};
const origLoad = Module._load;
Module._load = function (req, parent, isMain) {
    if (req === '@microsoft/dynwinrt') return fakeRuntime;
    return origLoad.apply(this, arguments);
};
const { DualOverridePanel } = require('./DualOverridePanel.js');

// 1. Overriding the colliding cross-IID method name fails closed!
class AmbiguousSub extends DualOverridePanel {
    constructor() { super(); }
    measureOverride(x) { return x; }
}
assert.throws(
    () => new AmbiguousSub(),
    /DualOverridePanel native override is ambiguous across multiple overridable interfaces: measureOverride/,
);

// 2. Overriding a slot colliding with an existing class member gives the distinct class-member diagnostic!
class MemberCollisionSub extends DualOverridePanel {
    constructor() { super(); }
    existingAction() {}
}
assert.throws(
    () => new MemberCollisionSub(),
    /DualOverridePanel native override conflicts with an existing class member: existingAction/,
);

// 3. Overriding the unambiguous methods on both IIDs succeeds with complete contiguous plans
//    and binds ONLY slot 7 on each IID (slots 6 and 8 stay un-overridden and forward cleanly)!
class CleanSub extends DualOverridePanel {
    constructor() { super(); }
    onApplyTemplate() {}
    onLoaded() {}
}
new CleanSub();
assert.equal(receivedSpecs.length, 1);
assert.deepEqual(
    receivedSpecs[0].map(s => ({ name: s.plan.name, planSlots: s.plan.slots, overridden: s.overriddenSlots })),
    [
        { name: 'Contoso.IOverridesV1', planSlots: [6, 7, 8], overridden: [7] },
        { name: 'Contoso.IOverridesV2', planSlots: [6, 7], overridden: [7] },
    ],
);
console.log('CROSS_IID_COLLISION_OK');
"#,
    )
    .unwrap();
    let out = Command::new("node").arg(&probe).output().expect("run node");
    assert!(
        out.status.success(),
        "Cross-IID collision probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("CROSS_IID_COLLISION_OK"));
}

#[test]
fn super_base_method_releases_temporary_arguments_deterministically_on_partial_conversion_failure()
{
    use dynwinrt_codegen::types::FieldMeta;
    use std::process::Command;

    let point_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Point".into(),
        fields: vec![
            FieldMeta {
                name: "X".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Y".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let rect_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Rect".into(),
        fields: vec![
            FieldMeta {
                name: "X".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Y".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };
    let panel_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "HitPanel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IHitPanel".into(),
            iid: "33333333-1111-1111-1111-111111111101".into(),
        })),
    };
    let class = ClassMeta {
        name: "HitPanel".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.HitPanel".into(),
        default_interface: Some(InterfaceMeta {
            name: "IHitPanel".into(),
            namespace: "Contoso".into(),
            iid: "33333333-1111-1111-1111-111111111101".into(),
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IHitPanelFactory".into(),
            namespace: "Contoso".into(),
            iid: "33333333-1111-1111-1111-111111111102".into(),
            methods: vec![MethodMeta {
                name: "CreateInstance".into(),
                raw_name: "CreateInstance".into(),
                vtable_index: 6,
                params: vec![
                    ParamMeta {
                        name: "baseInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "innerInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::Out,
                    },
                ],
                return_type: Some(panel_type),
                ..Default::default()
            }],
            ..Default::default()
        }],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IHitPanelOverrides".into(),
            namespace: "Contoso".into(),
            iid: "33333333-1111-1111-1111-111111111103".into(),
            methods: vec![
                MethodMeta {
                    name: "HitTest".into(),
                    raw_name: "HitTest".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "point".into(),
                            typ: point_struct.clone(),
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "boundingRect".into(),
                            typ: rect_struct,
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
                MethodMeta {
                    name: "HitTestPoints".into(),
                    raw_name: "HitTestPoints".into(),
                    vtable_index: 7,
                    params: vec![
                        ParamMeta {
                            name: "points".into(),
                            typ: TypeMeta::Array(Box::new(point_struct)),
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "objects".into(),
                            typ: TypeMeta::Array(Box::new(TypeMeta::Object)),
                            direction: ParamDirection::In,
                        },
                    ],
                    return_type: Some(TypeMeta::Bool),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::ProtectedComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IHitPanelFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["HitPanel".into()]),
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);

    let tmp = support::TempDir::new("super-partial-arg-release");
    std::fs::write(
        tmp.path().join("lifetime.js"),
        javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    std::fs::write(tmp.path().join("HitPanel.js"), &js).unwrap();
    let probe = tmp.path().join("probe.cjs");
    std::fs::write(
        &probe,
        r#"'use strict';
const assert = require('node:assert/strict');
const Module = require('node:module');

let structValuesCreated = 0;
let structValuesReleased = 0;
let arrayValuesCreated = 0;
let arrayValuesReleased = 0;
let structsCreated = 0;
let structsReleased = 0;
let baseCasts = 0;
let baseReleases = 0;

class FakeVal {
    constructor(tag, track = false) {
        this.tag = tag;
        this.track = track;
        this.released = false;
        if (track === 'struct') structValuesCreated++;
        if (track === 'array') arrayValuesCreated++;
    }
    cast() { return new FakeVal(this.tag + ':cast'); }
    castBase() { baseCasts++; return new FakeVal('base'); }
    toBool() { return true; }
    release() {
        if (this.released) return;
        this.released = true;
        if (this.track === 'struct') structValuesReleased++;
        if (this.track === 'array') arrayValuesReleased++;
        if (this.tag === 'base') baseReleases++;
    }
    static activationFactory() { return new FakeVal('af'); }
    static nullValue() { return new FakeVal('null'); }
}

class FakeStruct {
    constructor() { structsCreated++; this.released = false; }
    setF32() {}
    toValue() { return new FakeVal('structVal', 'struct'); }
    release() { if (!this.released) { this.released = true; structsReleased++; } }
    static create() { return new FakeStruct(); }
}

class FakeArray {
    static fromObjectValues() {
        return { toValue() { return new FakeVal('arrVal', 'array'); } };
    }
}

const fakeRuntime = {
    WinGuid: { parse: (s) => s },
    DynWinRtValue: FakeVal,
    DynWinRtStruct: FakeStruct,
    DynWinRtArray: FakeArray,
    DynWinRtType: {
        object: () => 'obj',
        f32: () => 'f32',
        boolType: () => 'bool',
        structType: () => 'struct',
        arrayType: (el) => ['arr', el],
        interface: (id) => id,
        runtimeClass: (n, d) => ({ n, d }),
        registerInterface: () => ({
            addMethod() { return this; },
            method() {
                return {
                    invokeComposed() { return { value: new FakeVal('comp'), owner: null }; },
                };
            },
        }),
    },
    DynWinRtMethodSig: class {
        addIn() { return this; }
        addOut() { return this; }
        bindSlot() { return { invokeAll() { return [new FakeVal('bool')]; } }; }
    },
    DynWinRtInterfacePlan: { create() { return {}; } },
};
const origLoad = Module._load;
Module._load = function (req, parent, isMain) {
    if (req === '@microsoft/dynwinrt') return fakeRuntime;
    return origLoad.apply(this, arguments);
};
const { HitPanel } = require('./HitPanel.js');

class Sub extends HitPanel {
    constructor() { super(); }
    testHit(p, r) { return super.hitTest(p, r); }
    testHitPoints(pts, objs) { return super.hitTestPoints(pts, objs); }
}
const s = new Sub();

// 1. Partial arg conversion failure: Point converts (creates 1 owned DynWinRtValue),
//    then Rect throws TypeError -> Point's temporary DynWinRtValue + struct + base MUST all release!
assert.throws(() => s.testHit({ x: 1, y: 2 }, { x: 0 }), /missing data field/);
assert.equal(structValuesCreated, 1, 'Point should have allocated 1 temporary DynWinRtValue');
assert.equal(structValuesReleased, 1, 'Point temporary DynWinRtValue must be released deterministically on arg #2 throw');
assert.equal(structsCreated, structsReleased, 'Every created DynWinRtStruct must be released');
assert.equal(baseCasts, 1);
assert.equal(baseReleases, 1);

// 2. Success path: both Point and Rect temporaries + base are released deterministically.
assert.equal(s.testHit({ x: 1, y: 2 }, { x: 0, y: 0, width: 10, height: 20 }), true);
assert.equal(structValuesCreated, 3);
assert.equal(structValuesReleased, 3);
assert.equal(structsCreated, structsReleased);
assert.equal(baseCasts, 2);
assert.equal(baseReleases, 2);

// 3. Partial array-element conversion failure (Point[] where element #2 throws):
//    element #1's already-created DynWinRtValue MUST be released deterministically (1/1)!
assert.throws(() => s.testHitPoints([{ x: 1, y: 2 }, { x: 3 }], []), /missing data field/);
assert.equal(structValuesCreated, 4, 'Element #1 should have allocated 1 temporary DynWinRtValue');
assert.equal(structValuesReleased, 4, 'Element #1 temporary DynWinRtValue must be released on element #2 throw');
assert.equal(structsCreated, structsReleased);
assert.equal(baseCasts, 3);
assert.equal(baseReleases, 3);

// 4. Array conversion success: element temps + outer arrays are released, while borrowed Object handles are NOT!
const borrowedObj = new FakeVal('borrowed');
assert.equal(s.testHitPoints([{ x: 1, y: 2 }, { x: 3, y: 4 }], [borrowedObj, null]), true);
assert.equal(structValuesCreated, 6);
assert.equal(structValuesReleased, 6);
assert.equal(arrayValuesCreated, 2);
assert.equal(arrayValuesReleased, 2);
assert.equal(borrowedObj.released, false, 'Borrowed reference elements must never be released');
assert.equal(baseCasts, 4);
assert.equal(baseReleases, 4);
console.log('SUPER_TEMP_RELEASE_OK');
"#,
    )
    .unwrap();
    let out = Command::new("node").arg(&probe).output().expect("run node");
    assert!(
        out.status.success(),
        "Super temporary argument release probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("SUPER_TEMP_RELEASE_OK"));
}

#[test]
fn closable_composable_symbol_dispose_closes_disconnects_and_releases_deterministically() {
    use std::process::Command;

    let panel_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "ClosablePanel".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IClosablePanel".into(),
            iid: "44444444-1111-1111-1111-111111111101".into(),
        })),
    };
    let class = ClassMeta {
        name: "ClosablePanel".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.ClosablePanel".into(),
        default_interface: Some(InterfaceMeta {
            name: "IClosablePanel".into(),
            namespace: "Contoso".into(),
            iid: "44444444-1111-1111-1111-111111111101".into(),
            ..Default::default()
        }),
        required_interfaces: vec![InterfaceMeta {
            name: "IClosable".into(),
            namespace: "Windows.Foundation".into(),
            iid: "30d5a829-7fa4-4026-83bb-d75bae4ea99e".into(),
            methods: vec![MethodMeta {
                name: "Close".into(),
                raw_name: "Close".into(),
                vtable_index: 6,
                ..Default::default()
            }],
            ..Default::default()
        }],
        factory_interfaces: vec![InterfaceMeta {
            name: "IClosablePanelFactory".into(),
            namespace: "Contoso".into(),
            iid: "44444444-1111-1111-1111-111111111102".into(),
            methods: vec![MethodMeta {
                name: "CreateInstance".into(),
                raw_name: "CreateInstance".into(),
                vtable_index: 6,
                params: vec![
                    ParamMeta {
                        name: "baseInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "innerInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::Out,
                    },
                ],
                return_type: Some(panel_type),
                ..Default::default()
            }],
            ..Default::default()
        }],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IClosablePanelOverrides".into(),
            namespace: "Contoso".into(),
            iid: "44444444-1111-1111-1111-111111111103".into(),
            methods: vec![MethodMeta {
                name: "OnApplyTemplate".into(),
                raw_name: "OnApplyTemplate".into(),
                vtable_index: 6,
                ..Default::default()
            }],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::ProtectedComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IClosablePanelFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["ClosablePanel".into(), "IClosable".into()]),
        &HashSet::new(),
        &HashSet::from(["30d5a829-7fa4-4026-83bb-d75bae4ea99e".into()]),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);

    let tmp = support::TempDir::new("closable-composable-dispose");
    std::fs::write(
        tmp.path().join("lifetime.js"),
        javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    std::fs::write(tmp.path().join("ClosablePanel.js"), &js).unwrap();
    std::fs::write(
        tmp.path().join("IClosable.js"),
        r#"'use strict';
exports.IID_IClosable = '30d5a829-7fa4-4026-83bb-d75bae4ea99e';
exports.IClosable = class IClosable {
    static from(v) { return { _obj: v, close() { v.closeAction(); } }; }
};
"#,
    )
    .unwrap();
    let probe = tmp.path().join("probe.cjs");
    std::fs::write(
        &probe,
        r#"'use strict';
const assert = require('node:assert/strict');
const Module = require('node:module');

let closeCalls = 0;
let closeShouldThrow = false;
let ownerDisposes = 0;
let objReleases = 0;

class FakeVal {
    constructor(tag, isPrimary = false) {
        this.tag = tag;
        this.isPrimary = isPrimary;
        this.released = false;
    }
    cast() { return new FakeVal(this.tag + ':cast', this.tag === 'comp'); }
    isNull() { return this.released; }
    closeAction() {
        closeCalls++;
        if (closeShouldThrow) throw new Error('close-boom');
    }
    release() {
        if (this.released) return;
        this.released = true;
        if (this.isPrimary) objReleases++;
    }
    static activationFactory() { return new FakeVal('af'); }
}

const fakeRuntime = {
    WinGuid: { parse: (s) => s },
    DynWinRtValue: FakeVal,
    DynWinRtType: {
        object: () => 'obj',
        interface: (id) => id,
        runtimeClass: (n, d) => ({ n, d }),
        registerInterface: () => ({
            addMethod() { return this; },
            method() {
                return {
                    invoke(target) { target.closeAction(); },
                    invokeComposed() {
                        return {
                            value: new FakeVal('comp'),
                            owner: { dispose() { ownerDisposes++; } },
                        };
                    },
                };
            },
        }),
    },
    DynWinRtMethodSig: class { addIn() { return this; } addOut() { return this; } bindSlot() { return {}; } },
    DynWinRtInterfacePlan: { create() { return {}; } },
};
const origLoad = Module._load;
Module._load = function (req, parent, isMain) {
    if (req === '@microsoft/dynwinrt') return fakeRuntime;
    return origLoad.apply(this, arguments);
};
const { ClosablePanel } = require('./ClosablePanel.js');
const { createProjectedLifetimeScope } = require('./lifetime.js');

class MyClosablePanel extends ClosablePanel {
    constructor() { super(); }
    onApplyTemplate() {}
}

// 1. Normal [Symbol.dispose](): Close=1, disconnect=1, release=1, idempotent on second call.
const scope = createProjectedLifetimeScope();
const p1 = new MyClosablePanel();
p1[Symbol.dispose]();
assert.equal(closeCalls, 1);
assert.equal(ownerDisposes, 1);
assert.equal(objReleases, 1);
p1[Symbol.dispose]();
assert.equal(closeCalls, 1, 'second [Symbol.dispose]() must be idempotent');
assert.equal(ownerDisposes, 1);
assert.equal(objReleases, 1);
scope.dispose();

// 2. Throwing close() inside [Symbol.dispose](): error propagates AND disconnect=1, release=1 still run!
closeCalls = 0; ownerDisposes = 0; objReleases = 0; closeShouldThrow = true;
const p2 = new MyClosablePanel();
assert.throws(() => p2[Symbol.dispose](), /close-boom/);
assert.equal(closeCalls, 1);
assert.equal(ownerDisposes, 1);
assert.equal(objReleases, 1);

// 3. Throwing `close` getter on subclass still disconnects overrides + releases `_obj`!
let getterCalls = 0;
ownerDisposes = 0; objReleases = 0;
class ThrowingGetterPanel extends ClosablePanel {
    constructor() { super(); }
    onApplyTemplate() {}
    get close() {
        getterCalls++;
        throw new Error('close-getter-boom');
    }
}
const p3 = new ThrowingGetterPanel();
assert.throws(() => p3[Symbol.dispose](), /close-getter-boom/);
assert.equal(getterCalls, 1);
assert.equal(ownerDisposes, 1);
assert.equal(objReleases, 1);
// Second call is idempotent and does not re-enter the throwing getter.
p3[Symbol.dispose]();
assert.equal(getterCalls, 1);

// 4. `throw undefined` from close() is preserved (not swallowed) while still disconnecting + releasing!
ownerDisposes = 0; objReleases = 0;
class ThrowUndefinedPanel extends ClosablePanel {
    constructor() { super(); }
    onApplyTemplate() {}
    close() { throw undefined; }
}
const p4 = new ThrowUndefinedPanel();
let threw = false;
let thrown = Symbol('sentinel');
try {
    p4[Symbol.dispose]();
} catch (err) {
    threw = true;
    thrown = err;
}
assert.equal(threw, true, 'throw undefined from close() must not be swallowed');
assert.equal(thrown, undefined);
assert.equal(ownerDisposes, 1);
assert.equal(objReleases, 1);
console.log('CLOSABLE_COMPOSABLE_DISPOSE_OK');
"#,
    )
    .unwrap();
    let out = Command::new("node").arg(&probe).output().expect("run node");
    assert!(
        out.status.success(),
        "Closable composable dispose probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("CLOSABLE_COMPOSABLE_DISPOSE_OK"));
}

#[test]
fn composable_constructor_with_delegate_parameter_generates_valid_js_and_handles_null_and_callback()
{
    use std::process::Command;

    let delegate_type = TypeMeta::Delegate {
        namespace: "Contoso".into(),
        name: "PropertyChangedCallback".into(),
        iid: "55555555-1111-1111-1111-111111111101".into(),
    };
    let meta_type = TypeMeta::RuntimeClass {
        namespace: "Contoso".into(),
        name: "PropertyMetadata".into(),
        default_interface: Some(Box::new(TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IPropertyMetadata".into(),
            iid: "55555555-1111-1111-1111-111111111102".into(),
        })),
    };
    let class = ClassMeta {
        name: "PropertyMetadata".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.PropertyMetadata".into(),
        default_interface: Some(InterfaceMeta {
            name: "IPropertyMetadata".into(),
            namespace: "Contoso".into(),
            iid: "55555555-1111-1111-1111-111111111102".into(),
            ..Default::default()
        }),
        factory_interfaces: vec![InterfaceMeta {
            name: "IPropertyMetadataFactory".into(),
            namespace: "Contoso".into(),
            iid: "55555555-1111-1111-1111-111111111103".into(),
            methods: vec![
                MethodMeta {
                    name: "CreateInstanceWithDefaultValue".into(),
                    raw_name: "CreateInstanceWithDefaultValue".into(),
                    vtable_index: 6,
                    params: vec![
                        ParamMeta {
                            name: "defaultValue".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(meta_type.clone()),
                    ..Default::default()
                },
                MethodMeta {
                    name: "CreateInstanceWithDefaultValueAndCallback".into(),
                    raw_name: "CreateInstanceWithDefaultValueAndCallback".into(),
                    vtable_index: 7,
                    params: vec![
                        ParamMeta {
                            name: "defaultValue".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "propertyChangedCallback".into(),
                            typ: delegate_type,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "baseInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "innerInterface".into(),
                            typ: TypeMeta::Object,
                            direction: ParamDirection::Out,
                        },
                    ],
                    return_type: Some(meta_type),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::PublicComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IPropertyMetadataFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let delegate_names = HashSet::from(["PropertyChangedCallback".into()]);
    let delegate_sigs = HashMap::from([(
        "PropertyChangedCallback".into(),
        "(sender: DynWinRtValue | null) => void".into(),
    )]);
    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["PropertyMetadata".into()]),
        &delegate_names,
        &HashSet::new(),
        &delegate_sigs,
        &HashMap::new(),
    );
    let js = render_js::render(&projected);

    assert!(
        !js.contains("__DWRT_REF__"),
        "Rendered JS must not contain unresolved __DWRT_REF__ markers:\n{js}"
    );
    assert!(
        js.contains("(__get_PropertyChangedCallbackCreate())(args[1])"),
        "Composed delegate constructor arg must invoke lazy getter cleanly without double ref_marker:\n{js}"
    );

    let tmp = support::TempDir::new("composable-delegate-ctor");
    std::fs::write(
        tmp.path().join("lifetime.js"),
        javascript::lifetime::LIFETIME_MODULE_JS,
    )
    .unwrap();
    let module_path = tmp.path().join("PropertyMetadata.js");
    std::fs::write(&module_path, &js).unwrap();
    std::fs::write(
        tmp.path().join("PropertyChangedCallback.js"),
        r#"'use strict';
exports.PropertyChangedCallbackCreate = (fn) => {
    if (typeof fn !== 'function') throw new TypeError('expected callback function, got ' + String(fn));
    return globalThis.__makeCreatedDelegate(fn);
};
"#,
    )
    .unwrap();

    // 1. node --check must pass with zero syntax errors.
    let syntax = Command::new("node")
        .args(["--check"])
        .arg(&module_path)
        .output()
        .expect("run node --check");
    assert!(
        syntax.status.success(),
        "node --check failed on PropertyMetadata.js:\n{}",
        String::from_utf8_lossy(&syntax.stderr)
    );

    // 2. Execute subclass calling super(defaultValue, null) and super(defaultValue, cb),
    //    verifying both pass expected args and release owned temporaries deterministically.
    let probe = tmp.path().join("probe.cjs");
    std::fs::write(
        &probe,
        r#"'use strict';
const assert = require('node:assert/strict');
const Module = require('node:module');

let createdOwned = 0;
let releasedOwned = 0;
const calls = [];

class FakeVal {
    constructor(tag, owned = false) {
        this.tag = tag;
        this.owned = owned;
        this.released = false;
        if (owned) createdOwned++;
    }
    cast() { return new FakeVal(this.tag + ':cast'); }
    release() {
        if (this.released) return;
        this.released = true;
        if (this.owned) releasedOwned++;
    }
    static activationFactory() { return new FakeVal('af'); }
    static nullValue() { return new FakeVal('null', true); }
}
globalThis.__makeCreatedDelegate = (fn) => new FakeVal('delegate:' + fn.name, true);

const fakeRuntime = {
    WinGuid: { parse: (s) => s },
    DynWinRtValue: FakeVal,
    DynWinRtType: {
        object: () => 'obj',
        delegate: (id) => ['del', id],
        interface: (id) => id,
        runtimeClass: (n, d) => ({ n, d }),
        registerInterface: () => ({
            addMethod() { return this; },
            method() {
                return {
                    invokeComposed(_f, args) {
                        calls.push(args.map(a => a.tag));
                        return { value: new FakeVal('comp'), owner: null };
                    },
                };
            },
        }),
    },
    DynWinRtMethodSig: class { addIn() { return this; } addOut() { return this; } },
    DynWinRtInterfacePlan: { create() { return {}; } },
};
const origLoad = Module._load;
Module._load = function (req, parent, isMain) {
    if (req === '@microsoft/dynwinrt') return fakeRuntime;
    return origLoad.apply(this, arguments);
};
const { PropertyMetadata } = require('./PropertyMetadata.js');

class SubMeta extends PropertyMetadata {
    constructor(defaultValue, callback) {
        super(defaultValue, callback);
    }
}
const defaultVal = new FakeVal('default');
function onPropChanged() {}

new SubMeta(defaultVal, null);
new SubMeta(defaultVal, onPropChanged);
assert.deepEqual(calls, [
    ['default', 'null'],
    ['default', 'delegate:onPropChanged'],
]);
assert.equal(createdOwned, 2);
assert.equal(releasedOwned, 2, 'Both nullValue and created delegate temps must be released in finally');
assert.equal(defaultVal.released, false, 'Borrowed defaultValue must not be released');
console.log('DELEGATE_CTOR_OK');
"#,
    )
    .unwrap();
    let out = Command::new("node").arg(&probe).output().expect("run node");
    assert!(
        out.status.success(),
        "Delegate composable ctor probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("DELEGATE_CTOR_OK"));

    // 3. Real Windows SDK Windows.UI.Xaml.PropertyMetadata generation + node --check!
    if let Some(winmd) = support::resolve_windows_winmd() {
        let sdk_tmp = support::TempDir::new("real-property-metadata");
        let codegen_bin = env!("CARGO_BIN_EXE_dynwinrt-codegen");
        let generated = Command::new(codegen_bin)
            .args([
                "generate",
                "--winmd",
                &winmd.to_string_lossy(),
                "--namespace",
                "Windows.UI.Xaml",
                "--class-name",
                "PropertyMetadata",
                "--output",
            ])
            .arg(sdk_tmp.path())
            .output()
            .expect("run dynwinrt-codegen on Windows.UI.Xaml.PropertyMetadata");
        assert!(
            generated.status.success(),
            "dynwinrt-codegen failed for Windows.UI.Xaml.PropertyMetadata:\n{}",
            String::from_utf8_lossy(&generated.stderr)
        );
        let pm_js = sdk_tmp
            .path()
            .join("windows")
            .join("ui")
            .join("xaml")
            .join("PropertyMetadata.js");
        let pm_src = std::fs::read_to_string(&pm_js).expect("read generated PropertyMetadata.js");
        assert!(
            !pm_src.contains("__DWRT_REF__"),
            "Generated PropertyMetadata.js still contains unresolved __DWRT_REF__ markers"
        );
        let check = Command::new("node")
            .args(["--check"])
            .arg(&pm_js)
            .output()
            .expect("run node --check on PropertyMetadata.js");
        assert!(
            check.status.success(),
            "node --check failed on generated Windows.UI.Xaml.PropertyMetadata.js:\n{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }
}

#[test]
fn flat_class_winui_hierarchy_subtyping_and_composable_subclassing_pass_strict_tsc() {
    use dynwinrt_codegen::types::FieldMeta;

    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let size_struct = TypeMeta::Struct {
        namespace: "Windows.Foundation".into(),
        name: "Size".into(),
        fields: vec![
            FieldMeta {
                name: "Width".into(),
                typ: TypeMeta::F32,
            },
            FieldMeta {
                name: "Height".into(),
                typ: TypeMeta::F32,
            },
        ],
    };

    let make_composable_factory = |ns: &str,
                                   cls: &str,
                                   default_iface: &str,
                                   default_iid: &str,
                                   factory_iface: &str,
                                   factory_iid: &str| {
        InterfaceMeta {
            name: factory_iface.into(),
            namespace: ns.into(),
            iid: factory_iid.into(),
            methods: vec![MethodMeta {
                name: "CreateInstance".into(),
                raw_name: "CreateInstance".into(),
                vtable_index: 6,
                params: vec![
                    ParamMeta {
                        name: "baseInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "innerInterface".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::Out,
                    },
                ],
                return_type: Some(TypeMeta::RuntimeClass {
                    namespace: ns.into(),
                    name: cls.into(),
                    default_interface: Some(Box::new(TypeMeta::Interface {
                        namespace: ns.into(),
                        name: default_iface.into(),
                        iid: default_iid.into(),
                    })),
                }),
                ..Default::default()
            }],
            ..Default::default()
        }
    };

    let iclosable = InterfaceMeta {
        name: "IClosable".into(),
        namespace: "Windows.Foundation".into(),
        iid: "30d5a829-7fa4-4026-83bb-d75bae4ea99e".into(),
        methods: vec![MethodMeta {
            name: "Close".into(),
            raw_name: "Close".into(),
            vtable_index: 6,
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_dep_obj = InterfaceMeta {
        name: "IDependencyObject".into(),
        namespace: "Microsoft.UI.Xaml".into(),
        iid: "10000001-0000-0000-0000-000000000001".into(),
        methods: vec![
            MethodMeta {
                name: "get_DispatcherTag".into(),
                raw_name: "get_DispatcherTag".into(),
                vtable_index: 6,
                is_property_getter: true,
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
            MethodMeta {
                name: "GetValue".into(),
                raw_name: "GetValue".into(),
                vtable_index: 7,
                params: vec![ParamMeta {
                    name: "key".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::String),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let i_ui_element = InterfaceMeta {
        name: "IUIElement".into(),
        namespace: "Microsoft.UI.Xaml".into(),
        iid: "10000001-0000-0000-0000-000000000002".into(),
        methods: vec![MethodMeta {
            name: "get_Opacity".into(),
            raw_name: "get_Opacity".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::F64),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_fe = InterfaceMeta {
        name: "IFrameworkElement".into(),
        namespace: "Microsoft.UI.Xaml".into(),
        iid: "10000001-0000-0000-0000-000000000003".into(),
        methods: vec![
            MethodMeta {
                name: "get_Width".into(),
                raw_name: "get_Width".into(),
                vtable_index: 6,
                is_property_getter: true,
                return_type: Some(TypeMeta::F64),
                ..Default::default()
            },
            MethodMeta {
                name: "put_Width".into(),
                raw_name: "put_Width".into(),
                vtable_index: 7,
                is_property_setter: true,
                params: vec![ParamMeta {
                    name: "value".into(),
                    typ: TypeMeta::F64,
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
            MethodMeta {
                name: "InvalidateMeasure".into(),
                raw_name: "InvalidateMeasure".into(),
                vtable_index: 8,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let i_fe_overrides = InterfaceMeta {
        name: "IFrameworkElementOverrides".into(),
        namespace: "Microsoft.UI.Xaml".into(),
        iid: "10000002-0000-0000-0000-000000000003".into(),
        methods: vec![
            MethodMeta {
                name: "MeasureOverride".into(),
                raw_name: "MeasureOverride".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "availableSize".into(),
                    typ: size_struct.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(size_struct.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "ArrangeOverride".into(),
                raw_name: "ArrangeOverride".into(),
                vtable_index: 7,
                params: vec![ParamMeta {
                    name: "finalSize".into(),
                    typ: size_struct.clone(),
                    direction: ParamDirection::In,
                }],
                return_type: Some(size_struct),
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let i_control = InterfaceMeta {
        name: "IControl".into(),
        namespace: "Microsoft.UI.Xaml.Controls".into(),
        iid: "10000001-0000-0000-0000-000000000004".into(),
        methods: vec![MethodMeta {
            name: "get_IsEnabled".into(),
            raw_name: "get_IsEnabled".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::Bool),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_control_overrides = InterfaceMeta {
        name: "IControlOverrides".into(),
        namespace: "Microsoft.UI.Xaml.Controls".into(),
        iid: "10000002-0000-0000-0000-000000000004".into(),
        methods: vec![MethodMeta {
            name: "OnApplyTemplate".into(),
            raw_name: "OnApplyTemplate".into(),
            vtable_index: 6,
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_content_control = InterfaceMeta {
        name: "IContentControl".into(),
        namespace: "Microsoft.UI.Xaml.Controls".into(),
        iid: "10000001-0000-0000-0000-000000000005".into(),
        methods: vec![MethodMeta {
            name: "get_ContentText".into(),
            raw_name: "get_ContentText".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::String),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_button = InterfaceMeta {
        name: "IButton".into(),
        namespace: "Microsoft.UI.Xaml.Controls".into(),
        iid: "10000001-0000-0000-0000-000000000006".into(),
        methods: vec![MethodMeta {
            name: "get_FlyoutTag".into(),
            raw_name: "get_FlyoutTag".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::String),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_text_block = InterfaceMeta {
        name: "ITextBlock".into(),
        namespace: "Microsoft.UI.Xaml.Controls".into(),
        iid: "10000001-0000-0000-0000-000000000007".into(),
        methods: vec![MethodMeta {
            name: "get_Text".into(),
            raw_name: "get_Text".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::String),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_brush = InterfaceMeta {
        name: "IBrush".into(),
        namespace: "Microsoft.UI.Xaml.Media".into(),
        iid: "10000001-0000-0000-0000-000000000008".into(),
        methods: vec![MethodMeta {
            name: "get_BrushOpacity".into(),
            raw_name: "get_BrushOpacity".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::F64),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_brush_overrides = InterfaceMeta {
        name: "IBrushOverrides".into(),
        namespace: "Microsoft.UI.Xaml.Media".into(),
        iid: "10000002-0000-0000-0000-000000000008".into(),
        methods: vec![MethodMeta {
            name: "PopulatePropertyInfoOverride".into(),
            raw_name: "PopulatePropertyInfoOverride".into(),
            vtable_index: 6,
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_solid_brush = InterfaceMeta {
        name: "ISolidColorBrush".into(),
        namespace: "Microsoft.UI.Xaml.Media".into(),
        iid: "10000001-0000-0000-0000-000000000009".into(),
        methods: vec![MethodMeta {
            name: "get_ColorCode".into(),
            raw_name: "get_ColorCode".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::U32),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_backdrop = InterfaceMeta {
        name: "ISystemBackdrop".into(),
        namespace: "Microsoft.UI.Xaml.Media".into(),
        iid: "10000001-0000-0000-0000-00000000000a".into(),
        methods: vec![MethodMeta {
            name: "get_IsHighContrast".into(),
            raw_name: "get_IsHighContrast".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::Bool),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_backdrop_overrides = InterfaceMeta {
        name: "ISystemBackdropOverrides".into(),
        namespace: "Microsoft.UI.Xaml.Media".into(),
        iid: "10000002-0000-0000-0000-00000000000a".into(),
        methods: vec![MethodMeta {
            name: "OnTargetConnected".into(),
            raw_name: "OnTargetConnected".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "targetName".into(),
                typ: TypeMeta::String,
                direction: ParamDirection::In,
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_mica = InterfaceMeta {
        name: "IMicaBackdrop".into(),
        namespace: "Microsoft.UI.Xaml.Media".into(),
        iid: "10000001-0000-0000-0000-00000000000b".into(),
        methods: vec![MethodMeta {
            name: "get_Kind".into(),
            raw_name: "get_Kind".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::I32),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_comp_obj = InterfaceMeta {
        name: "ICompositionObject".into(),
        namespace: "Microsoft.UI.Composition".into(),
        iid: "10000001-0000-0000-0000-00000000000c".into(),
        methods: vec![MethodMeta {
            name: "get_Comment".into(),
            raw_name: "get_Comment".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::String),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_comp_obj_overrides = InterfaceMeta {
        name: "ICompositionObjectOverrides".into(),
        namespace: "Microsoft.UI.Composition".into(),
        iid: "10000002-0000-0000-0000-00000000000c".into(),
        methods: vec![MethodMeta {
            name: "OnPropertyChanged".into(),
            raw_name: "OnPropertyChanged".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "propertyName".into(),
                typ: TypeMeta::String,
                direction: ParamDirection::In,
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_comp_brush = InterfaceMeta {
        name: "ICompositionBrush".into(),
        namespace: "Microsoft.UI.Composition".into(),
        iid: "10000001-0000-0000-0000-00000000000d".into(),
        ..Default::default()
    };

    let i_comp_color_brush = InterfaceMeta {
        name: "ICompositionColorBrush".into(),
        namespace: "Microsoft.UI.Composition".into(),
        iid: "10000001-0000-0000-0000-00000000000e".into(),
        methods: vec![MethodMeta {
            name: "get_ColorValue".into(),
            raw_name: "get_ColorValue".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::U32),
            ..Default::default()
        }],
        ..Default::default()
    };

    let i_loaded_surface = InterfaceMeta {
        name: "ILoadedImageSurface".into(),
        namespace: "Microsoft.UI.Xaml.Media".into(),
        iid: "10000001-0000-0000-0000-00000000000f".into(),
        methods: vec![MethodMeta {
            name: "get_NaturalWidth".into(),
            raw_name: "get_NaturalWidth".into(),
            vtable_index: 6,
            is_property_getter: true,
            return_type: Some(TypeMeta::F32),
            ..Default::default()
        }],
        ..Default::default()
    };

    let classes: Vec<ClassMeta> = vec![
        ClassMeta {
            name: "DependencyObject".into(),
            namespace: "Microsoft.UI.Xaml".into(),
            full_name: "Microsoft.UI.Xaml.DependencyObject".into(),
            default_interface: Some(i_dep_obj.clone()),
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Xaml",
                "DependencyObject",
                "IDependencyObject",
                &i_dep_obj.iid,
                "IDependencyObjectFactory",
                "10000003-0000-0000-0000-000000000001",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Xaml".into(),
                    name: "IDependencyObjectFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "UIElement".into(),
            namespace: "Microsoft.UI.Xaml".into(),
            full_name: "Microsoft.UI.Xaml.UIElement".into(),
            default_interface: Some(i_ui_element.clone()),
            required_interfaces: vec![i_dep_obj.clone()],
            ..Default::default()
        },
        ClassMeta {
            name: "FrameworkElement".into(),
            namespace: "Microsoft.UI.Xaml".into(),
            full_name: "Microsoft.UI.Xaml.FrameworkElement".into(),
            default_interface: Some(i_fe.clone()),
            required_interfaces: vec![i_ui_element.clone(), i_dep_obj.clone()],
            overridable_interfaces: vec![i_fe_overrides.clone()],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Xaml",
                "FrameworkElement",
                "IFrameworkElement",
                &i_fe.iid,
                "IFrameworkElementFactory",
                "10000003-0000-0000-0000-000000000003",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Xaml".into(),
                    name: "IFrameworkElementFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "TextBlock".into(),
            namespace: "Microsoft.UI.Xaml.Controls".into(),
            full_name: "Microsoft.UI.Xaml.Controls.TextBlock".into(),
            default_interface: Some(i_text_block),
            required_interfaces: vec![i_fe.clone(), i_ui_element.clone(), i_dep_obj.clone()],
            has_default_constructor: true,
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::DefaultActivation,
                factory_interface: None,
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "Control".into(),
            namespace: "Microsoft.UI.Xaml.Controls".into(),
            full_name: "Microsoft.UI.Xaml.Controls.Control".into(),
            default_interface: Some(i_control.clone()),
            required_interfaces: vec![i_fe.clone(), i_ui_element.clone(), i_dep_obj.clone()],
            overridable_interfaces: vec![i_control_overrides.clone(), i_fe_overrides.clone()],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Xaml.Controls",
                "Control",
                "IControl",
                &i_control.iid,
                "IControlFactory",
                "10000003-0000-0000-0000-000000000004",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Xaml.Controls".into(),
                    name: "IControlFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "ContentControl".into(),
            namespace: "Microsoft.UI.Xaml.Controls".into(),
            full_name: "Microsoft.UI.Xaml.Controls.ContentControl".into(),
            default_interface: Some(i_content_control.clone()),
            required_interfaces: vec![
                i_control.clone(),
                i_fe.clone(),
                i_ui_element.clone(),
                i_dep_obj.clone(),
            ],
            overridable_interfaces: vec![i_control_overrides.clone(), i_fe_overrides.clone()],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Xaml.Controls",
                "ContentControl",
                "IContentControl",
                &i_content_control.iid,
                "IContentControlFactory",
                "10000003-0000-0000-0000-000000000005",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::PublicComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Xaml.Controls".into(),
                    name: "IContentControlFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "Button".into(),
            namespace: "Microsoft.UI.Xaml.Controls".into(),
            full_name: "Microsoft.UI.Xaml.Controls.Button".into(),
            default_interface: Some(i_button.clone()),
            required_interfaces: vec![
                i_content_control,
                i_control,
                i_fe,
                i_ui_element,
                i_dep_obj.clone(),
            ],
            overridable_interfaces: vec![i_control_overrides, i_fe_overrides],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Xaml.Controls",
                "Button",
                "IButton",
                &i_button.iid,
                "IButtonFactory",
                "10000003-0000-0000-0000-000000000006",
            )],
            static_interfaces: vec![InterfaceMeta {
                name: "IButtonStatics".into(),
                namespace: "Microsoft.UI.Xaml.Controls".into(),
                iid: "10000004-0000-0000-0000-000000000006".into(),
                methods: vec![MethodMeta {
                    name: "FromValue".into(),
                    raw_name: "FromValue".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "raw".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    }],
                    return_type: Some(TypeMeta::RuntimeClass {
                        namespace: "Microsoft.UI.Xaml.Controls".into(),
                        name: "Button".into(),
                        default_interface: Some(Box::new(TypeMeta::Interface {
                            namespace: "Microsoft.UI.Xaml.Controls".into(),
                            name: "IButton".into(),
                            iid: i_button.iid.clone(),
                        })),
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::PublicComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Xaml.Controls".into(),
                    name: "IButtonFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "Brush".into(),
            namespace: "Microsoft.UI.Xaml.Media".into(),
            full_name: "Microsoft.UI.Xaml.Media.Brush".into(),
            default_interface: Some(i_brush.clone()),
            required_interfaces: vec![i_dep_obj.clone()],
            overridable_interfaces: vec![i_brush_overrides],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Xaml.Media",
                "Brush",
                "IBrush",
                &i_brush.iid,
                "IBrushFactory",
                "10000003-0000-0000-0000-000000000008",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Xaml.Media".into(),
                    name: "IBrushFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "SolidColorBrush".into(),
            namespace: "Microsoft.UI.Xaml.Media".into(),
            full_name: "Microsoft.UI.Xaml.Media.SolidColorBrush".into(),
            default_interface: Some(i_solid_brush),
            required_interfaces: vec![i_brush, i_dep_obj.clone()],
            has_default_constructor: true,
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::DefaultActivation,
                factory_interface: None,
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "SystemBackdrop".into(),
            namespace: "Microsoft.UI.Xaml.Media".into(),
            full_name: "Microsoft.UI.Xaml.Media.SystemBackdrop".into(),
            default_interface: Some(i_backdrop.clone()),
            required_interfaces: vec![i_dep_obj.clone()],
            overridable_interfaces: vec![i_backdrop_overrides.clone()],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Xaml.Media",
                "SystemBackdrop",
                "ISystemBackdrop",
                &i_backdrop.iid,
                "ISystemBackdropFactory",
                "10000003-0000-0000-0000-00000000000a",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Xaml.Media".into(),
                    name: "ISystemBackdropFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "MicaBackdrop".into(),
            namespace: "Microsoft.UI.Xaml.Media".into(),
            full_name: "Microsoft.UI.Xaml.Media.MicaBackdrop".into(),
            default_interface: Some(i_mica.clone()),
            required_interfaces: vec![i_backdrop, i_dep_obj.clone()],
            overridable_interfaces: vec![i_backdrop_overrides],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Xaml.Media",
                "MicaBackdrop",
                "IMicaBackdrop",
                &i_mica.iid,
                "IMicaBackdropFactory",
                "10000003-0000-0000-0000-00000000000b",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::PublicComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Xaml.Media".into(),
                    name: "IMicaBackdropFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "CompositionObject".into(),
            namespace: "Microsoft.UI.Composition".into(),
            full_name: "Microsoft.UI.Composition.CompositionObject".into(),
            default_interface: Some(i_comp_obj.clone()),
            required_interfaces: vec![iclosable.clone()],
            overridable_interfaces: vec![i_comp_obj_overrides.clone()],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Composition",
                "CompositionObject",
                "ICompositionObject",
                &i_comp_obj.iid,
                "ICompositionObjectFactory",
                "10000003-0000-0000-0000-00000000000c",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Composition".into(),
                    name: "ICompositionObjectFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "CompositionBrush".into(),
            namespace: "Microsoft.UI.Composition".into(),
            full_name: "Microsoft.UI.Composition.CompositionBrush".into(),
            default_interface: Some(i_comp_brush.clone()),
            required_interfaces: vec![i_comp_obj.clone(), iclosable.clone()],
            overridable_interfaces: vec![i_comp_obj_overrides],
            factory_interfaces: vec![make_composable_factory(
                "Microsoft.UI.Composition",
                "CompositionBrush",
                "ICompositionBrush",
                &i_comp_brush.iid,
                "ICompositionBrushFactory",
                "10000003-0000-0000-0000-00000000000d",
            )],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::ProtectedComposition,
                factory_interface: Some(TypeRef {
                    namespace: "Microsoft.UI.Composition".into(),
                    name: "ICompositionBrushFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "CompositionColorBrush".into(),
            namespace: "Microsoft.UI.Composition".into(),
            full_name: "Microsoft.UI.Composition.CompositionColorBrush".into(),
            default_interface: Some(i_comp_color_brush),
            required_interfaces: vec![i_comp_brush, i_comp_obj, iclosable.clone()],
            has_default_constructor: true,
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::DefaultActivation,
                factory_interface: None,
            }],
            ..Default::default()
        },
        ClassMeta {
            name: "LoadedImageSurface".into(),
            namespace: "Microsoft.UI.Xaml.Media".into(),
            full_name: "Microsoft.UI.Xaml.Media.LoadedImageSurface".into(),
            default_interface: Some(i_loaded_surface),
            required_interfaces: vec![i_dep_obj, iclosable.clone()],
            has_default_constructor: true,
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::DefaultActivation,
                factory_interface: None,
            }],
            ..Default::default()
        },
    ];

    let tmp = support::TempDir::new("winui-hierarchy-subtyping-tsc");
    support::write_winrt_runtime_stub(tmp.path());
    std::fs::write(
        tmp.path().join("lifetime.d.ts"),
        javascript::lifetime::LIFETIME_MODULE_DTS,
    )
    .unwrap();

    let known: HashSet<String> = classes
        .iter()
        .map(|c| c.name.clone())
        .chain(std::iter::once("IClosable".into()))
        .collect();
    let iclosable_dts = render_dts::render(&project::project_interface(
        &Default::default(),
        &iclosable,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    std::fs::write(tmp.path().join("IClosable.d.ts"), &iclosable_dts).unwrap();
    let mut index_lines = String::from("// Generated by dynwinrt-codegen — do not edit\n");
    index_lines.push_str("export { IClosable } from './IClosable.js';\n");
    for class in &classes {
        let mut dts = render_dts::render(&project::project_class(
            &Default::default(),
            class,
            &known,
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
        ));
        if class.name == "FrameworkElement" {
            dts.push_str("\nexport { FrameworkElement as XamlFrameworkElement };\n");
        } else if class.name == "Button" {
            dts.push_str("\nexport { Button as XamlControlsButton };\n");
        } else if class.name == "CompositionBrush" {
            dts.push_str("\nexport { CompositionBrush as CompBrushAlias };\n");
        }
        std::fs::write(tmp.path().join(format!("{}.d.ts", class.name)), &dts).unwrap();
        index_lines.push_str(&format!("export {{ {0} }} from './{0}.js';\n", class.name));
    }
    index_lines.push_str("export { XamlControlsButton } from './Button.js';\n");
    index_lines.push_str("export { CompBrushAlias } from './CompositionBrush.js';\n");
    assert!(
        !index_lines.contains("__ButtonComposable")
            && !index_lines.contains("__CompositionBrushComposable")
            && !index_lines.contains("__FrameworkElementComposable"),
        "root index.d.ts must never re-export internal composable helper classes"
    );
    std::fs::write(tmp.path().join("index.d.ts"), &index_lines).unwrap();

    std::fs::write(
        tmp.path().join("consumer.ts"),
        r#"import type { DynWinRtValue } from '@microsoft/dynwinrt';
import {
  Brush,
  Button,
  CompositionBrush,
  CompositionColorBrush,
  CompositionObject,
  ContentControl,
  Control,
  DependencyObject,
  FrameworkElement,
  LoadedImageSurface,
  MicaBackdrop,
  SolidColorBrush,
  SystemBackdrop,
  TextBlock,
  UIElement,
} from './index.js';
import { disposeComposition, projectAs } from './lifetime.js';
import { XamlFrameworkElement } from './FrameworkElement.js';

function setAutomationName(obj: DependencyObject, _name: string): string {
  return obj.getValue('name');
}
function acceptUIElement(el: UIElement): number {
  return el.opacity;
}
function acceptFrameworkElement(fe: FrameworkElement): number {
  fe.invalidateMeasure();
  return fe.width;
}
function acceptControl(c: Control): boolean {
  return c.isEnabled;
}
function acceptContentControl(cc: ContentControl): string {
  return cc.contentText;
}
function acceptBrush(b: Brush): number {
  return b.brushOpacity;
}
function acceptBackdrop(b: SystemBackdrop): boolean {
  return b.isHighContrast;
}
function acceptCompObject(c: CompositionObject): string {
  return c.comment;
}
function acceptCompBrush(b: CompositionBrush): string {
  return b.comment;
}

// --- Positive structural subtyping across all WinUI hierarchies ---

declare const uiEl: UIElement;
setAutomationName(uiEl, 'ui');

const textBlock = new TextBlock();
setAutomationName(textBlock, 'tb');
acceptUIElement(textBlock);
acceptFrameworkElement(textBlock);

const solidBrush = new SolidColorBrush();
acceptBrush(solidBrush);
setAutomationName(solidBrush, 'brush');

const button = new Button();
acceptContentControl(button);
acceptControl(button);
acceptFrameworkElement(button);
acceptUIElement(button);
setAutomationName(button, 'btn');
button.dispose();

declare const apiButton: Button;
acceptContentControl(apiButton);
acceptControl(apiButton);
acceptFrameworkElement(apiButton);
acceptUIElement(apiButton);
setAutomationName(apiButton, 'api-btn');

const mica = new MicaBackdrop();
acceptBackdrop(mica);
setAutomationName(mica, 'mica');
mica.dispose();

declare const apiMica: MicaBackdrop;
acceptBackdrop(apiMica);
setAutomationName(apiMica, 'api-mica');

const compColorBrush = new CompositionColorBrush();
acceptCompBrush(compColorBrush);
acceptCompObject(compColorBrush);

declare const apiCompBrush: CompositionBrush;
acceptCompObject(apiCompBrush);

// IClosable sealed subclass of non-IClosable composable DependencyObject
const surface = new LoadedImageSurface();
setAutomationName(surface, 'surface');
surface.close();

// projectAs works with both composable and non-composable classes
declare const raw: DynWinRtValue;
const projectedBtn: Button = projectAs(raw, Button);
const projectedFe: FrameworkElement = projectAs(raw, Button);
const projectedDep: DependencyObject = projectAs(raw, DependencyObject);
const projectedBrush: Brush = projectAs(raw, SolidColorBrush);
void [projectedBtn, projectedFe, projectedDep, projectedBrush];

// --- Composable subclassing with protected overrides, super, dispose, using ---

class CustomPanel extends FrameworkElement {
  constructor() {
    super();
  }

  protected override measureOverride(availableSize: { width: number; height: number }): { width: number; height: number } {
    super.invalidateMeasure();
    const base = super.measureOverride(availableSize);
    return { width: base.width + 4, height: base.height + 4 };
  }

  override arrangeOverride(finalSize: { width: number; height: number }): { width: number; height: number } {
    return super.arrangeOverride(finalSize);
  }
}

class CustomButton extends Button {
  protected override onApplyTemplate(): void {
    super.onApplyTemplate();
  }
}

class CustomBackdrop extends SystemBackdrop {
  constructor() {
    super();
  }

  protected override onTargetConnected(targetName: string): void {
    super.onTargetConnected(targetName);
  }
}

class CustomCompBrush extends CompositionBrush {
  constructor() {
    super();
  }

  protected override onPropertyChanged(propertyName: string): void {
    super.onPropertyChanged(propertyName);
  }
}

const myPanel = new CustomPanel();
acceptFrameworkElement(myPanel);
acceptUIElement(myPanel);
setAutomationName(myPanel, 'custom-panel');
disposeComposition(myPanel);
myPanel.dispose();

// Collision-aliased composable export preserves both structural type and subclassing value
const aliasedFe: XamlFrameworkElement = textBlock;
class AliasedPanel extends XamlFrameworkElement {
  constructor() {
    super();
  }
  protected override measureOverride(availableSize: { width: number; height: number }): { width: number; height: number } {
    return super.measureOverride(availableSize);
  }
}
const aliasedPanel = new AliasedPanel();
acceptFrameworkElement(aliasedPanel);
aliasedPanel.dispose();
void aliasedFe;

const myButton = new CustomButton();
acceptContentControl(myButton);
acceptFrameworkElement(myButton);
myButton.dispose();

const myBackdrop = new CustomBackdrop();
acceptBackdrop(myBackdrop);
setAutomationName(myBackdrop, 'custom-backdrop');
myBackdrop.dispose();

const myCompBrush = new CustomCompBrush();
acceptCompBrush(myCompBrush);
acceptCompObject(myCompBrush);
myCompBrush.close();

// Explicit `using` support on composable instances, static factories, & IClosable classes
{
  using _uBtn = new Button();
  using _uBtnFactory = Button.createInstance(null);
  using _uBtnFromVal = Button.fromValue(raw);
  using _uMica = new MicaBackdrop();
  using _uPanel = new CustomPanel();
  using _uComp = new CompositionColorBrush();
  using _uCompSub = new CustomCompBrush();
  using _uSurface = new LoadedImageSurface();
  using _uApiCompObj: CompositionObject = compColorBrush;
  void [_uBtn, _uBtnFactory, _uBtnFromVal, _uMica, _uPanel, _uComp, _uCompSub, _uSurface, _uApiCompObj];
}

// Static factory / lookup returns preserve `.dispose()` while staying assignable to `Button` & ancestors
Button.createInstance(null).dispose();
Button.fromValue(raw).dispose();
const factoryAsButton: Button = Button.createInstance(null);
const factoryAsFe: FrameworkElement = Button.createInstance(null);
const fromValAsDep: DependencyObject = Button.fromValue(raw);
const structuralView: Button = new Button();
disposeComposition(structuralView);
void [factoryAsButton, factoryAsFe, fromValAsDep];

// --- Negative checks ---

// @ts-expect-error Explicit structural interface view does not expose composable-only `.dispose()`.
structuralView.dispose();

// @ts-expect-error Protected composable base cannot be instantiated directly.
new DependencyObject();
// @ts-expect-error Protected composable base cannot be instantiated directly.
new FrameworkElement();
// @ts-expect-error Protected composable base cannot be instantiated directly.
new Brush();
// @ts-expect-error Protected composable base cannot be instantiated directly.
new SystemBackdrop();
// @ts-expect-error Protected composable base cannot be instantiated directly.
new CompositionObject();

// @ts-expect-error Unrelated sibling hierarchy is still rejected.
acceptBrush(textBlock);
// @ts-expect-error Unrelated sibling hierarchy is still rejected.
acceptFrameworkElement(solidBrush);

// @ts-expect-error Overridable method is not exposed on the public FrameworkElement type.
apiButton.measureOverride({ width: 1, height: 2 });
// @ts-expect-error Overridable method stays protected on subclass instances.
myPanel.measureOverride({ width: 1, height: 2 });

// @ts-expect-error Sealed non-IClosable TextBlock is not `using`-disposable.
{ using _badTb = new TextBlock(); void _badTb; }
// @ts-expect-error Sealed non-IClosable SolidColorBrush is not `using`-disposable.
{ using _badBrush = new SolidColorBrush(); void _badBrush; }

class BadOverride extends FrameworkElement {
  // @ts-expect-error Wrong return type on override must still be caught.
  protected override measureOverride(_s: { width: number; height: number }): string {
    return 'bad';
  }
}
void BadOverride;
"#,
    )
    .unwrap();

    // Consumer exported declarations test (`declaration: true`) to ensure no TS4023/TS4020/TS4094/TS4118,
    // including colliding composable classes (both non-IClosable and IClosable) with `export { Name as Alias };`.
    std::fs::write(
        tmp.path().join("exported-api.ts"),
        r#"import {
  Brush,
  Button,
  CompBrushAlias,
  DependencyObject,
  FrameworkElement,
  SolidColorBrush,
  XamlControlsButton,
} from './index.js';
import { Button as SubpathButton, XamlControlsButton as SubpathAliasButton } from './Button.js';
import { CompositionBrush as SubpathCompBrush, CompBrushAlias as SubpathCompBrushAlias } from './CompositionBrush.js';

export const sharedButton = new Button();
export const sharedAliasButton = new XamlControlsButton();
export const sharedSubpathButton = new SubpathButton();
export const sharedSubpathAliasButton = new SubpathAliasButton();
export const sharedFactoryButton = Button.createInstance(null);
export const sharedAliasFactoryButton = XamlControlsButton.createInstance(null);
export const sharedBrush: Brush = new SolidColorBrush();
export function toDependencyObject(b: Brush): DependencyObject {
  return b;
}
export class ExportedPanel extends FrameworkElement {
  protected override measureOverride(availableSize: { width: number; height: number }): { width: number; height: number } {
    return super.measureOverride(availableSize);
  }
}
export class ExportedCollidedButton extends XamlControlsButton {
  protected override onApplyTemplate(): void {
    super.onApplyTemplate();
  }
}
export class ExportedClosableCollided extends CompBrushAlias {
  constructor() {
    super();
  }
  protected override onPropertyChanged(propertyName: string): void {
    super.onPropertyChanged(propertyName);
  }
}
export const sharedClosableSub = new ExportedClosableCollided();
export const sharedClosableFactory = CompBrushAlias.createInstance(null);
export const sharedSubpathClosableFactory = SubpathCompBrush.createInstance(null);
export const sharedSubpathClosableAliasFactory = SubpathCompBrushAlias.createInstance(null);
"#,
    )
    .unwrap();

    let tsconfig = serde_json::json!({
        "compilerOptions": {
            "target": "ESNext",
            "lib": ["ESNext", "ESNext.Disposable"],
            "module": "Node16",
            "moduleResolution": "Node16",
            "strict": true,
            "noImplicitOverride": true,
            "noEmit": true,
            "skipLibCheck": false,
            "types": []
        },
        "include": ["globals.d.ts", "lifetime.d.ts", "*.d.ts", "consumer.ts"],
        "exclude": ["node_modules", "decl-out"]
    });
    let tsconfig_path = tmp.path().join("tsconfig.json");
    std::fs::write(
        &tsconfig_path,
        serde_json::to_vec_pretty(&tsconfig).unwrap(),
    )
    .unwrap();

    let decl_tsconfig = serde_json::json!({
        "compilerOptions": {
            "target": "ESNext",
            "lib": ["ESNext", "ESNext.Disposable"],
            "module": "Node16",
            "moduleResolution": "Node16",
            "strict": true,
            "noImplicitOverride": true,
            "declaration": true,
            "emitDeclarationOnly": true,
            "outDir": "./decl-out",
            "skipLibCheck": false,
            "types": []
        },
        "include": ["globals.d.ts", "lifetime.d.ts", "*.d.ts", "exported-api.ts"],
        "exclude": ["node_modules", "decl-out"]
    });
    let decl_tsconfig_path = tmp.path().join("tsconfig.decl.json");
    std::fs::write(
        &decl_tsconfig_path,
        serde_json::to_vec_pretty(&decl_tsconfig).unwrap(),
    )
    .unwrap();

    let output = support::tsc_command(&tsc)
        .args(["--noEmit", "-p"])
        .arg(&tsconfig_path)
        .current_dir(tmp.path())
        .output()
        .expect("spawn tsc");
    assert!(
        output.status.success(),
        "strict tsc failed on WinUI hierarchy subtyping test!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let decl_output = support::tsc_command(&tsc)
        .args(["-p"])
        .arg(&decl_tsconfig_path)
        .current_dir(tmp.path())
        .output()
        .expect("spawn tsc declaration");
    assert!(
        decl_output.status.success(),
        "strict tsc --declaration failed on exported composable consumer API!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&decl_output.stdout),
        String::from_utf8_lossy(&decl_output.stderr)
    );
}

#[test]
fn composable_internal_helper_names_avoid_struct_and_type_collisions() {
    use dynwinrt_codegen::types::FieldMeta;

    let Some(tsc) = support::resolve_tsc() else {
        return;
    };

    let colliding_composable_struct = TypeMeta::Struct {
        namespace: "Contoso".into(),
        name: "__WidgetComposable".into(),
        fields: vec![FieldMeta {
            name: "Value".into(),
            typ: TypeMeta::I32,
        }],
    };
    let colliding_members_struct = TypeMeta::Struct {
        namespace: "Contoso".into(),
        name: "__WidgetMembers".into(),
        fields: vec![FieldMeta {
            name: "Flag".into(),
            typ: TypeMeta::Bool,
        }],
    };
    let colliding_instance_struct = TypeMeta::Struct {
        namespace: "Contoso".into(),
        name: "__ClosableWidgetInstance".into(),
        fields: vec![FieldMeta {
            name: "Code".into(),
            typ: TypeMeta::U32,
        }],
    };
    let iclosable = InterfaceMeta {
        name: "IClosable".into(),
        namespace: "Windows.Foundation".into(),
        iid: "30d5a829-7fa4-4026-83bb-d75bae4ea99e".into(),
        methods: vec![MethodMeta {
            name: "Close".into(),
            raw_name: "Close".into(),
            vtable_index: 6,
            ..Default::default()
        }],
        ..Default::default()
    };

    let widget_factory = InterfaceMeta {
        name: "IWidgetFactory".into(),
        namespace: "Contoso".into(),
        iid: "44444444-1111-1111-1111-111111111111".into(),
        methods: vec![MethodMeta {
            name: "CreateInstance".into(),
            raw_name: "CreateInstance".into(),
            vtable_index: 6,
            params: vec![
                ParamMeta {
                    name: "outer".into(),
                    typ: TypeMeta::Object,
                    direction: ParamDirection::In,
                },
                ParamMeta {
                    name: "inner".into(),
                    typ: TypeMeta::Object,
                    direction: ParamDirection::Out,
                },
            ],
            return_type: Some(TypeMeta::RuntimeClass {
                namespace: "Contoso".into(),
                name: "Widget".into(),
                default_interface: Some(Box::new(TypeMeta::Interface {
                    namespace: "Contoso".into(),
                    name: "IWidget".into(),
                    iid: "44444444-2222-2222-2222-222222222222".into(),
                })),
            }),
            ..Default::default()
        }],
        ..Default::default()
    };
    let widget = ClassMeta {
        name: "Widget".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Widget".into(),
        default_interface: Some(InterfaceMeta {
            name: "IWidget".into(),
            namespace: "Contoso".into(),
            iid: "44444444-2222-2222-2222-222222222222".into(),
            methods: vec![
                MethodMeta {
                    name: "ReadComposableStruct".into(),
                    raw_name: "ReadComposableStruct".into(),
                    vtable_index: 6,
                    return_type: Some(colliding_composable_struct),
                    ..Default::default()
                },
                MethodMeta {
                    name: "ReadMembersStruct".into(),
                    raw_name: "ReadMembersStruct".into(),
                    vtable_index: 7,
                    return_type: Some(colliding_members_struct),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        factory_interfaces: vec![widget_factory],
        overridable_interfaces: vec![InterfaceMeta {
            name: "IWidgetOverrides".into(),
            namespace: "Contoso".into(),
            iid: "44444444-3333-3333-3333-333333333333".into(),
            methods: vec![MethodMeta {
                name: "OnMeasure".into(),
                raw_name: "OnMeasure".into(),
                vtable_index: 6,
                ..Default::default()
            }],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::PublicComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IWidgetFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let closable_widget = ClassMeta {
        name: "ClosableWidget".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.ClosableWidget".into(),
        default_interface: Some(InterfaceMeta {
            name: "IClosableWidget".into(),
            namespace: "Contoso".into(),
            iid: "55555555-2222-2222-2222-222222222222".into(),
            methods: vec![MethodMeta {
                name: "ReadInstanceStruct".into(),
                raw_name: "ReadInstanceStruct".into(),
                vtable_index: 6,
                return_type: Some(colliding_instance_struct),
                ..Default::default()
            }],
            ..Default::default()
        }),
        required_interfaces: vec![iclosable.clone()],
        factory_interfaces: vec![InterfaceMeta {
            name: "IClosableWidgetFactory".into(),
            namespace: "Contoso".into(),
            iid: "55555555-1111-1111-1111-111111111111".into(),
            methods: vec![MethodMeta {
                name: "CreateInstance".into(),
                raw_name: "CreateInstance".into(),
                vtable_index: 6,
                params: vec![
                    ParamMeta {
                        name: "outer".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "inner".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::Out,
                    },
                ],
                return_type: Some(TypeMeta::RuntimeClass {
                    namespace: "Contoso".into(),
                    name: "ClosableWidget".into(),
                    default_interface: Some(Box::new(TypeMeta::Interface {
                        namespace: "Contoso".into(),
                        name: "IClosableWidget".into(),
                        iid: "55555555-2222-2222-2222-222222222222".into(),
                    })),
                }),
                ..Default::default()
            }],
            ..Default::default()
        }],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::PublicComposition,
            factory_interface: Some(TypeRef {
                namespace: "Contoso".into(),
                name: "IClosableWidgetFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };

    let known = HashSet::from(["Widget".into(), "ClosableWidget".into(), "IClosable".into()]);
    let widget_dts = render_dts::render(&project::project_class(
        &Default::default(),
        &widget,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let closable_dts = render_dts::render(&project::project_class(
        &Default::default(),
        &closable_widget,
        &known,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let iclosable_dts = render_dts::render(&project::project_interface(
        &Default::default(),
        &iclosable,
        &known,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));

    assert!(
        widget_dts.contains("export interface __WidgetComposable {")
            && widget_dts
                .contains("declare class __WidgetComposable_1 extends __WidgetMembers_1 {")
            && widget_dts.contains("export type { __WidgetComposable_1 };"),
        "internal helper identifiers must disambiguate when structs share the same name:\n{widget_dts}"
    );
    assert!(
        closable_dts.contains("export interface __ClosableWidgetInstance {")
            && closable_dts.contains("interface __ClosableWidgetInstance_1 {")
            && closable_dts.contains("export type { __ClosableWidgetComposable };"),
        "internal instance helper identifier must disambiguate when a struct shares its name:\n{closable_dts}"
    );

    let mut widget_dts_aliased = widget_dts.clone();
    widget_dts_aliased.push_str("\nexport { Widget as ContosoWidget };\n");
    let mut closable_dts_aliased = closable_dts.clone();
    closable_dts_aliased.push_str("\nexport { ClosableWidget as ContosoClosableWidget };\n");

    let tmp = support::TempDir::new("composable-internal-ident-collision");
    support::write_winrt_runtime_stub(tmp.path());
    std::fs::write(tmp.path().join("Widget.d.ts"), &widget_dts_aliased).unwrap();
    std::fs::write(
        tmp.path().join("ClosableWidget.d.ts"),
        &closable_dts_aliased,
    )
    .unwrap();
    std::fs::write(tmp.path().join("IClosable.d.ts"), &iclosable_dts).unwrap();
    std::fs::write(
        tmp.path().join("consumer.ts"),
        r#"import { Widget, ContosoWidget, __WidgetComposable, __WidgetMembers } from './Widget.js';
import { ClosableWidget, ContosoClosableWidget, __ClosableWidgetInstance } from './ClosableWidget.js';

export class SubWidget extends ContosoWidget {
  protected override onMeasure(): void {
    super.onMeasure();
  }
}

export const exportedWidget = new Widget();
export const exportedAliasedWidget = new ContosoWidget();
export const exportedClosableWidget = new ContosoClosableWidget();

using w = Widget.createInstance(null);
const s1: __WidgetComposable = w.readComposableStruct();
const s2: __WidgetMembers = w.readMembersStruct();
const sw = new SubWidget();
sw.dispose();

using cw = ClosableWidget.createInstance(null);
const s3: __ClosableWidgetInstance = cw.readInstanceStruct();
cw.close();
void [s1.value, s2.flag, s3.code];
"#,
    )
    .unwrap();

    let tsconfig = serde_json::json!({
        "compilerOptions": {
            "target": "ESNext",
            "lib": ["ESNext", "ESNext.Disposable"],
            "module": "Node16",
            "moduleResolution": "Node16",
            "strict": true,
            "noImplicitOverride": true,
            "declaration": true,
            "emitDeclarationOnly": true,
            "outDir": "./decl-out",
            "skipLibCheck": false,
            "types": []
        },
        "include": ["globals.d.ts", "*.d.ts", "consumer.ts"],
        "exclude": ["node_modules", "decl-out"]
    });
    let tsconfig_path = tmp.path().join("tsconfig.json");
    std::fs::write(
        &tsconfig_path,
        serde_json::to_vec_pretty(&tsconfig).unwrap(),
    )
    .unwrap();
    let output = support::tsc_command(&tsc)
        .args(["-p"])
        .arg(&tsconfig_path)
        .current_dir(tmp.path())
        .output()
        .expect("spawn tsc");
    assert!(
        output.status.success(),
        "strict tsc failed when WinMD structs collided with internal composable helper names!\nstdout:\n{}\nstderr:\n{}\nWidget.d.ts:\n{widget_dts}\nClosableWidget.d.ts:\n{closable_dts}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
