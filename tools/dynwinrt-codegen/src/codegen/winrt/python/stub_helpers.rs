// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Rendering helpers for Python type stubs.

use crate::codegen::winrt::shared::imports::get_in_params;
use crate::meta::{CollectionInputRole, MethodMeta};
use crate::types::{FieldMeta, TypeMeta};

use super::collections::CollectionInputContract;
use super::delegates::{py_delegate_callable_type, py_delegate_param_type};
use super::naming::{PythonProjectionContext, PythonSymbol, STRUCT_SYMBOLS, to_snake_case};
use super::native_types::{FoundationType, foundation_type};
use super::nullability::{AnnotationSurface, ElementContainer};
use super::shared::py_deprecated_decorator;
use super::structs::{py_struct_field_read_type, py_struct_field_type};
use super::type_helpers::{
    method_pydoc_with_indent, py_collection_item_type, py_factory_return_type,
    py_method_param_list, py_method_param_list_for_receiver, py_method_return_type,
    py_param_type_safe, py_property_type,
};
use crate::codegen::winrt::shared::imports::ireference_inner_type;

pub(super) use super::naming::{format_py_type_import, py_struct_export_names};

pub(super) fn generate_struct_stub_imports_filtered(
    context: &PythonProjectionContext,
    structs: &[TypeMeta],
    used: &std::collections::HashSet<&str>,
) -> String {
    let lines = structs
        .iter()
        .filter_map(|typ| {
            let TypeMeta::Struct { .. } = typ else {
                return None;
            };
            let names = STRUCT_SYMBOLS[..4]
                .iter()
                .copied()
                .filter(|role| *role != PythonSymbol::Type || foundation_type(typ).is_none())
                .map(|role| context.symbol_import(&typ.type_identity(), role))
                .collect::<Vec<_>>();
            Some(format!(
                "from .{} import {}  # noqa: F401\n",
                context.implementation_module_for_type(typ),
                names.join(", ")
            ))
        })
        .collect::<Vec<_>>();
    super::generator::imports::filter_relative_import_lines(context, lines, used).concat()
}

