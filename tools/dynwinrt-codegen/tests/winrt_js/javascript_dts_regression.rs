// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{HashMap, HashSet};

use dynwinrt_codegen::codegen::{project, render_dts};
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use dynwinrt_codegen::types::TypeMeta;

#[test]
fn delegate_callback_return_imports_dynwinrt_value() {
    let delegate = InterfaceMeta {
        name: "CreateDefaultValueCallback".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                vtable_index: 3,
                return_type: Some(TypeMeta::Object),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let delegate_names = HashSet::from([delegate.name.clone()]);
    let (signatures, references) = project::build_delegate_signatures(
        &Default::default(),
        std::slice::from_ref(&delegate),
        &delegate_names,
        &delegate_names,
    );

    let projected = project::project_delegate(
        &Default::default(),
        &delegate,
        &delegate_names,
        &signatures,
        &references,
    );
    let dts = render_dts::render(&projected);

    assert!(
        dts.contains("import { WinGuid, DynWinRtValue, DynWinRtDelegate, WinRtObject }"),
        "{dts}"
    );
    assert!(
        dts.contains(
            "export type CreateDefaultValueCallback = () => WinRtObject | DynWinRtValue | null;"
        ),
        "{dts}"
    );
}

#[test]
fn delegate_empty_iid_and_unified_signature_contracts() {
    let unnamed_void = InterfaceMeta {
        namespace: "Tests".into(),
        name: "UnnamedVoid".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                vtable_index: 3,
                params: vec![ParamMeta {
                    name: String::new(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let unresolved_void = InterfaceMeta {
        namespace: "Tests".into(),
        name: "UnresolvedVoid".into(),
        iid: String::new(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                vtable_index: 3,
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
    let all = [unnamed_void.clone(), unresolved_void.clone()];
    let delegate_names = HashSet::from([unnamed_void.name.clone(), unresolved_void.name.clone()]);
    let (signatures, references) = project::build_delegate_signatures(
        &Default::default(),
        &all,
        &delegate_names,
        &delegate_names,
    );

    let unnamed_dts = render_dts::render(&project::project_delegate(
        &Default::default(),
        &unnamed_void,
        &delegate_names,
        &signatures,
        &references,
    ));
    assert!(
        unnamed_dts.contains("export type UnnamedVoid = (arg0: string) => void;"),
        "{unnamed_dts}"
    );
    assert!(
        unnamed_dts.contains(
            "export type UnnamedVoidCallable = ((arg0: string) => void) & { readonly _obj: DynWinRtValue; readonly __dynwinrt_delegate: \"Tests.UnnamedVoid\" };"
        ),
        "{unnamed_dts}"
    );
    assert!(
        unnamed_dts.contains(
            "export declare function UnnamedVoidCreate(callback: ((arg0: string) => void) | Omit<UnnamedVoidCallable, never> | DynWinRtDelegate | DynWinRtValue): DynWinRtValue;"
        ),
        "{unnamed_dts}"
    );

    let unresolved_dts = render_dts::render(&project::project_delegate(
        &Default::default(),
        &unresolved_void,
        &delegate_names,
        &signatures,
        &references,
    ));
    assert!(
        unresolved_dts.contains("export type UnresolvedVoid = (...args: never[]) => never;"),
        "{unresolved_dts}"
    );
    assert!(
        unresolved_dts
            .contains("export declare function UnresolvedVoidCreate(callback: never): never;"),
        "{unresolved_dts}"
    );

    let holder = InterfaceMeta {
        namespace: "Tests".into(),
        name: "IHolder".into(),
        iid: "22222222-2222-2222-2222-222222222222".into(),
        methods: vec![MethodMeta {
            name: "Accept".into(),
            raw_name: "Accept".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "handler".into(),
                typ: TypeMeta::Delegate {
                    namespace: "External".into(),
                    name: "MissingIidHandler".into(),
                    iid: String::new(),
                },
                direction: ParamDirection::In,
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let js = dynwinrt_codegen::codegen::render_js::render(&project::project_interface(
        &Default::default(),
        &holder,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let py = dynwinrt_codegen::codegen::python::generate_interface(&Default::default(), &holder);
    assert!(
        !js.contains("WinGuid.parse('')") && js.contains("DynWinRtType.object()"),
        "{js}"
    );
    assert!(
        !py.contains("WinGUID.parse('')") && py.contains("DynWinRTType.object()"),
        "{py}"
    );

    let nested_delegate = InterfaceMeta {
        namespace: "Tests".into(),
        name: "InnerHandler".into(),
        iid: "33333333-3333-3333-3333-333333333333".into(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                vtable_index: 3,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let outer_delegate = InterfaceMeta {
        namespace: "Tests".into(),
        name: "OuterVoid".into(),
        iid: "44444444-4444-4444-4444-444444444444".into(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                vtable_index: 3,
                params: vec![ParamMeta {
                    name: "nested".into(),
                    // Legacy/synthetic metadata referencing another delegate as Interface.
                    typ: TypeMeta::Interface {
                        namespace: "Tests".into(),
                        name: "InnerHandler".into(),
                        iid: "33333333-3333-3333-3333-333333333333".into(),
                    },
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let pair = [nested_delegate, outer_delegate.clone()];
    let names = HashSet::from(["InnerHandler".into(), "OuterVoid".into()]);
    let (sigs, refs) =
        project::build_delegate_signatures(&Default::default(), &pair, &names, &names);
    let outer_dts = render_dts::render(&project::project_delegate(
        &Default::default(),
        &outer_delegate,
        &names,
        &sigs,
        &refs,
    ));
    assert!(
        outer_dts.contains("export type OuterVoid = (nested: DynWinRtValue) => void;"),
        "{outer_dts}"
    );
    assert!(
        outer_dts.contains(
            "export declare function OuterVoidCreate(callback: ((nested: DynWinRtValue) => void) | Omit<OuterVoidCallable, never> | DynWinRtDelegate | DynWinRtValue): DynWinRtValue;"
        ),
        "{outer_dts}"
    );

    // Part 2 Item 6: a void notification delegate taking a struct containing a
    // delegate field must emit matching inline struct types in .d.ts (aligned
    // with runtime read_struct_from).
    let holder_struct = TypeMeta::Struct {
        namespace: "Tests".into(),
        name: "DelegateHolder".into(),
        fields: vec![dynwinrt_codegen::types::FieldMeta {
            name: "Handler".into(),
            typ: TypeMeta::Delegate {
                namespace: "Tests".into(),
                name: "InnerHandler".into(),
                iid: "33333333-3333-3333-3333-333333333333".into(),
            },
        }],
    };
    let mut struct_notice = InterfaceMeta {
        namespace: "Tests".into(),
        name: "StructNotice".into(),
        iid: "55555555-5555-5555-5555-555555555555".into(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                vtable_index: 3,
                params: vec![ParamMeta {
                    name: "holder".into(),
                    typ: holder_struct,
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    struct_notice.implementation_metadata.delegates.push(
        dynwinrt_codegen::meta::ImplementationDelegateMeta {
            typ: TypeMeta::Delegate {
                namespace: "Tests".into(),
                name: "InnerHandler".into(),
                iid: "33333333-3333-3333-3333-333333333333".into(),
            },
            invoke: MethodMeta {
                name: "Invoke".into(),
                vtable_index: 3,
                ..Default::default()
            },
        },
    );
    let struct_names = HashSet::from(["InnerHandler".into(), "StructNotice".into()]);
    let (struct_sigs, struct_refs) = project::build_delegate_signatures(
        &Default::default(),
        &[struct_notice.clone()],
        &struct_names,
        &struct_names,
    );
    let struct_dts = render_dts::render(&project::project_delegate(
        &Default::default(),
        &struct_notice,
        &struct_names,
        &struct_sigs,
        &struct_refs,
    ));
    assert!(
        struct_dts.contains(
            "export type StructNotice = (holder: { handler: StructNoticeImplementationDelegate0 | null }) => void;"
        ),
        "{struct_dts}"
    );
}

#[test]
fn overloaded_constructor_exports_and_imports_delegate_callable() {
    use dynwinrt_codegen::meta::{ConstructorKind, ConstructorMeta};
    use dynwinrt_codegen::types::{TypeKind, TypeRef};

    let bytes_delegate = InterfaceMeta {
        namespace: "Tests".into(),
        name: "VoidBytes".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                vtable_index: 3,
                params: vec![ParamMeta {
                    name: "data".into(),
                    typ: TypeMeta::Array(Box::new(TypeMeta::U8)),
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let factory = InterfaceMeta {
        namespace: "Tests".into(),
        name: "IDualCtorFactory".into(),
        iid: "22222222-2222-2222-2222-222222222222".into(),
        methods: vec![
            MethodMeta {
                name: "CreateFromHandler".into(),
                raw_name: "CreateFromHandler".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "handler".into(),
                    typ: TypeMeta::Delegate {
                        namespace: "Tests".into(),
                        name: "VoidBytes".into(),
                        iid: "11111111-1111-1111-1111-111111111111".into(),
                    },
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::RuntimeClass {
                    namespace: "Tests".into(),
                    name: "DualCtor".into(),
                    default_interface: None,
                }),
                ..Default::default()
            },
            MethodMeta {
                name: "CreateFromCount".into(),
                raw_name: "CreateFromCount".into(),
                vtable_index: 7,
                params: vec![ParamMeta {
                    name: "count".into(),
                    typ: TypeMeta::I32,
                    direction: ParamDirection::In,
                }],
                return_type: Some(TypeMeta::RuntimeClass {
                    namespace: "Tests".into(),
                    name: "DualCtor".into(),
                    default_interface: None,
                }),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let class = ClassMeta {
        namespace: "Tests".into(),
        name: "DualCtor".into(),
        full_name: "Tests.DualCtor".into(),
        default_interface: Some(InterfaceMeta {
            namespace: "Tests".into(),
            name: "IDualCtor".into(),
            iid: "33333333-3333-3333-3333-333333333333".into(),
            ..Default::default()
        }),
        factory_interfaces: vec![factory],
        constructors: vec![ConstructorMeta {
            kind: ConstructorKind::FactoryActivation,
            factory_interface: Some(TypeRef {
                namespace: "Tests".into(),
                name: "IDualCtorFactory".into(),
                kind: TypeKind::Interface,
            }),
        }],
        ..Default::default()
    };
    let known_types = HashSet::from(["DualCtor".into(), "VoidBytes".into()]);
    let delegate_names = HashSet::from(["VoidBytes".into()]);
    let (sigs, refs) = project::build_delegate_signatures(
        &Default::default(),
        std::slice::from_ref(&bytes_delegate),
        &delegate_names,
        &known_types,
    );
    let projected = project::project_class(
        &Default::default(),
        &class,
        &known_types,
        &delegate_names,
        &HashSet::new(),
        &sigs,
        &refs,
    );
    let dts = render_dts::render(&projected);
    assert!(
        dts.contains("import { VoidBytes, VoidBytesCallable } from './VoidBytes.js';")
            && dts.contains("constructor(handler: VoidBytes | Omit<VoidBytesCallable, never>);")
            && dts.contains("constructor(count: number);"),
        "{dts}"
    );
}

#[test]
fn imported_collection_interface_is_not_redeclared_inline() {
    let map_type = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IMap".into(),
        piid: "3c2925fe-8519-45c1-aa79-197b6718c1c1".into(),
        args: vec![TypeMeta::Object, TypeMeta::Object],
    };
    let map_interface = InterfaceMeta {
        name: "IMap_Object_Object".into(),
        iid: "22222222-2222-2222-2222-222222222222".into(),
        generic_piid: Some("3c2925fe-8519-45c1-aa79-197b6718c1c1".into()),
        generic_args: vec![TypeMeta::Object, TypeMeta::Object],
        ..Default::default()
    };
    let class = ClassMeta {
        name: "ResourceDictionary".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.ResourceDictionary".into(),
        default_interface: Some(InterfaceMeta {
            name: "IResourceDictionary".into(),
            iid: "33333333-3333-3333-3333-333333333333".into(),
            methods: vec![MethodMeta {
                name: "get_ThemeDictionaries".into(),
                return_type: Some(map_type),
                is_property_getter: true,
                ..Default::default()
            }],
            ..Default::default()
        }),
        required_interfaces: vec![map_interface],
        ..Default::default()
    };
    let known_types = HashSet::from(["ResourceDictionary".into(), "IMap_Object_Object".into()]);

    let projected = project::project_class(
        &Default::default(),
        &class,
        &known_types,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let dts = render_dts::render(&projected);

    assert_eq!(
        dts.matches("import { IMap_Object_Object } from './IMap_Object_Object.js';")
            .count(),
        1,
        "{dts}"
    );
    assert!(
        !dts.contains("export declare class IMap_Object_Object"),
        "{dts}"
    );
}

#[test]
fn imported_required_interface_contributes_method_overloads() {
    let rewrite = |with_tone: bool| {
        let mut params = vec![ParamMeta {
            name: "text".into(),
            typ: TypeMeta::String,
            direction: ParamDirection::In,
        }];
        if with_tone {
            params.push(ParamMeta {
                name: "tone".into(),
                typ: TypeMeta::Enum {
                    namespace: "Contoso".into(),
                    name: "Tone".into(),
                    underlying: Box::new(TypeMeta::I32),
                    members: Vec::new(),
                    is_flags: false,
                    doc: None,
                    deprecated: None,
                },
                direction: ParamDirection::In,
            });
        }
        MethodMeta {
            name: "RewriteAsync".into(),
            raw_name: "RewriteAsync".into(),
            params,
            return_type: Some(TypeMeta::AsyncOperation(Box::new(TypeMeta::String))),
            ..Default::default()
        }
    };
    let versioned_iid = "22222222-2222-2222-2222-222222222222";
    let class = ClassMeta {
        name: "Rewriter".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.Rewriter".into(),
        default_interface: Some(InterfaceMeta {
            name: "IRewriter".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![rewrite(false)],
            ..Default::default()
        }),
        required_interfaces: vec![InterfaceMeta {
            name: "IRewriter2".into(),
            iid: versioned_iid.into(),
            methods: vec![rewrite(true)],
            ..Default::default()
        }],
        ..Default::default()
    };
    let projected = project::project_class(
        &Default::default(),
        &class,
        &HashSet::from(["Rewriter".into(), "IRewriter2".into(), "Tone".into()]),
        &HashSet::new(),
        &HashSet::from([versioned_iid.into()]),
        &HashMap::new(),
        &HashMap::new(),
    );
    let dts = render_dts::render(&projected);

    assert!(
        dts.contains("rewriteAsync(text: string, signal?: AbortSignal)"),
        "{dts}"
    );
    assert!(
        dts.contains("rewriteAsync(text: string, tone: Tone, signal?: AbortSignal)"),
        "{dts}"
    );
}
