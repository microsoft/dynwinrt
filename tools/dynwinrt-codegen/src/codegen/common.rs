// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Backward-compatible exports retained for external callers.

// `to_snake_case_filename` is consumed by `main.rs` via the crate's public
// `codegen::common` path, so re-export it publicly in addition to the
// `pub(crate)` glob above.
pub use super::python::naming::to_snake_case_filename;

#[cfg(test)]
mod tests {
    use crate::codegen::winrt::javascript::naming::*;
    use crate::codegen::winrt::python::naming::*;
    use crate::codegen::winrt::python::signature::*;
    use crate::codegen::winrt::python::structs::*;
    use crate::codegen::winrt::shared::imports::*;
    use crate::meta::{MethodMeta, ParamDirection, ParamMeta};
    use crate::types::TypeMeta;
    use std::collections::HashSet;
    use std::sync::LazyLock;

    fn js_context() -> &'static crate::codegen::winrt::javascript::JavaScriptProjectionContext {
        static CONTEXT: LazyLock<crate::codegen::winrt::javascript::JavaScriptProjectionContext> =
            LazyLock::new(|| {
                crate::codegen::winrt::javascript::create_javascript_projection_context([])
                    .expect("empty test projection context")
            });
        &CONTEXT
    }

    fn ts_struct_field_type(typ: &TypeMeta) -> String {
        crate::codegen::winrt::javascript::structs::ts_struct_field_type(
            js_context(),
            typ,
            &HashSet::new(),
        )
    }

    fn struct_field_getter(typ: &TypeMeta, index: usize) -> String {
        crate::codegen::winrt::javascript::structs::struct_field_getter(js_context(), typ, index)
    }

    fn struct_field_setter(typ: &TypeMeta, index: usize, value: &str) -> String {
        crate::codegen::winrt::javascript::structs::struct_field_setter(
            js_context(),
            typ,
            index,
            value,
        )
    }

    fn ts_dynwinrt_type(typ: &TypeMeta) -> String {
        crate::codegen::winrt::javascript::signature::ts_dynwinrt_type(js_context(), typ)
    }

    fn build_method_sig(method: &MethodMeta) -> String {
        crate::codegen::winrt::javascript::signature::build_method_sig(js_context(), method)
    }

    fn wrap_arg(name: &str, typ: &TypeMeta) -> String {
        crate::codegen::winrt::javascript::signature::wrap_arg(js_context(), name, typ)
    }

    fn convert_return(
        expr: &str,
        typ: Option<&TypeMeta>,
        is_async: bool,
        known: &HashSet<String>,
        deferred: &HashSet<String>,
    ) -> String {
        crate::codegen::winrt::javascript::signature::convert_return(
            js_context(),
            expr,
            typ,
            is_async,
            known,
            deferred,
        )
    }

    #[test]
    fn to_camel_case_basic() {
        assert_eq!(to_camel_case("GetValue"), "getValue");
        assert_eq!(to_camel_case("X"), "x");
        assert_eq!(to_camel_case("already"), "already");
        assert_eq!(to_camel_case(""), "");
    }

    #[test]
    fn capitalize_basic() {
        assert_eq!(capitalize("hello"), "Hello");
        assert_eq!(capitalize("H"), "H");
        assert_eq!(capitalize(""), "");
        assert_eq!(capitalize("already"), "Already");
    }

    #[test]
    fn ts_struct_field_type_mappings() {
        assert_eq!(ts_struct_field_type(&TypeMeta::Bool), "boolean");
        assert_eq!(ts_struct_field_type(&TypeMeta::String), "string");
        assert_eq!(ts_struct_field_type(&TypeMeta::Guid), "string");
        assert_eq!(ts_struct_field_type(&TypeMeta::I32), "number");
        assert_eq!(ts_struct_field_type(&TypeMeta::F64), "number");
        assert_eq!(
            ts_struct_field_type(&TypeMeta::Struct {
                namespace: "N".into(),
                name: "MyStruct".into(),
                fields: vec![],
            }),
            "MyStruct"
        );
        assert_eq!(
            ts_struct_field_type(&TypeMeta::Struct {
                namespace: "N".into(),
                name: "HResult".into(),
                fields: vec![],
            }),
            "number"
        );
    }

    #[test]
    fn struct_field_getter_expressions() {
        assert_eq!(struct_field_getter(&TypeMeta::Bool, 0), "s.getU8(0) !== 0");
        assert_eq!(struct_field_getter(&TypeMeta::I32, 2), "s.getI32(2)");
        assert_eq!(struct_field_getter(&TypeMeta::String, 1), "s.getHstring(1)");
        assert_eq!(struct_field_getter(&TypeMeta::F64, 3), "s.getF64(3)");
    }

    #[test]
    fn struct_field_setter_expressions() {
        assert_eq!(
            struct_field_setter(&TypeMeta::Bool, 0, "v"),
            "s.setU8(0, v ? 1 : 0)"
        );
        assert_eq!(
            struct_field_setter(&TypeMeta::I32, 1, "x"),
            "s.setI32(1, x)"
        );
        assert_eq!(
            struct_field_setter(&TypeMeta::String, 2, "s"),
            "s.setHstring(2, s)"
        );
    }

    #[test]
    fn ts_dynwinrt_type_primitives() {
        assert_eq!(ts_dynwinrt_type(&TypeMeta::Bool), "DynWinRtType.boolType()");
        assert_eq!(ts_dynwinrt_type(&TypeMeta::I32), "DynWinRtType.i32()");
        assert_eq!(
            ts_dynwinrt_type(&TypeMeta::String),
            "DynWinRtType.hstring()"
        );
        assert_eq!(ts_dynwinrt_type(&TypeMeta::Guid), "DynWinRtType.guidType()");
        assert_eq!(ts_dynwinrt_type(&TypeMeta::F64), "DynWinRtType.f64()");
        assert_eq!(ts_dynwinrt_type(&TypeMeta::Object), "DynWinRtType.object()");
    }

    #[test]
    fn ts_dynwinrt_type_async() {
        assert_eq!(
            ts_dynwinrt_type(&TypeMeta::AsyncAction),
            "DynWinRtType.iAsyncAction()"
        );
        assert_eq!(
            ts_dynwinrt_type(&TypeMeta::AsyncOperation(Box::new(TypeMeta::String))),
            "DynWinRtType.iAsyncOperation(DynWinRtType.hstring())"
        );
    }

    #[test]
    fn runtime_class_collection_preserves_default_interface_signature() {
        let device_information = TypeMeta::RuntimeClass {
            namespace: "Windows.Devices.Enumeration".into(),
            name: "DeviceInformation".into(),
            default_interface: Some(Box::new(TypeMeta::Interface {
                namespace: "Windows.Devices.Enumeration".into(),
                name: "IDeviceInformation".into(),
                iid: "aba0fb95-4398-489d-8e44-e6130927011f".into(),
            })),
        };
        let collection = TypeMeta::RuntimeClass {
            namespace: "Windows.Devices.Enumeration".into(),
            name: "DeviceInformationCollection".into(),
            default_interface: Some(Box::new(TypeMeta::Parameterized {
                namespace: "Windows.Foundation.Collections".into(),
                name: "IVectorView".into(),
                piid: "bbe1fa4c-b0e3-4583-baef-1f1b2e483e56".into(),
                args: vec![device_information],
            })),
        };

        assert_eq!(
            ts_dynwinrt_type(&collection),
            "DynWinRtType.runtimeClass('Windows.Devices.Enumeration.DeviceInformationCollection', DynWinRtType.parameterized(WinGuid.parse('bbe1fa4c-b0e3-4583-baef-1f1b2e483e56'), [DynWinRtType.runtimeClass('Windows.Devices.Enumeration.DeviceInformation', DynWinRtType.interface(WinGuid.parse('aba0fb95-4398-489d-8e44-e6130927011f')))]))"
        );
        assert_eq!(
            py_dynwinrt_type(&collection),
            "DynWinRTType.runtime_class('Windows.Devices.Enumeration.DeviceInformationCollection', DynWinRTType.parameterized(WinGUID.parse('bbe1fa4c-b0e3-4583-baef-1f1b2e483e56'), [DynWinRTType.runtime_class('Windows.Devices.Enumeration.DeviceInformation', DynWinRTType.interface(WinGUID.parse('aba0fb95-4398-489d-8e44-e6130927011f')))]))"
        );
    }

    #[test]
    fn ts_dynwinrt_type_array() {
        assert_eq!(
            ts_dynwinrt_type(&TypeMeta::Array(Box::new(TypeMeta::I32))),
            "DynWinRtType.arrayType(DynWinRtType.i32())"
        );
    }

    #[test]
    fn ts_dynwinrt_type_struct() {
        let s = TypeMeta::Struct {
            namespace: "N".into(),
            name: "Rect".into(),
            fields: vec![
                crate::types::FieldMeta {
                    name: "X".into(),
                    typ: TypeMeta::F32,
                },
                crate::types::FieldMeta {
                    name: "Y".into(),
                    typ: TypeMeta::F32,
                },
            ],
        };
        assert_eq!(
            ts_dynwinrt_type(&s),
            "DynWinRtType.structType('N.Rect', [DynWinRtType.f32(), DynWinRtType.f32()])"
        );
    }

    #[test]
    fn ts_dynwinrt_type_hresult_struct() {
        // HResult is exposed in WinRT metadata as a struct wrapping an i32, but
        // the runtime treats it as its own kind (WinRTValue::HResult). The
        // codegen must register methods with DynWinRtType.hresult() so the
        // value comes back as HResult — calling .toNumber() on a plain
        // WinRTValue::Struct would panic the napi binding.
        let s = TypeMeta::Struct {
            namespace: "Windows.Foundation".into(),
            name: "HResult".into(),
            fields: vec![crate::types::FieldMeta {
                name: "Value".into(),
                typ: TypeMeta::I32,
            }],
        };
        assert_eq!(ts_dynwinrt_type(&s), "DynWinRtType.hresult()");
    }

    #[test]
    fn py_dynwinrt_type_hresult_struct() {
        let s = TypeMeta::Struct {
            namespace: "Windows.Foundation".into(),
            name: "HResult".into(),
            fields: vec![crate::types::FieldMeta {
                name: "Value".into(),
                typ: TypeMeta::I32,
            }],
        };
        assert_eq!(py_dynwinrt_type(&s), "DynWinRTType.hresult()");
    }

    #[test]
    fn build_method_sig_empty() {
        let m = MethodMeta {
            name: "DoSomething".into(),
            vtable_index: 6,
            params: vec![],
            return_type: None,
            is_property_getter: false,
            is_property_setter: false,
            is_event_add: false,
            is_event_remove: false,
            ..Default::default()
        };
        assert_eq!(build_method_sig(&m), "new DynWinRtMethodSig()");
    }

    #[test]
    fn build_method_sig_with_params_and_return() {
        let m = MethodMeta {
            name: "GetValue".into(),
            vtable_index: 7,
            params: vec![ParamMeta {
                name: "key".into(),
                typ: TypeMeta::String,
                direction: ParamDirection::In,
            }],
            return_type: Some(TypeMeta::I32),
            is_property_getter: false,
            is_property_setter: false,
            is_event_add: false,
            is_event_remove: false,
            ..Default::default()
        };
        let sig = build_method_sig(&m);
        assert!(sig.contains(".addIn(DynWinRtType.hstring())"));
        assert!(sig.contains(".addOut(DynWinRtType.i32())"));
    }

    #[test]
    fn wrap_arg_types() {
        assert_eq!(wrap_arg("s", &TypeMeta::String), "DynWinRtValue.hstring(s)");
        assert_eq!(wrap_arg("b", &TypeMeta::Bool), "DynWinRtValue.boolValue(b)");
        assert_eq!(wrap_arg("n", &TypeMeta::I32), "DynWinRtValue.i32(n)");
        assert_eq!(wrap_arg("n", &TypeMeta::I64), "DynWinRtValue.i64(n)");
        assert_eq!(wrap_arg("f", &TypeMeta::F64), "DynWinRtValue.f64(f)");
        assert_eq!(
            wrap_arg("o", &TypeMeta::Object),
            "__DWRT_REF__boxOwnedObject__(toWinrtObject, DynWinRtValue, o, _v => _v)"
        );
    }

    #[test]
    fn wraps_runtime_class_inputs_with_the_expected_iid() {
        let geometry = TypeMeta::RuntimeClass {
            namespace: "Microsoft.UI.Xaml.Media".into(),
            name: "Geometry".into(),
            default_interface: Some(Box::new(TypeMeta::Interface {
                namespace: "Microsoft.UI.Xaml.Media".into(),
                name: "IGeometry".into(),
                iid: "dc102dcc-3be2-5414-8599-94b6e76ef39b".into(),
            })),
        };
        let expected_cast = "((value) => value instanceof DynWinRtValue && value.isNull() ? value : value.cast(IID_ARG_Microsoft_UI_Xaml_Media_Geometry))(_unwrap(value))";

        assert_eq!(
            wrap_arg("value", &geometry),
            format!("(value == null ? DynWinRtValue.nullValue() : {expected_cast})")
        );

        let vector = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVector".into(),
            piid: "913337e9-11a1-4345-a3a2-4e7f956e222d".into(),
            args: vec![geometry.clone()],
        };
        let expected_item = format!(
            "(_i == null ? DynWinRtValue.nullValue() : {})",
            expected_cast.replace("_unwrap(value)", "_unwrap(_i)")
        );
        assert!(wrap_arg("values", &vector).contains(&format!("map(_i => {expected_item})")));

        let array = TypeMeta::Array(Box::new(geometry));
        assert!(wrap_arg("values", &array).contains(&format!("map(_i => {expected_item})")));
    }

    #[test]
    fn runtime_class_inputs_without_a_default_iid_remain_unwrapped() {
        let opaque = TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "Opaque".into(),
            default_interface: None,
        };
        assert_eq!(
            wrap_arg("value", &opaque),
            "(value == null ? DynWinRtValue.nullValue() : _unwrap(value))"
        );
    }

    #[test]
    fn wraps_javascript_ireference_inputs() {
        let reference = |inner| TypeMeta::Parameterized {
            namespace: "Windows.Foundation".into(),
            name: "IReference".into(),
            piid: "61c17706-2d65-11e0-9ae8-d48564015472".into(),
            args: vec![inner],
        };

        assert!(
            wrap_arg("value", &reference(TypeMeta::String)).contains(
                "((_p) => { try { return DynWinRtValue.boxReference(_p, DynWinRtType.hstring()); } finally { _p.release(); } })(DynWinRtValue.hstring(value))"
            )
        );
        assert!(
            wrap_arg(
                "value",
                &reference(TypeMeta::Struct {
                    namespace: "Windows.Foundation".into(),
                    name: "Point".into(),
                    fields: vec![],
                })
            )
            .contains(
                "((_s) => { try { return _s.toValue(); } finally { _s.release(); } })(_packPoint(value))"
            )
        );
        assert!(
            wrap_arg(
                "value",
                &reference(TypeMeta::Enum {
                    namespace: "Test".into(),
                    name: "Kind".into(),
                    underlying: Box::new(TypeMeta::I32),
                    members: vec![],
                    is_flags: false,
                    doc: None,
                    deprecated: None,
                })
            )
            .contains("DynWinRtValue.enumValue(")
        );
    }

    #[test]
    fn convert_return_basic() {
        let known = HashSet::new();
        let deferred = HashSet::new();
        assert_eq!(
            convert_return("r", Some(&TypeMeta::String), false, &known, &deferred),
            "r.toString()"
        );
        assert_eq!(
            convert_return("r", Some(&TypeMeta::I32), false, &known, &deferred),
            "r.toNumber()"
        );
        assert_eq!(
            convert_return("r", Some(&TypeMeta::Bool), false, &known, &deferred),
            "r.toBool()"
        );
        assert_eq!(convert_return("r", None, false, &known, &deferred), "r");
    }

    #[test]
    fn convert_return_with_known_class() {
        let mut known = HashSet::new();
        known.insert("Uri".to_string());
        let deferred = HashSet::new();
        let rt = TypeMeta::RuntimeClass {
            namespace: "Windows.Foundation".into(),
            name: "Uri".into(),
            default_interface: Some(Box::new(TypeMeta::Interface {
                namespace: "Windows.Foundation".into(),
                name: "IUriRuntimeClass".into(),
                iid: "abc".into(),
            })),
        };
        // Refs come out as `__DWRT_REF__<name>__`; render layer rewrites.
        assert_eq!(
            convert_return("r", Some(&rt), false, &known, &deferred),
            "((v) => v.isNull() ? null : __DWRT_REF__Uri__._fromNative(v))(r)"
        );
    }

    #[test]
    fn convert_return_with_unknown_class_preserves_non_null_raw_values() {
        let rt = TypeMeta::RuntimeClass {
            namespace: "Windows.Foundation".into(),
            name: "Uri".into(),
            default_interface: Some(Box::new(TypeMeta::Interface {
                namespace: "Windows.Foundation".into(),
                name: "IUriRuntimeClass".into(),
                iid: "abc".into(),
            })),
        };

        assert_eq!(
            convert_return("r", Some(&rt), false, &HashSet::new(), &HashSet::new()),
            "((v) => v.isNull() ? null : v)(r)"
        );
    }

    #[test]
    fn forward_signatures_preserve_abi_order_while_filtering_caller_inputs() {
        let m = MethodMeta {
            name: "Test".into(),
            vtable_index: 6,
            params: vec![
                ParamMeta {
                    name: "a".into(),
                    typ: TypeMeta::I32,
                    direction: ParamDirection::In,
                },
                ParamMeta {
                    name: "b".into(),
                    typ: TypeMeta::I32,
                    direction: ParamDirection::Out,
                },
                ParamMeta {
                    name: "c".into(),
                    typ: TypeMeta::Array(Box::new(TypeMeta::U8)),
                    direction: ParamDirection::OutFill,
                },
                ParamMeta {
                    name: "d".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                },
            ],
            return_type: Some(TypeMeta::U32),
            is_property_getter: false,
            is_property_setter: false,
            is_event_add: false,
            is_event_remove: false,
            ..Default::default()
        };
        let in_params = get_in_params(&m);
        assert_eq!(
            in_params
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "c", "d"]
        );
        assert_eq!(
            build_method_sig(&m),
            concat!(
                "new DynWinRtMethodSig().addIn(DynWinRtType.i32()).addOut(DynWinRtType.i32())",
                ".addOutFill(DynWinRtType.arrayType(DynWinRtType.u8()))",
                ".addIn(DynWinRtType.hstring()).addOut(DynWinRtType.u32())"
            )
        );
        assert_eq!(
            py_build_method_sig(&m),
            concat!(
                "DynWinRTMethodSig().add_in(DynWinRTType.i32_type()).add_out(DynWinRTType.i32_type())",
                ".add_out_fill(DynWinRTType.array_type(DynWinRTType.u8_type()))",
                ".add_in(DynWinRTType.hstring()).add_out(DynWinRTType.u32_type())"
            )
        );

        let mut uncounted = m;
        uncounted.return_type = None;
        uncounted.params[1].typ = TypeMeta::U32;
        assert!(build_method_sig(&uncounted).ends_with(".withoutFillCount()"));
        assert!(py_build_method_sig(&uncounted).ends_with(".without_fill_count()"));
        uncounted.params[1..].rotate_left(1);
        assert!(build_method_sig(&uncounted).ends_with(".withoutFillCount()"));
        assert!(py_build_method_sig(&uncounted).ends_with(".without_fill_count()"));
    }

    #[test]
    fn collect_type_imports_skips_self() {
        let class = crate::meta::ClassMeta {
            name: "MyClass".into(),
            namespace: "N".into(),
            full_name: "N.MyClass".into(),
            default_interface: Some(crate::meta::InterfaceMeta {
                name: "IMyClass".into(),
                namespace: "N".into(),
                iid: "abc".into(),
                methods: vec![MethodMeta {
                    name: "GetSelf".into(),
                    vtable_index: 6,
                    params: vec![],
                    return_type: Some(TypeMeta::RuntimeClass {
                        namespace: "N".into(),
                        name: "MyClass".into(),
                        default_interface: Some(Box::new(TypeMeta::Interface {
                            namespace: "N".into(),
                            name: "IMyClass".into(),
                            iid: "def".into(),
                        })),
                    }),
                    is_property_getter: false,
                    is_property_setter: false,
                    is_event_add: false,
                    is_event_remove: false,
                    ..Default::default()
                }],
                generic_piid: None,
                generic_args: vec![],
                ..Default::default()
            }),
            required_interfaces: vec![],
            factory_interfaces: vec![],
            static_interfaces: vec![],
            has_default_constructor: false,
            ..Default::default()
        };
        let imports = collect_type_imports(&class);
        // Should not include MyClass itself
        assert!(!imports.iter().any(|r| r.name == "MyClass"));
    }

    // ------------------------------------------------------------------
    // Python-specific helper tests
    // ------------------------------------------------------------------

    #[test]
    fn to_snake_case_basic() {
        assert_eq!(to_snake_case("AbsoluteUri"), "absolute_uri");
        assert_eq!(to_snake_case("GetValue"), "get_value");
        assert_eq!(to_snake_case("createUri"), "create_uri");
        assert_eq!(to_snake_case("already"), "already");
        assert_eq!(to_snake_case(""), "");
        assert_eq!(to_snake_case("X"), "x");
        assert_eq!(to_snake_case("Port"), "port");
    }

    #[test]
    fn to_snake_case_acronyms() {
        assert_eq!(to_snake_case("IIDComponent"), "iid_component");
        assert_eq!(to_snake_case("HTMLParser"), "html_parser");
    }

    #[test]
    fn to_snake_case_reserved() {
        assert_eq!(to_snake_case("import"), "import_");
        assert_eq!(to_snake_case("class"), "class_");
        assert_eq!(to_snake_case("for"), "for_");
    }

    #[test]
    fn py_dynwinrt_type_primitives() {
        assert_eq!(
            py_dynwinrt_type(&TypeMeta::Bool),
            "DynWinRTType.bool_type()"
        );
        assert_eq!(py_dynwinrt_type(&TypeMeta::I32), "DynWinRTType.i32_type()");
        assert_eq!(
            py_dynwinrt_type(&TypeMeta::String),
            "DynWinRTType.hstring()"
        );
        assert_eq!(
            py_dynwinrt_type(&TypeMeta::Guid),
            "DynWinRTType.guid_type()"
        );
        assert_eq!(py_dynwinrt_type(&TypeMeta::F64), "DynWinRTType.f64_type()");
        assert_eq!(py_dynwinrt_type(&TypeMeta::Object), "DynWinRTType.object()");
    }

    #[test]
    fn py_dynwinrt_type_async() {
        assert_eq!(
            py_dynwinrt_type(&TypeMeta::AsyncAction),
            "DynWinRTType.i_async_action()"
        );
        assert_eq!(
            py_dynwinrt_type(&TypeMeta::AsyncOperation(Box::new(TypeMeta::String))),
            "DynWinRTType.i_async_operation(DynWinRTType.hstring())"
        );
    }

    #[test]
    fn py_wrap_arg_types() {
        let context = PythonProjectionContext::default();
        assert_eq!(
            py_wrap_arg("s", &TypeMeta::String, &context),
            "DynWinRTValue.from_hstring(s)"
        );
        assert_eq!(
            py_wrap_arg("b", &TypeMeta::Bool, &context),
            "DynWinRTValue.from_bool(b)"
        );
        assert_eq!(
            py_wrap_arg("n", &TypeMeta::I32, &context),
            "DynWinRTValue.from_i32(n)"
        );
        assert_eq!(
            py_wrap_arg("n", &TypeMeta::I64, &context),
            "DynWinRTValue.from_i64(n)"
        );
        assert_eq!(
            py_wrap_arg("f", &TypeMeta::F64, &context),
            "DynWinRTValue.from_f64(f)"
        );
    }

    #[test]
    fn wraps_python_ireference_inputs() {
        let context = PythonProjectionContext::default();
        let reference = |inner| TypeMeta::Parameterized {
            namespace: "Windows.Foundation".into(),
            name: "IReference".into(),
            piid: "61c17706-2d65-11e0-9ae8-d48564015472".into(),
            args: vec![inner],
        };

        assert!(
            py_wrap_arg("value", &reference(TypeMeta::String), &context)
                .contains("lambda value: DynWinRTValue.from_hstring(value)")
        );
        assert!(
            py_wrap_arg(
                "value",
                &reference(TypeMeta::Struct {
                    namespace: "Windows.Foundation".into(),
                    name: "Point".into(),
                    fields: vec![],
                }),
                &context
            )
            .contains("lambda value: _pack_point(value).to_value()")
        );
        assert!(
            py_wrap_arg(
                "value",
                &reference(TypeMeta::Enum {
                    namespace: "Test".into(),
                    name: "Kind".into(),
                    underlying: Box::new(TypeMeta::I32),
                    members: vec![],
                    is_flags: false,
                    doc: None,
                    deprecated: None,
                }),
                &context
            )
            .contains("lambda value: DynWinRTValue.enum_value(")
        );
    }

    #[test]
    fn py_convert_return_basic() {
        let context = PythonProjectionContext::default();
        assert_eq!(
            py_convert_return("r", Some(&TypeMeta::String), false, &context),
            "_dynwinrt_string(r)"
        );
        assert_eq!(
            py_convert_return("r", Some(&TypeMeta::I32), false, &context),
            "r.to_number()"
        );
        assert_eq!(
            py_convert_return("r", Some(&TypeMeta::U32), false, &context),
            "r.to_u32()"
        );
        assert_eq!(
            py_convert_return("r", Some(&TypeMeta::U64), false, &context),
            "r.to_u64()"
        );
        assert_eq!(
            py_convert_return("r", Some(&TypeMeta::Bool), false, &context),
            "r.to_bool()"
        );
        assert_eq!(py_convert_return("r", None, false, &context), "r");
    }

    #[test]
    fn py_convert_return_with_known_class() {
        let rt = TypeMeta::RuntimeClass {
            namespace: "Windows.Foundation".into(),
            name: "Uri".into(),
            default_interface: Some(Box::new(TypeMeta::Interface {
                namespace: "Windows.Foundation".into(),
                name: "IUriRuntimeClass".into(),
                iid: "abc".into(),
            })),
        };
        let context = PythonProjectionContext::packaged([rt.type_identity()]).unwrap();
        assert_eq!(
            py_convert_return("r", Some(&rt), false, &context),
            "(lambda value: None if value.is_null() else _dynwinrt_symbol('windows__foundation__uri', 'Uri')._from_native(value))(r)"
        );
        assert_eq!(
            py_convert_array_return("r", &rt, &context),
            "_dynwinrt_wrap_values('windows__foundation__uri', 'Uri', r.to_values())"
        );
    }

    #[test]
    fn py_convert_return_with_enum() {
        let en = TypeMeta::Enum {
            namespace: "Windows.Globalization".into(),
            name: "DayOfWeek".into(),
            underlying: Box::new(TypeMeta::I32),
            members: Vec::new(),
            is_flags: false,
            doc: None,
            deprecated: None,
        };
        assert_eq!(
            py_convert_return("r", Some(&en), false, &PythonProjectionContext::default()),
            "r.to_number()"
        );

        let context = PythonProjectionContext::packaged([en.type_identity()]).unwrap();
        assert_eq!(
            py_convert_return("r", Some(&en), false, &context),
            "_dynwinrt_enum('windows__globalization__day_of_week', 'DayOfWeek', r.to_number())"
        );
    }

    #[test]
    fn py_build_method_sig_empty() {
        let m = MethodMeta {
            name: "DoSomething".into(),
            vtable_index: 6,
            params: vec![],
            return_type: None,
            is_property_getter: false,
            is_property_setter: false,
            is_event_add: false,
            is_event_remove: false,
            ..Default::default()
        };
        assert_eq!(py_build_method_sig(&m), "DynWinRTMethodSig()");
    }

    #[test]
    fn py_build_method_sig_with_params_and_return() {
        let m = MethodMeta {
            name: "GetValue".into(),
            vtable_index: 7,
            params: vec![ParamMeta {
                name: "key".into(),
                typ: TypeMeta::String,
                direction: ParamDirection::In,
            }],
            return_type: Some(TypeMeta::I32),
            is_property_getter: false,
            is_property_setter: false,
            is_event_add: false,
            is_event_remove: false,
            ..Default::default()
        };
        let sig = py_build_method_sig(&m);
        assert!(sig.contains(".add_in(DynWinRTType.hstring())"));
        assert!(sig.contains(".add_out(DynWinRTType.i32_type())"));
    }

    #[test]
    fn py_struct_field_getter_expressions() {
        let context = PythonProjectionContext::default();
        assert_eq!(
            py_struct_field_getter(&context, &TypeMeta::Bool, 0),
            "s.get_u8(0) != 0"
        );
        assert_eq!(
            py_struct_field_getter(&context, &TypeMeta::I32, 2),
            "s.get_i32(2)"
        );
        assert_eq!(
            py_struct_field_getter(&context, &TypeMeta::String, 1),
            "s.get_hstring(1)"
        );
        assert_eq!(
            py_struct_field_getter(&context, &TypeMeta::F64, 3),
            "s.get_f64(3)"
        );
    }

    #[test]
    fn py_struct_field_setter_expressions() {
        let context = PythonProjectionContext::default();
        assert_eq!(
            py_struct_field_setter(&context, &TypeMeta::Bool, 0, "v"),
            "s.set_u8(0, 1 if v else 0)"
        );
        assert_eq!(
            py_struct_field_setter(&context, &TypeMeta::I32, 1, "x"),
            "s.set_i32(1, x)"
        );
        assert_eq!(
            py_struct_field_setter(&context, &TypeMeta::String, 2, "s_"),
            "s.set_hstring(2, s_)"
        );
    }

    #[test]
    fn py_struct_field_type_mappings() {
        let context = PythonProjectionContext::default();
        assert_eq!(py_struct_field_type(&context, &TypeMeta::Bool), "bool");
        assert_eq!(py_struct_field_type(&context, &TypeMeta::String), "str");
        assert_eq!(py_struct_field_type(&context, &TypeMeta::I32), "int");
        assert_eq!(py_struct_field_type(&context, &TypeMeta::F64), "float");
    }
}