pub(super) fn emit_struct_stub(context: &PythonProjectionContext, s: &TypeMeta) -> String {
    let pack = context.struct_symbol(s, PythonSymbol::Pack);
    let unpack = context.struct_symbol(s, PythonSymbol::Unpack);
    let type_constant = context.struct_symbol(s, PythonSymbol::TypeConstant);
    if let Some(kind) = foundation_type(s) {
        let native_type = match kind {
            FoundationType::DateTime => "datetime",
            FoundationType::TimeSpan => "timedelta",
        };
        return format!(
            "\ndef {unpack}(v: DynWinRTValue) -> {native_type}: ...\n\
             {type_constant}: 'DynWinRTType'\n\
             def {pack}(v: {native_type}) -> DynWinRTStruct: ...\n"
        );
    }

    let TypeMeta::Struct { fields, .. } = s else {
        return String::new();
    };
    let name = context.struct_symbol(s, PythonSymbol::Type);
    let mut out = String::new();
    let field_names: Vec<String> = fields.iter().map(|f| to_snake_case(&f.name)).collect();
    let slot_names = fields.iter().map(py_struct_slot_name).collect::<Vec<_>>();

    out.push_str(&format!("\nclass {}:\n", name));
    out.push_str(&format!(
        "    __slots__ = {}\n",
        py_string_tuple_literal(&slot_names)
    ));
    out.push_str(&format!(
        "    __match_args__ = {}\n",
        py_string_tuple_literal(&field_names)
    ));
    if fields.is_empty() {
        out.push_str("    def __init__(self) -> None: ...\n");
    } else {
        let init_params: Vec<String> = fields
            .iter()
            .map(|f| {
                format!(
                    "{}: {} = ...",
                    to_snake_case(&f.name),
                    py_struct_field_stub_type(context, &f.typ)
                )
            })
            .collect();
        out.push_str(&format!(
            "    def __init__(self, {}) -> None: ...\n",
            init_params.join(", ")
        ));
        for f in fields {
            let snake = to_snake_case(&f.name);
            if ireference_inner_type(&f.typ).is_some() {
                out.push_str(&format!(
                    "    @property\n\
                     \x20   def {snake}(self) -> {read_type}: ...\n\
                     \x20   @{snake}.setter\n\
                     \x20   def {snake}(self, value: {write_type}) -> None: ...\n",
                    read_type = py_struct_field_read_type(context, &f.typ),
                    write_type = py_struct_field_type(context, &f.typ),
                ));
            } else {
                out.push_str(&format!(
                    "    {}: {}\n",
                    snake,
                    py_struct_field_stub_type(context, &f.typ)
                ));
            }
        }
    }
    out.push_str("    def __eq__(self, other: object) -> bool: ...\n");
    out.push_str("    def __repr__(self) -> str: ...\n");
    if fields.is_empty() {
        out.push_str("    def __replace__(self, /) -> Self: ...\n");
    } else {
        let receiver = if field_names.iter().any(|field| field == "self") {
            "__self"
        } else {
            "self"
        };
        let replace_params: Vec<String> = fields
            .iter()
            .map(|f| {
                format!(
                    "{}: {} = ...",
                    to_snake_case(&f.name),
                    py_struct_field_stub_type(context, &f.typ)
                )
            })
            .collect();
        out.push_str(&format!(
            "    def __replace__({receiver}, /, *, {}) -> Self: ...\n",
            replace_params.join(", ")
        ));
    }
    out.push('\n');

    out.push_str(&format!("def {unpack}(v: DynWinRTValue) -> {name}: ...\n",));
    out.push_str(&format!("{type_constant}: 'DynWinRTType'\n"));
    out.push_str(&format!("def {pack}(v: {name}) -> DynWinRTStruct: ...\n",));
    out
}

fn py_struct_slot_name(field: &FieldMeta) -> String {
    let snake = to_snake_case(&field.name);
    if ireference_inner_type(&field.typ).is_some() {
        format!("_{snake}")
    } else {
        snake
    }
}

