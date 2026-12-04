// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod common;

use std::collections::{HashMap, HashSet};

use dynwinrt_codegen::codegen::{project, render_dts, render_js};
use dynwinrt_codegen::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use dynwinrt_codegen::types::TypeMeta;

fn delegate_interface(name: &str) -> TypeMeta {
    TypeMeta::Interface {
        namespace: "Contoso".into(),
        name: name.into(),
        iid: String::new(),
    }
}

#[test]
fn generated_interfaces_lazily_import_input_and_output_delegate_helpers() {
    let interface = InterfaceMeta {
        name: "IDataSource".into(),
        namespace: "Contoso".into(),
        iid: "11111111-1111-1111-1111-111111111111".into(),
        methods: vec![
            MethodMeta {
                name: "SetDataProvider".into(),
                raw_name: "SetDataProvider".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "callback".into(),
                    typ: delegate_interface("DataProviderHandler"),
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
            MethodMeta {
                name: "GetCallbacksAsync".into(),
                raw_name: "GetCallbacksAsync".into(),
                vtable_index: 7,
                return_type: Some(TypeMeta::AsyncOperation(Box::new(TypeMeta::Array(
                    Box::new(delegate_interface("AsyncHandler")),
                )))),
                ..Default::default()
            },
            MethodMeta {
                name: "GetCallback".into(),
                raw_name: "GetCallback".into(),
                vtable_index: 8,
                return_type: Some(delegate_interface("AsyncHandler")),
                ..Default::default()
            },
            MethodMeta {
                name: "GetCallbackOut".into(),
                raw_name: "GetCallbackOut".into(),
                vtable_index: 9,
                params: vec![ParamMeta {
                    name: "callback".into(),
                    typ: delegate_interface("AsyncHandler"),
                    direction: ParamDirection::Out,
                }],
                ..Default::default()
            },
            MethodMeta {
                name: "get_Callbacks".into(),
                raw_name: "get_Callbacks".into(),
                vtable_index: 10,
                return_type: Some(TypeMeta::Array(Box::new(delegate_interface(
                    "AsyncHandler",
                )))),
                is_property_getter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "GetDataProvider".into(),
                raw_name: "GetDataProvider".into(),
                vtable_index: 11,
                return_type: Some(delegate_interface("DataProviderHandler")),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let known_types = HashSet::from([
        "IDataSource".into(),
        "DataProviderHandler".into(),
        "AsyncHandler".into(),
        "UnrelatedHandler".into(),
    ]);
    let delegates = HashSet::from([
        "DataProviderHandler".into(),
        "AsyncHandler".into(),
        "UnrelatedHandler".into(),
    ]);
    let signatures = HashMap::from([
        (
            "DataProviderHandler".into(),
            "(value: unknown) => void".into(),
        ),
        ("AsyncHandler".into(), "() => void".into()),
        ("UnrelatedHandler".into(), "() => void".into()),
    ]);
    let projected = project::project_interface(
        &Default::default(),
        &interface,
        &known_types,
        &delegates,
        &signatures,
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);
    let py = common::generate_interface(&interface, &known_types, &delegates);
    let pyi = common::generate_interface_stub(&interface, &known_types, &delegates);

    assert_eq!(
        js.matches("require('./DataProviderHandler.js')").count(),
        1,
        "{js}",
    );
    assert_eq!(
        js.matches("require('./AsyncHandler.js')").count(),
        1,
        "{js}",
    );
    assert_eq!(
        py.matches("from .data_provider_handler import").count(),
        1,
        "{py}",
    );
    assert_eq!(
        py.matches("from .async_handler import AsyncHandlerCallable")
            .count(),
        1,
        "{py}",
    );
    assert_eq!(
        pyi.matches("from .data_provider_handler import").count(),
        1,
        "{pyi}",
    );
    assert_eq!(
        pyi.matches("from .async_handler import AsyncHandlerCallable")
            .count(),
        1,
        "{pyi}",
    );
    for generated in [&js, &dts, &py, &pyi] {
        assert!(
            !generated.contains("UnrelatedHandler") && !generated.contains("unrelated_handler"),
            "{generated}",
        );
    }

    assert!(
        js.contains("__get_projectOwnedDelegateArray")
            && js.contains("__get_AsyncHandlerFromValue")
            && js.contains("__get_DataProviderHandlerFromValue")
            && js.contains("__get_projectOwnedDelegate")
            && !js.contains(".asArray().toValues(), (__get_AsyncHandlerFromValue())")
            && !js.contains("new AsyncHandler")
            && !js.contains("__get_AsyncHandler()"),
        "{js}",
    );
    assert!(
        dts.contains("Promise<Array<AsyncHandlerCallable | null>>",)
            && dts.contains("getCallback(): AsyncHandlerCallable | null",)
            && dts.contains("getCallbackOut(): AsyncHandlerCallable | null",)
            && dts.contains("get callbacks(): Array<AsyncHandlerCallable | null>",)
            && dts.contains("getDataProvider(): DataProviderHandlerCallable | null",)
            && dts.contains("import { AsyncHandlerCallable } from './AsyncHandler.js';")
            && !dts.contains("Promise<AsyncHandler[]>"),
        "{dts}",
    );
    assert!(
        py.contains(
            "from ._runtime import _dynwinrt_delegate_from_native, _dynwinrt_wrap_delegates"
        ) && py.contains("WinRTCoroutine[list[AsyncHandlerCallable | None]]")
            && py.contains("_dynwinrt_wrap_delegates('async_handler', 'AsyncHandlerFromValue',")
            && py.contains(
                "_dynwinrt_delegate_from_native('async_handler', 'AsyncHandlerFromValue',"
            )
            && py.contains("def callbacks(self) -> list[AsyncHandlerCallable | None]:")
            && !py.contains("WinRTCoroutine[list[AsyncHandler | None]]"),
        "{py}",
    );
    assert!(
        pyi.contains("WinRTCoroutine[list[AsyncHandlerCallable | None]]")
            && pyi.contains("def callbacks(self) -> list[AsyncHandlerCallable | None]:")
            && pyi.contains("def get_callback(self) -> AsyncHandlerCallable | None:")
            && pyi.contains("def get_data_provider(self) -> DataProviderHandlerCallable | None:")
            && !pyi.contains("WinRTCoroutine[list[AsyncHandler | None]]"),
        "{pyi}",
    );
}

#[test]
fn generated_classes_lazily_import_output_delegate_helpers() {
    let class = ClassMeta {
        name: "CallbackSource".into(),
        namespace: "Contoso".into(),
        full_name: "Contoso.CallbackSource".into(),
        default_interface: Some(InterfaceMeta {
            name: "ICallbackSource".into(),
            namespace: "Contoso".into(),
            iid: "33333333-3333-3333-3333-333333333333".into(),
            methods: vec![
                MethodMeta {
                    name: "SetHandler".into(),
                    raw_name: "SetHandler".into(),
                    vtable_index: 6,
                    params: vec![ParamMeta {
                        name: "callback".into(),
                        typ: delegate_interface("InputHandler"),
                        direction: ParamDirection::In,
                    }],
                    ..Default::default()
                },
                MethodMeta {
                    name: "GetHandlerAsync".into(),
                    raw_name: "GetHandlerAsync".into(),
                    vtable_index: 7,
                    return_type: Some(TypeMeta::AsyncOperation(Box::new(delegate_interface(
                        "OutputHandler",
                    )))),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let known_types = HashSet::from([
        "CallbackSource".into(),
        "ICallbackSource".into(),
        "InputHandler".into(),
        "OutputHandler".into(),
    ]);
    let delegates = HashSet::from(["InputHandler".into(), "OutputHandler".into()]);
    let signatures = HashMap::from([
        ("InputHandler".into(), "() => void".into()),
        ("OutputHandler".into(), "() => void".into()),
    ]);
    let projected = project::project_class(
        &Default::default(),
        &class,
        &known_types,
        &delegates,
        &HashSet::new(),
        &signatures,
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);
    let py = common::generate_class(&class, &known_types, &delegates, &HashSet::new());
    let pyi = common::generate_class_stub(&class, &known_types, &delegates, &HashSet::new());

    assert!(
        js.contains("require('./InputHandler.js')")
            && js.contains("require('./OutputHandler.js')")
            && js.contains("__get_OutputHandlerFromValue")
            && js.contains("__get_projectOwnedDelegate"),
        "{js}",
    );
    assert!(
        dts.contains(
            "getHandlerAsync(signal?: AbortSignal): Promise<OutputHandlerCallable | null>"
        ) && dts.contains("import { OutputHandlerCallable } from './OutputHandler.js';"),
        "{dts}",
    );
    for generated in [&py, &pyi] {
        assert!(
            generated.contains("from .input_handler import")
                && generated.contains("from .output_handler import OutputHandlerCallable")
                && generated.contains("WinRTCoroutine[OutputHandlerCallable | None]"),
            "{generated}"
        );
    }
    assert!(
        py.contains("_dynwinrt_delegate_from_native('output_handler', 'OutputHandlerFromValue',"),
        "{py}"
    );
}

#[test]
fn unknown_and_unsupported_delegates_fail_closed_to_raw_values_without_imports() {
    let unknown = TypeMeta::Delegate {
        namespace: "External".into(),
        name: "MissingHandler".into(),
        iid: "44444444-4444-4444-4444-444444444444".into(),
    };
    let unsupported = TypeMeta::Delegate {
        namespace: "Contoso".into(),
        name: "BrokenHandler".into(),
        iid: String::new(),
    };
    let broken_iface = InterfaceMeta {
        name: "BrokenHandler".into(),
        namespace: "Contoso".into(),
        iid: String::new(),
        methods: vec![
            MethodMeta {
                name: ".ctor".into(),
                raw_name: ".ctor".into(),
                ..Default::default()
            },
            MethodMeta {
                name: "Invoke".into(),
                raw_name: "Invoke".into(),
                vtable_index: 3,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let interface = InterfaceMeta {
        name: "IFallbackSource".into(),
        namespace: "Contoso".into(),
        iid: "55555555-5555-5555-5555-555555555555".into(),
        methods: vec![
            MethodMeta {
                name: "get_Missing".into(),
                raw_name: "get_Missing".into(),
                vtable_index: 6,
                return_type: Some(unknown.clone()),
                is_property_getter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "put_Missing".into(),
                raw_name: "put_Missing".into(),
                vtable_index: 7,
                params: vec![ParamMeta {
                    name: "value".into(),
                    typ: unknown.clone(),
                    direction: ParamDirection::In,
                }],
                is_property_setter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "put_WriteOnlyMissing".into(),
                raw_name: "put_WriteOnlyMissing".into(),
                vtable_index: 8,
                params: vec![ParamMeta {
                    name: "value".into(),
                    typ: unknown.clone(),
                    direction: ParamDirection::In,
                }],
                is_property_setter: true,
                ..Default::default()
            },
            MethodMeta {
                name: "GetBroken".into(),
                raw_name: "GetBroken".into(),
                vtable_index: 9,
                return_type: Some(unsupported.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "SetBroken".into(),
                raw_name: "SetBroken".into(),
                vtable_index: 10,
                params: vec![ParamMeta {
                    name: "handler".into(),
                    typ: unsupported.clone(),
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let known_types = HashSet::from(["IFallbackSource".into(), "BrokenHandler".into()]);
    let delegates = HashSet::from(["BrokenHandler".into()]);
    let (signatures, references) = project::build_delegate_signatures(
        &Default::default(),
        std::slice::from_ref(&broken_iface),
        &delegates,
        &known_types,
    );
    let projected = project::project_interface(
        &Default::default(),
        &interface,
        &known_types,
        &delegates,
        &signatures,
        &references,
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);
    for forbidden in [
        "MissingHandler",
        "BrokenHandlerCreate",
        "BrokenHandlerFromValue",
        "BrokenHandlerCallable",
        "projectOwnedDelegate",
    ] {
        assert!(!js.contains(forbidden), "unexpected `{forbidden}`:\n{js}");
        assert!(!dts.contains(forbidden), "unexpected `{forbidden}`:\n{dts}");
    }
    assert!(
        dts.contains("get missing(): DynWinRtValue | null;")
            && dts.contains("set missing(value: DynWinRtValue | null);")
            && dts.contains("set writeOnlyMissing(value: DynWinRtValue | null);")
            && dts.contains("getBroken(): DynWinRtValue | null;")
            && dts.contains("setBroken(handler: DynWinRtValue): void;"),
        "{dts}"
    );

    let mut py_context = dynwinrt_codegen::codegen::python::PythonProjectionContext::standalone([
        interface.type_identity(),
        broken_iface.type_identity(),
    ])
    .unwrap();
    py_context.register_callable_delegates(std::slice::from_ref(&broken_iface));
    let py = dynwinrt_codegen::codegen::python::generate_interface(&py_context, &interface);
    let pyi =
        dynwinrt_codegen::codegen::python_stub::generate_interface_stub(&py_context, &interface);
    for generated in [&py, &pyi] {
        for forbidden in [
            "MissingHandler",
            "missing_handler",
            "BrokenHandlerFromValue",
            "BrokenHandlerCallable",
            "_dynwinrt_delegate_from_native",
            "_dynwinrt_wrap_delegates",
        ] {
            assert!(
                !generated.contains(forbidden),
                "unexpected `{forbidden}`:\n{generated}"
            );
        }
    }
    assert!(
        pyi.contains("def missing(self) -> DynWinRTValue | None: ...")
            && pyi.contains("def missing(self, value: 'DynWinRTValue') -> None: ...")
            && pyi
                .contains("def set_write_only_missing(self, value: 'DynWinRTValue') -> None: ...")
            && pyi.contains("def get_broken(self) -> DynWinRTValue | None: ..."),
        "{pyi}"
    );
}

#[test]
fn generic_collections_of_delegates_project_callable_elements_and_values() {
    let handler = delegate_interface("AsyncHandler");
    let vector = InterfaceMeta {
        name: "IVector_AsyncHandler".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: "913337e9-11a1-4345-a3a2-4e7f956e222d".into(),
        generic_piid: Some("913337e9-11a1-4345-a3a2-4e7f956e222d".into()),
        generic_args: vec![handler.clone()],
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
                return_type: Some(handler.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "IndexOf".into(),
                raw_name: "IndexOf".into(),
                vtable_index: 9,
                params: vec![
                    ParamMeta {
                        name: "value".into(),
                        typ: handler.clone(),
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
        ],
        ..Default::default()
    };
    let map = InterfaceMeta {
        name: "IMap_String_AsyncHandler".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: "3c2925fe-8519-45c1-aa79-197b6718c1c1".into(),
        generic_piid: Some("3c2925fe-8519-45c1-aa79-197b6718c1c1".into()),
        generic_args: vec![TypeMeta::String, handler.clone()],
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
                return_type: Some(handler.clone()),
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
        ],
        ..Default::default()
    };
    let known_types = HashSet::from([
        "IVector_AsyncHandler".into(),
        "IMap_String_AsyncHandler".into(),
        "AsyncHandler".into(),
    ]);
    let delegates = HashSet::from(["AsyncHandler".into()]);
    let signatures = HashMap::from([("AsyncHandler".into(), "() => void".into())]);

    let vec_projected = project::project_interface(
        &Default::default(),
        &vector,
        &known_types,
        &delegates,
        &signatures,
        &HashMap::new(),
    );
    let vec_js = render_js::render(&vec_projected);
    let vec_dts = render_dts::render(&vec_projected);
    assert!(
        vec_js.contains("__get_projectOwnedDelegate")
            && vec_js.contains("__get_AsyncHandlerFromValue"),
        "{vec_js}"
    );
    assert!(
        vec_dts.contains("getAt(index: number): AsyncHandlerCallable | null;")
            && vec_dts.contains("at(index: number): AsyncHandlerCallable | null | undefined;")
            && vec_dts.contains("toArray(): (AsyncHandlerCallable | null)[];")
            && vec_dts
                .contains("[Symbol.iterator](): IterableIterator<AsyncHandlerCallable | null>;"),
        "{vec_dts}"
    );

    let map_projected = project::project_interface(
        &Default::default(),
        &map,
        &known_types,
        &delegates,
        &signatures,
        &HashMap::new(),
    );
    let map_js = render_js::render(&map_projected);
    let map_dts = render_dts::render(&map_projected);
    assert!(
        map_js.contains("__get_projectOwnedDelegate")
            && map_js.contains("__get_AsyncHandlerFromValue"),
        "{map_js}"
    );
    assert!(
        map_dts.contains("lookup(key: string): AsyncHandlerCallable | null;")
            && map_dts.contains("get(key: string): AsyncHandlerCallable | null | undefined;"),
        "{map_dts}"
    );

    let vec_py = common::generate_interface(&vector, &known_types, &delegates);
    let vec_pyi = common::generate_interface_stub(&vector, &known_types, &delegates);
    assert!(
        vec_py.contains("_dynwinrt_delegate_from_native('async_handler', 'AsyncHandlerFromValue',"),
        "{vec_py}"
    );
    assert!(
        vec_pyi.contains("MutableSequence[AsyncHandlerCallable | None]")
            && vec_pyi.contains("def get_at(self, index: int) -> AsyncHandlerCallable | None: ..."),
        "{vec_pyi}"
    );

    let map_py = common::generate_interface(&map, &known_types, &delegates);
    let map_pyi = common::generate_interface_stub(&map, &known_types, &delegates);
    assert!(
        map_py.contains("_dynwinrt_delegate_from_native('async_handler', 'AsyncHandlerFromValue',"),
        "{map_py}"
    );
    assert!(
        map_pyi.contains("MutableMapping[str, AsyncHandlerCallable | None]")
            && map_pyi.contains("def lookup(self, key: str) -> AsyncHandlerCallable | None: ..."),
        "{map_pyi}"
    );
}

#[test]
fn parameterized_delegate_collection_inputs_handle_null_safely() {
    let notice_string = TypeMeta::Parameterized {
        namespace: "Contoso".into(),
        name: "Notice`1".into(),
        piid: "5d5168f9-0002-0003-0405-060708090a0b".into(),
        args: vec![TypeMeta::String],
    };
    let vector = InterfaceMeta {
        name: "IVector_Notice_String".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: "913337e9-11a1-4345-a3a2-4e7f956e222d".into(),
        generic_piid: Some("913337e9-11a1-4345-a3a2-4e7f956e222d".into()),
        generic_args: vec![notice_string.clone()],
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
                return_type: Some(notice_string.clone()),
                ..Default::default()
            },
            MethodMeta {
                name: "IndexOf".into(),
                raw_name: "IndexOf".into(),
                vtable_index: 9,
                params: vec![
                    ParamMeta {
                        name: "value".into(),
                        typ: notice_string.clone(),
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
        ],
        ..Default::default()
    };
    let consumer = InterfaceMeta {
        name: "INoticeConsumer".into(),
        namespace: "Contoso".into(),
        iid: "66666666-6666-6666-6666-666666666666".into(),
        methods: vec![MethodMeta {
            name: "Accept".into(),
            raw_name: "Accept".into(),
            vtable_index: 6,
            params: vec![ParamMeta {
                name: "items".into(),
                typ: TypeMeta::Parameterized {
                    namespace: "Windows.Foundation.Collections".into(),
                    name: "IVector".into(),
                    piid: "913337e9-11a1-4345-a3a2-4e7f956e222d".into(),
                    args: vec![notice_string],
                },
                direction: ParamDirection::In,
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let notice_name = dynwinrt_codegen::codegen::winrt::javascript::parameterized_name(
        "Contoso",
        "Notice`1",
        "5d5168f9-0002-0003-0405-060708090a0b",
        &[TypeMeta::String],
    );
    let known_types = HashSet::from([
        "IVector_Notice_String".into(),
        "INoticeConsumer".into(),
        notice_name.clone(),
    ]);
    let delegates = HashSet::from([notice_name.clone()]);
    let signatures = HashMap::from([(notice_name.clone(), "(value: string) => void".into())]);

    let vec_projected = project::project_interface(
        &Default::default(),
        &vector,
        &known_types,
        &delegates,
        &signatures,
        &HashMap::new(),
    );
    let vec_js = render_js::render(&vec_projected);
    let vec_dts = render_dts::render(&vec_projected);
    assert!(
        vec_dts.contains(&format!(
            "indexOf(value: {notice_name}Callable | DynWinRtValue | null): number;"
        )) && vec_dts.contains(&format!(
            "static create(items: ({notice_name}Callable | DynWinRtValue | null)[]): IVector_Notice_String;"
        )),
        "{vec_dts}"
    );
    assert!(
        vec_js.contains("(value == null ? DynWinRtValue.nullValue() : _unwrap(value))")
            && vec_js.contains("(i == null ? DynWinRtValue.nullValue() : _unwrap(i))"),
        "{vec_js}"
    );

    let consumer_projected = project::project_interface(
        &Default::default(),
        &consumer,
        &known_types,
        &delegates,
        &signatures,
        &HashMap::new(),
    );
    let consumer_js = render_js::render(&consumer_projected);
    assert!(
        consumer_js
            .contains("items.map(_i => (_i == null ? DynWinRtValue.nullValue() : _unwrap(_i)))"),
        "{consumer_js}"
    );
}

#[test]
fn delegate_free_interfaces_do_not_import_global_delegates() {
    let interface = InterfaceMeta {
        name: "IValue".into(),
        namespace: "Contoso".into(),
        iid: "22222222-2222-2222-2222-222222222222".into(),
        ..Default::default()
    };
    let known_types = HashSet::from(["IValue".into(), "UnrelatedHandler".into()]);
    let delegates = HashSet::from(["UnrelatedHandler".into()]);
    let projected = project::project_interface(
        &Default::default(),
        &interface,
        &known_types,
        &delegates,
        &HashMap::new(),
        &HashMap::new(),
    );

    assert!(!render_js::render(&projected).contains("UnrelatedHandler"),);
    assert!(
        !common::generate_interface(&interface, &known_types, &delegates,)
            .contains("unrelated_handler"),
    );
    assert!(
        !common::generate_interface_stub(&interface, &known_types, &delegates,)
            .contains("unrelated_handler"),
    );
}
