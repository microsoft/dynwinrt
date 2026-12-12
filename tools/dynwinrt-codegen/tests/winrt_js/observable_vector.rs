// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::common;

use std::collections::{HashMap, HashSet};

use dynwinrt_codegen::codegen::{project, render_dts, render_js};
use dynwinrt_codegen::meta::{InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use dynwinrt_codegen::types::TypeMeta;

#[test]
fn observable_vector_projects_mutable_create_helper() {
    let interface = InterfaceMeta {
        name: "IObservableVector_Object".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: String::new(),
        generic_piid: Some("5917eb53-50b4-4a0d-b309-65862b3f1dbc".into()),
        generic_args: vec![TypeMeta::Object],
        ..Default::default()
    };
    let projected = project::project_interface(
        &Default::default(),
        &interface,
        &HashSet::from(["IObservableVector_Object".into(), "IVector_Object".into()]),
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let dts = render_dts::render(&projected);

    assert!(js.contains("DynWinRtValue.createVector"));
    assert!(js.contains("(__get_IVector_Object()).from(value)"), "{js}",);
    assert!(js.contains("value?.release()"), "{js}",);
    assert!(js.contains("onVectorChanged"));
    assert!(
        js.contains("asVector: { value: observable.asVector.bind(observable) }"),
        "{js}",
    );
    assert!(
        js.contains("asVector() {\n        return (__get_IVector_Object()).from(this._obj);"),
        "{js}"
    );
    assert!(dts.contains("asVector(): IVector_Object;"));
    assert!(dts.contains(
        "static create(items: WinRtAutoBoxable[]): IObservableVector_Object & IVector_Object;",
    ));
}

#[test]
fn observable_vector_projects_python_mutable_sequence_and_typed_events() {
    let handler_type = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "VectorChangedEventHandler`1".into(),
        piid: "0c051752-9fbf-4c70-aa0c-0e4c82d9a761".into(),
        args: vec![TypeMeta::Object],
    };
    let observable_type = TypeMeta::Parameterized {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IObservableVector`1".into(),
        piid: "5917eb53-50b4-4a0d-b309-65862b3f1dbc".into(),
        args: vec![TypeMeta::Object],
    };
    let event_args_type = TypeMeta::Interface {
        namespace: "Windows.Foundation.Collections".into(),
        name: "IVectorChangedEventArgs".into(),
        iid: "575933df-34fe-4480-af15-07691f3d5d9b".into(),
    };
    let mut interface = InterfaceMeta {
        name: "IObservableVector_Object".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: String::new(),
        generic_piid: Some("5917eb53-50b4-4a0d-b309-65862b3f1dbc".into()),
        generic_args: vec![TypeMeta::Object],
        methods: vec![
            MethodMeta {
                name: "add_VectorChanged".into(),
                raw_name: "add_VectorChanged".into(),
                vtable_index: 6,
                params: vec![ParamMeta {
                    name: "handler".into(),
                    typ: handler_type.clone(),
                    direction: ParamDirection::In,
                }],
                is_event_add: true,
                ..Default::default()
            },
            MethodMeta {
                name: "remove_VectorChanged".into(),
                raw_name: "remove_VectorChanged".into(),
                vtable_index: 7,
                params: vec![ParamMeta {
                    name: "token".into(),
                    typ: TypeMeta::I64,
                    direction: ParamDirection::In,
                }],
                is_event_remove: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    interface
        .implementation_metadata
        .delegates
        .push(common::delegate_invoke(
            handler_type,
            &[("sender", observable_type), ("event", event_args_type)],
        ));
    let known_types = HashSet::from([
        "IObservableVector_Object".into(),
        "IVector_Object".into(),
        "IVectorChangedEventArgs".into(),
    ]);
    let delegate_types = HashSet::from(["VectorChangedEventHandler_Object".into()]);
    let callback = "Callable[['IObservableVector_Object', 'IVectorChangedEventArgs'], object]";

    let py = common::generate_interface(&interface, &known_types, &delegate_types);
    assert!(py.contains(
        "class IObservableVector_Object(_dynwinrt_symbol('i_vector_object', 'IVector_Object')):"
    ));
    let observable_cast = py
        .find("_observable_obj = obj.cast(IID_IObservableVector_Object)")
        .expect("observable IID validation");
    let companion = py
        .find("_companion = _dynwinrt_symbol('i_vector_object', 'IVector_Object')\n            _companion._set_native(\n                self,\n                obj,\n                cache=cache,\n                _iid=_companion._dynwinrt_interface_iid,\n                _extra_native=(('_observable_obj', _observable_obj),),\n            )")
        .expect("mutable vector companion");
    let cleanup = py
        .find("except BaseException:\n            _observable_obj.release()")
        .expect("observable pointer leak cleanup");
    assert!(observable_cast < companion && companion < cleanup, "{py}");
    let create_signature =
        "def create(items: Iterable[_DynWinRTObjectInput]) -> 'IObservableVector_Object':";
    assert!(py.contains(create_signature), "{py}");
    assert!(
        py.contains(
            "_dynwinrt_new_vector(items, lambda item: _dynwinrt_collection_item(item, lambda item: _dynwinrt_box_object_input(item, _temps), True, 'collection element'), DynWinRTType.object())"
        ),
        "{py}"
    );
    assert!(py.contains("_dynwinrt_release_temps(_temps)"), "{py}");
    assert!(py.contains("def as_vector(self) -> 'IVector_Object':"));
    for signature in common::event_signatures("vector_changed", callback) {
        assert!(py.contains(&signature), "{signature}\n{py}");
    }
    let arguments_module = dynwinrt_codegen::codegen::python::PythonProjectionContext::default()
        .implementation_module_for_named(
            dynwinrt_codegen::types::TypeIdentityKind::Interface,
            "Windows.Foundation.Collections",
            "IVectorChangedEventArgs",
        );
    assert!(py.contains(&format!(
        "lambda __p0__, __p1__: (\
         (lambda value: None if value.is_null() else \
         _dynwinrt_symbol('i_observable_vector_object', 'IObservableVector_Object')(value))(__p0__), \
         (lambda value: None if value.is_null() else \
         _dynwinrt_symbol('{arguments_module}', 'IVectorChangedEventArgs')._from_native(value))(__p1__))"
    )), "{py}");
    assert!(py.contains("_dynwinrt_delegate(callback,"));
    assert!(py.contains("(_s_IObservableVector_Object[6] or _m_IObservableVector_Object(6)).invoke_obj(self._observable_obj"));

    let pyi = common::generate_interface_stub(&interface, &known_types, &delegate_types);
    assert!(
        pyi.contains(
            "class IObservableVector_Object(_IObservableVector_ObjectIdentity, IVector_Object):"
        ),
        "{pyi}"
    );
    assert!(
        pyi.contains(
            "class IObservableVector_ObjectLike(_IObservableVector_ObjectIdentity, Protocol):"
        ),
        "{pyi}"
    );
    assert!(
        pyi.contains(&format!(
            "from .{arguments_module} import IVectorChangedEventArgs"
        )),
        "{pyi}"
    );
    assert!(pyi.contains(&format!("{create_signature} ...")), "{pyi}");
    assert!(
        pyi.contains("def __getitem__(self, index: int) -> _DynWinRTObjectReturn: ..."),
        "{pyi}"
    );
    assert!(pyi.contains("def as_vector(self) -> 'IVector_Object': ..."));
    for signature in common::event_stub_signatures_with_callable(
        "vector_changed",
        callback,
        Some("VectorChangedEventHandler_ObjectCallable"),
    ) {
        assert!(pyi.contains(&signature), "{signature}\n{pyi}");
    }
}

#[test]
fn generic_delegate_iid_uses_declared_type_arguments() {
    let interface = InterfaceMeta {
        name: "VectorChangedEventHandler_Object".into(),
        namespace: "Windows.Foundation.Collections".into(),
        iid: "0c051752-9fbf-4c70-aa0c-0e4c82d9a761".into(),
        generic_piid: Some("0c051752-9fbf-4c70-aa0c-0e4c82d9a761".into()),
        generic_args: vec![TypeMeta::Object],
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
                params: vec![
                    ParamMeta {
                        name: "sender".into(),
                        typ: TypeMeta::Object,
                        direction: ParamDirection::In,
                    },
                    ParamMeta {
                        name: "args".into(),
                        typ: TypeMeta::Interface {
                            namespace: "Windows.Foundation.Collections".into(),
                            name: "IVectorChangedEventArgs".into(),
                            iid: "575933df-34fe-4480-af15-07691f3d5d9b".into(),
                        },
                        direction: ParamDirection::In,
                    },
                ],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let projected = project::project_delegate(
        &Default::default(),
        &interface,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let js = render_js::render(&projected);
    let py = common::generate_interface(
        &interface,
        &HashSet::new(),
        &HashSet::from(["VectorChangedEventHandler_Object".into()]),
    );

    assert!(js.contains(
        "DynWinRtType.parameterized(WinGuid.parse('0c051752-9fbf-4c70-aa0c-0e4c82d9a761'), [DynWinRtType.object()]).iid()",
    ));
    assert!(js.contains(
        "VectorChangedEventHandler_Object_PARAM_TYPES = [DynWinRtType.object(), DynWinRtType.interface(",
    ));
    assert!(py.contains(
        "DynWinRTType.parameterized(WinGUID.parse('0c051752-9fbf-4c70-aa0c-0e4c82d9a761'), [DynWinRTType.object()]).iid()"
    ), "{py}");
    assert!(py.contains(
        "VectorChangedEventHandler_Object_PARAM_TYPES = [DynWinRTType.object(), DynWinRTType.interface("
    ));

    let mut with_delegate = interface;
    with_delegate.name = "VectorChangedEventHandler_Handler".into();
    with_delegate.generic_args = vec![TypeMeta::Delegate {
        namespace: "Tests".into(),
        name: "Handler".into(),
        iid: "699a62d5-a8a5-431c-9c00-a75c70b30524".into(),
    }];
    let js = render_js::render(&project::project_delegate(
        &Default::default(),
        &with_delegate,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
    ));
    let py = common::generate_interface(
        &with_delegate,
        &HashSet::new(),
        &HashSet::from([with_delegate.name.clone()]),
    );
    assert!(
        js.contains(
            "[DynWinRtType.delegate(WinGuid.parse('699a62d5-a8a5-431c-9c00-a75c70b30524'))]).iid()"
        ),
        "{js}"
    );
    assert!(
        py.contains(
            "[DynWinRTType.delegate(WinGUID.parse('699a62d5-a8a5-431c-9c00-a75c70b30524'))]).iid()"
        ),
        "{py}"
    );
}