fn py_string_tuple_literal(values: &[String]) -> String {
    match values {
        [] => "()".to_string(),
        [value] => format!("('{value}',)"),
        _ => format!(
            "({})",
            values
                .iter()
                .map(|value| format!("'{value}'"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub(super) fn py_struct_field_stub_type(
    context: &PythonProjectionContext,
    typ: &TypeMeta,
) -> String {
    if ireference_inner_type(typ).is_some() {
        return py_struct_field_type(context, typ);
    }

    match typ {
        TypeMeta::Bool => "bool".to_string(),
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::I64
        | TypeMeta::U64 => "int".to_string(),
        TypeMeta::Enum { .. } => format!("'{}'", context.reference_name_for_type(typ)),
        TypeMeta::Char16 => "str".to_string(),
        TypeMeta::F32 | TypeMeta::F64 => "float".to_string(),
        TypeMeta::String => "str".to_string(),
        TypeMeta::Guid => "UUID".to_string(),
        TypeMeta::Struct { name, .. } if name == "HResult" => "int".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => "datetime".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => "timedelta".to_string(),
        TypeMeta::Struct { .. } => format!("'{}'", context.reference_name_for_type(typ)),
        _ => "object".to_string(),
    }
}

pub(super) fn emit_method_stub(
    method: &MethodMeta,
    context: &PythonProjectionContext,
    indent_spaces: usize,
    event_has_remove: bool,
    property_has_getter: bool,
    overrides_mutable_sequence: bool,
    input_contract: CollectionInputContract,
) -> String {
    emit_method_stub_named(
        method,
        context,
        indent_spaces,
        None,
        event_has_remove,
        property_has_getter,
        overrides_mutable_sequence,
        input_contract,
    )
}

fn emit_documented_stub(out: &mut String, indent: &str, signature: &str, doc: &str, suffix: &str) {
    if doc.is_empty() {
        out.push_str(&format!("{indent}{signature}: ...{suffix}\n"));
    } else {
        out.push_str(&format!("{indent}{signature}:{suffix}\n"));
        out.push_str(doc);
        out.push_str(&format!("{indent}    ...\n"));
    }
}

pub(super) fn emit_method_stub_named(
    method: &MethodMeta,
    context: &PythonProjectionContext,
    indent_spaces: usize,
    name_override: Option<&str>,
    event_has_remove: bool,
    property_has_getter: bool,
    overrides_mutable_sequence: bool,
    input_contract: CollectionInputContract,
) -> String {
    let indent = " ".repeat(indent_spaces);
    let in_params = get_in_params(method);
    let return_type = method.return_type.as_ref();

    let is_delegate_type =
        |typ: Option<&TypeMeta>| -> bool { typ.is_some_and(|typ| context.is_known_delegate(typ)) };

    let mut out = String::new();
    let body_indent = format!("{indent}    ");
    let doc = method_pydoc_with_indent(method, &in_params, &body_indent);
    let dep = py_deprecated_decorator(context, &indent, method.deprecated.as_deref(), None);

    // Events
    if method.is_event_add {
        let suffix = method.name.strip_prefix("add_").unwrap_or(&method.name);
        let event_name = to_snake_case(suffix);
        // on_/subscribe_ also accept native delegates; once_ requires a callable.
        let delegate_typ = in_params.first().map(|p| &p.typ);
        let (input_sig, callable_sig) = match delegate_typ {
            Some(typ) => (
                py_delegate_param_type(typ, context),
                py_delegate_callable_type(typ, context),
            ),
            None => (
                "Callable[..., object] | 'DynWinRTValue | DynWinRtDelegate'".to_string(),
                "Callable[..., object]".to_string(),
            ),
        };
        out.push_str(&dep);
        emit_documented_stub(
            &mut out,
            &indent,
            &format!(
                "def on_{}(self, callback: {}) -> 'DynWinRTValue'",
                event_name, input_sig
            ),
            &doc,
            "",
        );
        if event_has_remove {
            out.push_str(&dep);
            out.push_str(&format!(
                "{indent}def subscribe_{}(self, callback: {}) -> Callable[[], None]: ...\n",
                event_name, input_sig
            ));
            out.push_str(&dep);
            out.push_str(&format!(
                "{indent}def once_{}(self, callback: {}) -> Callable[[], None]: ...\n",
                event_name, callable_sig
            ));
        }
        return out;
    }
    if method.is_event_remove {
        let event_name = to_snake_case(method.name.strip_prefix("remove_").unwrap_or(&method.name));
        out.push_str(&dep);
        emit_documented_stub(
            &mut out,
            &indent,
            &format!(
                "def off_{}(self, token: 'DynWinRTValue') -> None",
                event_name
            ),
            &doc,
            "",
        );
        return out;
    }

    if method.is_property_getter && in_params.is_empty() {
        let prop_name = to_snake_case(method.name.strip_prefix("get_").unwrap_or(&method.name));
        let py_return = return_type
            .map(|typ| py_property_type(method, typ, AnnotationSurface::Stub, context))
            .unwrap_or_else(|| "None".to_string());
        out.push_str(&format!("{indent}@builtins.property\n"));
        out.push_str(&dep);
        emit_documented_stub(
            &mut out,
            &indent,
            &format!("def {}(self) -> {}", prop_name, py_return),
            &doc,
            "",
        );
    } else if method.is_property_setter {
        let prop_name = to_snake_case(method.name.strip_prefix("put_").unwrap_or(&method.name));
        let param_type = in_params
            .first()
            .map(|p| {
                if is_delegate_type(Some(&p.typ)) {
                    super::delegates::py_delegate_param_type(&p.typ, context)
                } else {
                    py_param_type_safe(&p.typ, context)
                }
            })
            .unwrap_or_else(|| "object".to_string());
        if property_has_getter {
            out.push_str(&format!("{indent}@{}.setter\n", prop_name));
            out.push_str(&dep);
            emit_documented_stub(
                &mut out,
                &indent,
                &format!("def {}(self, value: {}) -> None", prop_name, param_type),
                &doc,
                "",
            );
        } else {
            out.push_str(&dep);
            emit_documented_stub(
                &mut out,
                &indent,
                &format!("def set_{}(self, value: {}) -> None", prop_name, param_type),
                &doc,
                "",
            );
        }
    } else {
        let py_params = py_method_param_list_for_receiver(method, context, input_contract);
        let py_return = match (
            input_contract.is_non_null_json(),
            method.raw_name.as_str(),
            return_type,
        ) {
            (true, "GetAt", Some(typ))
                if super::collections::non_null_json_input(CollectionInputRole::Element, typ)
                    .is_some() =>
            {
                py_param_type_safe(typ, context)
            }
            (true, "Lookup", Some(typ))
                if super::collections::non_null_json_input(CollectionInputRole::Value, typ)
                    .is_some() =>
            {
                py_param_type_safe(typ, context)
            }
            _ => py_method_return_type(method, AnnotationSurface::Stub, context),
        };
        let method_name = name_override
            .map(str::to_string)
            .unwrap_or_else(|| to_snake_case(&method.name));
        let self_and_params = if py_params.is_empty() {
            "self".to_string()
        } else {
            format!("self, {}", py_params)
        };
        // `append` takes the projected input annotation, while the
        // MutableSequence base reads elements back as `T | None`: WinRT
        // vectors may reject null on mutation, yet anyone can store null in
        // them. Empty structural protocols can make mypy consider the
        // override compatible.
        let override_ignore = if overrides_mutable_sequence
            && !input_contract.is_non_null_json()
            && method_name == "append"
            && in_params.first().is_some_and(|param| {
                py_param_type_safe(&param.typ, context)
                    != py_collection_item_type(
                        &param.typ,
                        ElementContainer::Mutable,
                        AnnotationSurface::Stub,
                        context,
                    )
            }) {
            "  # type: ignore[override, unused-ignore]"
        } else {
            ""
        };
        out.push_str(&dep);
        emit_documented_stub(
            &mut out,
            &indent,
            &format!("def {}({}) -> {}", method_name, self_and_params, py_return),
            &doc,
            override_ignore,
        );
    }

    out
}

pub(super) fn emit_static_method_stub(
    class_name: &str,
    method: &MethodMeta,
    context: &PythonProjectionContext,
    is_factory: bool,
) -> String {
    emit_static_method_stub_named(class_name, method, context, is_factory, None)
}

pub(super) fn emit_static_method_stub_named(
    class_name: &str,
    method: &MethodMeta,
    context: &PythonProjectionContext,
    is_factory: bool,
    name_override: Option<&str>,
) -> String {
    let in_params = get_in_params(method);
    let py_params = py_method_param_list(method, context);

    let py_return = if is_factory {
        py_factory_return_type(class_name, method, AnnotationSurface::Stub, context)
    } else {
        py_method_return_type(method, AnnotationSurface::Stub, context)
    };

    let mut out = String::new();
    let doc = method_pydoc_with_indent(method, &in_params, "        ");
    let dep = py_deprecated_decorator(context, "    ", method.deprecated.as_deref(), None);

    if is_factory || !method.is_property_getter || !in_params.is_empty() {
        let method_name = name_override
            .map(str::to_string)
            .unwrap_or_else(|| to_snake_case(&method.name));
        out.push_str("    @staticmethod\n");
        out.push_str(&dep);
        if py_params.is_empty() {
            emit_documented_stub(
                &mut out,
                "    ",
                &format!("def {}() -> {}", method_name, py_return),
                &doc,
                "",
            );
        } else {
            emit_documented_stub(
                &mut out,
                "    ",
                &format!("def {}({}) -> {}", method_name, py_params, py_return),
                &doc,
                "",
            );
        }
    } else {
        let prop_name = to_snake_case(method.name.strip_prefix("get_").unwrap_or(&method.name));
        out.push_str("    @classmethod\n");
        out.push_str(&dep);
        emit_documented_stub(
            &mut out,
            "    ",
            &format!("def get_{}(cls) -> {}", prop_name, py_return),
            &doc,
            "",
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{ParamDirection, ParamMeta};

    fn event_add() -> MethodMeta {
        MethodMeta {
            name: "add_Changed".into(),
            raw_name: "add_Changed".into(),
            params: vec![ParamMeta {
                name: "handler".into(),
                typ: TypeMeta::Parameterized {
                    namespace: "Windows.Foundation".into(),
                    name: "EventHandler`1".into(),
                    piid: "11111111-1111-1111-1111-111111111111".into(),
                    args: vec![TypeMeta::Object],
                },
                direction: ParamDirection::In,
            }],
            is_event_add: true,
            ..Default::default()
        }
    }

    #[test]
    fn paired_event_stubs_preserve_token_api_and_add_helpers() {
        let code = emit_method_stub(
            &event_add(),
            &PythonProjectionContext::default(),
            4,
            true,
            true,
            false,
            CollectionInputContract::General,
        );
        assert!(code.contains("def on_changed("));
        assert!(code.contains("-> 'DynWinRTValue': ..."));
        assert!(code.contains("def subscribe_changed("));
        assert!(code.contains("def once_changed("));
    }

    #[test]
    fn add_only_event_stub_does_not_advertise_unavailable_helpers() {
        let code = emit_method_stub(
            &event_add(),
            &PythonProjectionContext::default(),
            4,
            false,
            true,
            false,
            CollectionInputContract::General,
        );
        assert!(code.contains("def on_changed("));
        assert!(!code.contains("subscribe_changed"));
        assert!(!code.contains("once_changed"));
    }

    #[test]
    fn append_ignores_only_nullable_reference_override_mismatches() {
        let append = |typ| MethodMeta {
            name: "Append".into(),
            raw_name: "Append".into(),
            params: vec![ParamMeta {
                name: "value".into(),
                typ,
                direction: ParamDirection::In,
            }],
            ..Default::default()
        };
        let reference_type = TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "Widget".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
        };
        let context =
            PythonProjectionContext::standalone([reference_type.type_identity()]).unwrap();
        let reference = emit_method_stub(
            &append(reference_type),
            &context,
            4,
            false,
            true,
            true,
            CollectionInputContract::General,
        );
        let scalar = emit_method_stub(
            &append(TypeMeta::I32),
            &PythonProjectionContext::default(),
            4,
            false,
            true,
            true,
            CollectionInputContract::General,
        );

        assert!(reference.contains("type: ignore[override, unused-ignore]"));
        assert!(!scalar.contains("type: ignore[override"));
    }

    #[test]
    fn ambiguous_enum_struct_fields_use_semantic_reference_aliases() {
        let enumeration = |namespace: &str| TypeMeta::Enum {
            namespace: namespace.into(),
            name: "Mode".into(),
            underlying: Box::new(TypeMeta::I32),
            members: vec![],
            is_flags: false,
            doc: None,
            deprecated: None,
        };
        let left = enumeration("Example.Left");
        let right = enumeration("Example.Right");
        let context =
            PythonProjectionContext::packaged([left.type_identity(), right.type_identity()])
                .unwrap();

        assert_eq!(
            py_struct_field_stub_type(&context, &left),
            "'Example_Left_Mode_enum'"
        );
        assert_eq!(
            py_struct_field_read_type(&context, &right),
            "'Example_Right_Mode_enum'"
        );
    }
}
