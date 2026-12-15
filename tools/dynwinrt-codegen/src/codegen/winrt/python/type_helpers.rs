// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python type annotations and method documentation helpers.

use crate::codegen::winrt::shared::docs::{DocText, find_param_doc};
use crate::codegen::winrt::shared::imports::{
    fill_array_uses_retval_count, ireference_inner_type, method_abi_output_count,
};
use crate::meta::{CollectionInputRole, MethodMeta};
use crate::types::TypeMeta;

use super::collections::{
    CollectionInputContract, CollectionKind, abc_name, is_mapping_input, type_kind,
};
use super::docs::format_pydoc;
use super::naming::to_snake_case;
use super::naming::{PythonProjectionContext, PythonSupportSymbol, PythonSymbol};
use super::native_types::{FoundationType, foundation_type};
use super::nullability::{
    AnnotationSurface, ElementContainer, OutputPosition, OutputSite, may_project_none,
    output_admits_none,
};

/// Build the Python docstring for a method body. Uses snake_case param display
/// names (matching the generated signature). Returns an empty string when no
/// doc fields are populated, preserving byte-identity for metadata without
/// sibling .xml files.
pub(super) fn method_pydoc(method: &MethodMeta, in_params: &[&crate::meta::ParamMeta]) -> String {
    method_pydoc_with_indent(method, in_params, "        ")
}

pub(super) fn method_pydoc_with_indent(
    method: &MethodMeta,
    in_params: &[&crate::meta::ParamMeta],
    indent: &str,
) -> String {
    if method.doc.is_none()
        && method.deprecated.is_none()
        && method.returns_doc.is_none()
        && method.param_docs.is_empty()
    {
        return String::new();
    }
    let params_snake: Vec<(String, &str)> = in_params
        .iter()
        .filter_map(|p| {
            find_param_doc(&method.param_docs, &p.name).map(|d| (to_snake_case(&p.name), d))
        })
        .collect();
    let params_refs: Vec<(&str, &str)> =
        params_snake.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    let doc = DocText {
        summary: method.doc.as_deref(),
        deprecated: method.deprecated.as_deref(),
        returns: method.returns_doc.as_deref(),
        params: params_refs,
    };
    format_pydoc(&doc, indent)
}

// ======================================================================
// Python type annotation helpers
// ======================================================================

pub(crate) fn py_optional_type(typ: String) -> String {
    let unquoted = unquoted(&typ);
    if unquoted.split('|').any(|part| part.trim() == "None") {
        return unquoted.to_string();
    }
    format!("{} | None", unquoted)
}

pub(super) fn unquoted(typ: &str) -> &str {
    typ.strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .unwrap_or(typ)
}

fn py_param_type(typ: &TypeMeta, context: &PythonProjectionContext) -> String {
    if context.is_delegate_type(typ) {
        return if context.is_callable_delegate(typ) {
            format!(
                "'{} | DynWinRTValue'",
                context.delegate_helper_name(typ, "delegate-callable", "Callable")
            )
        } else {
            "'DynWinRTValue'".to_string()
        };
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
        TypeMeta::F32 | TypeMeta::F64 => "float".to_string(),
        TypeMeta::String => "str".to_string(),
        TypeMeta::Char16 => "str".to_string(),
        TypeMeta::Guid => "UUID".to_string(),
        TypeMeta::RuntimeClass { .. } => {
            format!(
                "'{}'",
                context.symbol_reference(&typ.type_identity(), PythonSymbol::Like)
            )
        }
        TypeMeta::Interface { .. }
            if super::collections::is_property_set_type(typ) && context.is_known_type(typ) =>
        {
            format!("'{}Like'", context.reference_name_for_type(typ))
        }
        TypeMeta::Enum { .. } | TypeMeta::Interface { .. } => {
            format!("'{}'", context.reference_name_for_type(typ))
        }
        TypeMeta::Parameterized { .. }
            if super::collections::is_observable_map_type(typ) && context.is_known_type(typ) =>
        {
            format!("'{}Like'", context.reference_name_for_type(typ))
        }
        TypeMeta::Parameterized { .. } => {
            format!("'{}'", context.reference_name_for_type(typ))
        }
        TypeMeta::Array(inner) => py_array_param_type(inner, context),
        TypeMeta::Object => context
            .support_symbol_reference(PythonSupportSymbol::ObjectInputValue)
            .to_string(),
        TypeMeta::Delegate { .. } => "'DynWinRTValue'".to_string(),
        TypeMeta::Struct { name, .. } if name == "HResult" => "int".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => "datetime".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => "timedelta".to_string(),
        TypeMeta::Struct { .. } => format!("'{}'", context.reference_name_for_type(typ)),
        _ => "object".to_string(),
    }
}

pub(crate) fn py_param_type_safe(typ: &TypeMeta, context: &PythonProjectionContext) -> String {
    if let Some(inner) = ireference_inner_type(typ) {
        let native = py_optional_type(py_return_type_safe(Some(inner), context));
        let wrapper = context.reference_name_for_type(typ);
        return format!("{} | {}", native, wrapper);
    }

    if let Some(annotation) = py_collection_param_type(typ, context) {
        return annotation;
    }
    if let TypeMeta::Array(inner) = typ {
        return py_array_param_type(inner, context);
    }

    match typ {
        TypeMeta::RuntimeClass { name, .. }
        | TypeMeta::Enum { name, .. }
        | TypeMeta::Interface { name, .. }
            if !context.is_known_type(typ) =>
        {
            "'DynWinRTValue'".to_string()
        }
        _ => py_param_type(typ, context),
    }
}

pub(super) fn py_collection_input_type(
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    let input = py_param_type_safe(typ, context);
    if matches!(typ, TypeMeta::Object) {
        return input;
    }
    // Keep the existing nullable ABC contract; only widen its projected inputs.
    if may_project_none(typ) {
        py_optional_type(input)
    } else {
        input
    }
}

/// Input annotation for an element/value position of a mutable collection.
/// `ReplaceAll` is array-shaped, so nullable reference elements belong inside
/// its `Sequence[...]` rather than on the array parameter itself.
pub(super) fn py_collection_contract_input_type(
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    if let TypeMeta::Array(inner) = typ {
        return py_array_param_type(inner, context);
    }
    py_collection_input_type(typ, context)
}

// ======================================================================
// Output annotations
//
// Rendering and nullability are separate layers: the `spell_*` functions
// produce the non-null type expression for a position, and
// `nullability::output_admits_none` alone decides whether `| None` is added.
// ======================================================================

/// Spelling rules of the rendering layer. They predate the nullability policy
/// and are preserved byte-for-byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spelling {
    /// Method, out and property results: delegates are raw `DynWinRTValue`
    /// handles, also inside async results and arrays.
    Member,
    /// A standalone value, such as the item type of a collection class.
    Value,
    /// An element of a returned collection or array: nested generics are
    /// named by their projected class.
    Element,
}

impl Spelling {
    fn at(position: OutputPosition) -> Self {
        match position {
            OutputPosition::CollectionElement | OutputPosition::CallbackParam => Self::Value,
            OutputPosition::Return
            | OutputPosition::OutParam
            | OutputPosition::Property
            | OutputPosition::AsyncResult
            | OutputPosition::AsyncProgress
            | OutputPosition::Activation => Self::Member,
        }
    }
}

/// Renders the annotation of a value the consumer receives at `site`.
///
/// Nullability never changes how the base type is spelled: a value that may
/// project as `None` renders the same unquoted expression with or without
/// ` | None`.
pub(crate) fn py_output_annotation(
    typ: &TypeMeta,
    site: OutputSite,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    render_output(typ, Spelling::at(site.position), site, surface, context)
}

/// Callback parameters keep their projected nominal wrapper types so the
/// callable describes the object actually delivered at runtime. Nullability
/// still comes exclusively from the central output policy.
pub(crate) fn py_callback_param_type(typ: &TypeMeta, context: &PythonProjectionContext) -> String {
    let site = OutputSite::of(OutputPosition::CallbackParam);
    let base = callback_param_base(typ, site, context);
    if matches!(typ, TypeMeta::Object) && !context.raw_object_returns() {
        return unquoted(&base).to_string();
    }
    if may_project_none(typ) && output_admits_none(typ, site, AnnotationSurface::Stub, context) {
        py_optional_type(base)
    } else {
        base
    }
}

fn callback_param_base(
    typ: &TypeMeta,
    site: OutputSite,
    context: &PythonProjectionContext,
) -> String {
    if context.is_delegate_type(typ) {
        return "DynWinRTValue".to_string();
    }
    if let TypeMeta::Array(inner) = typ
        && context.is_delegate_type(inner)
    {
        return "list[DynWinRTValue | None]".to_string();
    }
    if let Some(inner) = ireference_inner_type(typ) {
        return callback_param_base(inner, site, context);
    }
    if matches!(typ, TypeMeta::Parameterized { .. }) {
        return format!("'{}'", context.reference_name_for_type(typ));
    }
    spell_member(typ, site, AnnotationSurface::Stub, context)
}

fn py_delegate_output_type(typ: &TypeMeta, context: &PythonProjectionContext) -> String {
    if context.is_callable_delegate(typ) {
        format!(
            "'{}'",
            context.delegate_helper_name(typ, "delegate-callable", "Callable")
        )
    } else {
        "DynWinRTValue".to_string()
    }
}

fn render_output(
    typ: &TypeMeta,
    spelling: Spelling,
    site: OutputSite,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    let base = match spelling {
        Spelling::Member => spell_member(typ, site, surface, context),
        Spelling::Value => spell_value(typ, site, surface, context),
        Spelling::Element => py_native_element_type(typ, context),
    };
    if matches!(typ, TypeMeta::Object) && !context.raw_object_returns() {
        return unquoted(&base).to_string();
    }
    if !may_project_none(typ) {
        return base;
    }
    if output_admits_none(typ, site, surface, context) {
        py_optional_type(base)
    } else {
        unquoted(&base).to_string()
    }
}

fn spell_member(
    typ: &TypeMeta,
    site: OutputSite,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    if context.is_delegate_type(typ) {
        return py_delegate_output_type(typ, context);
    }
    let nested = |typ: &TypeMeta, position: OutputPosition| {
        render_output(
            typ,
            Spelling::Member,
            site.nested(position),
            surface,
            context,
        )
    };
    match typ {
        TypeMeta::Array(inner) if context.is_delegate_type(inner) => format!(
            "list[{}]",
            render_output(
                inner,
                Spelling::Member,
                array_element(site),
                surface,
                context
            )
        ),
        TypeMeta::AsyncOperation(result) => {
            format!(
                "WinRTCoroutine[{}]",
                nested(result, OutputPosition::AsyncResult)
            )
        }
        TypeMeta::AsyncOperationWithProgress(result, progress) => format!(
            "WinRTCoroutineWithProgress[{}, {}]",
            nested(result, OutputPosition::AsyncResult),
            nested(progress, OutputPosition::AsyncProgress)
        ),
        TypeMeta::AsyncActionWithProgress(progress) => format!(
            "WinRTCoroutineWithProgress[None, {}]",
            nested(progress, OutputPosition::AsyncProgress)
        ),
        _ => spell_value(typ, site, surface, context),
    }
}

fn spell_value(
    typ: &TypeMeta,
    site: OutputSite,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    if context.is_delegate_type(typ) {
        return py_delegate_output_type(typ, context);
    }
    if let Some(inner) = ireference_inner_type(typ) {
        return render_output(inner, Spelling::Value, site, surface, context);
    }
    if let Some(collection) = spell_collection(typ, site, surface, context) {
        return collection;
    }
    let nested = |typ: &TypeMeta, spelling: Spelling, position: OutputPosition| {
        render_output(typ, spelling, site.nested(position), surface, context)
    };
    match typ {
        TypeMeta::AsyncAction => "WinRTCoroutine[None]".to_string(),
        TypeMeta::AsyncOperation(result) => format!(
            "WinRTCoroutine[{}]",
            nested(result, Spelling::Value, OutputPosition::AsyncResult)
        ),
        TypeMeta::AsyncActionWithProgress(progress) => format!(
            "WinRTCoroutineWithProgress[None, {}]",
            nested(progress, Spelling::Value, OutputPosition::AsyncProgress)
        ),
        TypeMeta::AsyncOperationWithProgress(result, progress) => format!(
            "WinRTCoroutineWithProgress[{}, {}]",
            nested(result, Spelling::Value, OutputPosition::AsyncResult),
            nested(progress, Spelling::Value, OutputPosition::AsyncProgress)
        ),
        TypeMeta::Enum { .. } if !context.is_known_type(typ) => "int".to_string(),
        TypeMeta::RuntimeClass { .. } | TypeMeta::Interface { .. }
            if !context.is_known_type(typ) =>
        {
            "DynWinRTValue".to_string()
        }
        TypeMeta::Array(inner) if matches!(inner.as_ref(), TypeMeta::U8) => "bytes".to_string(),
        TypeMeta::Array(inner) => format!(
            "list[{}]",
            render_output(
                inner,
                Spelling::Element,
                array_element(site),
                surface,
                context
            )
        ),
        TypeMeta::String | TypeMeta::Char16 => "str".to_string(),
        TypeMeta::Guid => "UUID".to_string(),
        TypeMeta::Bool => "bool".to_string(),
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::I64
        | TypeMeta::U64 => "int".to_string(),
        TypeMeta::F32 | TypeMeta::F64 => "float".to_string(),
        TypeMeta::RuntimeClass { .. }
        | TypeMeta::Enum { .. }
        | TypeMeta::Interface { .. }
        | TypeMeta::Parameterized { .. } => {
            format!("'{}'", context.reference_name_for_type(typ))
        }
        TypeMeta::Object if !context.raw_object_returns() => context
            .support_symbol_reference(PythonSupportSymbol::ObjectReturn)
            .to_string(),
        TypeMeta::Object | TypeMeta::Delegate { .. } => "'DynWinRTValue'".to_string(),
        TypeMeta::Struct { name, .. } if name == "HResult" => "int".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => "datetime".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => "timedelta".to_string(),
        TypeMeta::Struct { .. } => format!("'{}'", context.reference_name_for_type(typ)),
    }
}

fn spell_collection(
    typ: &TypeMeta,
    site: OutputSite,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> Option<String> {
    let TypeMeta::Parameterized { args, .. } = typ else {
        return None;
    };
    let kind = type_kind(typ)?;
    let abc = abc_name(kind)?;
    let element = site.element_in(ElementContainer::of(kind));
    let elements = args
        .iter()
        .enumerate()
        .map(|(index, arg)| {
            let argument_site = if index == 0
                && matches!(
                    kind,
                    CollectionKind::Mapping | CollectionKind::MutableMapping
                ) {
                site.element_in(ElementContainer::MapKey)
            } else {
                element
            };
            let spelling = if ireference_inner_type(arg).is_some() {
                Spelling::Value
            } else {
                Spelling::Element
            };
            render_output(arg, spelling, argument_site, surface, context)
        })
        .collect::<Vec<_>>();
    Some(format!("{abc}[{}]", elements.join(", ")))
}

/// The elements of an array filled by a member that reads collection
/// elements (`get_many`) follow that collection; other arrays preserve their
/// own nullable reference slots.
fn array_element(site: OutputSite) -> OutputSite {
    site.element_in(site.container.unwrap_or(ElementContainer::Array))
}

/// Pessimistic rendering for callers outside the output policy (callback
/// parameters and the `IReference<T>` input arm): every value that may
/// project as `None` admits it, as on the runtime surface.
pub(crate) fn py_return_type_safe(
    typ: Option<&TypeMeta>,
    context: &PythonProjectionContext,
) -> String {
    typ.map(|typ| {
        render_output(
            typ,
            Spelling::Value,
            OutputSite::of(OutputPosition::CallbackParam),
            AnnotationSurface::Runtime,
            context,
        )
    })
    .unwrap_or_else(|| "None".to_string())
}

/// Annotation of the value read by a property getter.
pub(super) fn py_property_type(
    getter: &MethodMeta,
    typ: &TypeMeta,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    py_output_annotation(
        typ,
        OutputSite::for_method(getter, OutputPosition::Property),
        surface,
        context,
    )
}

/// Item, key or value type of a projected collection held by `container`.
pub(super) fn py_collection_item_type(
    typ: &TypeMeta,
    container: ElementContainer,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    py_output_annotation(typ, OutputSite::element_of(container), surface, context)
}

/// Key type of a projected map. WinRT maps reject null keys even when their
/// key ABI type is a reference.
pub(super) fn py_collection_key_type(
    typ: &TypeMeta,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    py_output_annotation(
        typ,
        OutputSite::element_of(ElementContainer::MapKey),
        surface,
        context,
    )
}

/// `Sequence[T]` / `Mapping[K, V]` base of a projected collection of `kind`.
pub(super) fn py_collection_base_type(
    kind: CollectionKind,
    args: &[TypeMeta],
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> Option<String> {
    let abc = abc_name(kind)?;
    let item = |typ| py_collection_item_type(typ, ElementContainer::of(kind), surface, context);
    match args {
        [element] => Some(format!("{abc}[{}]", item(element))),
        [key, value] => Some(format!(
            "{abc}[{}, {}]",
            py_collection_key_type(key, surface, context),
            item(value)
        )),
        _ => None,
    }
}

/// Result annotation of an activation factory creating `class_name`.
pub(super) fn py_factory_return_type(
    class_name: &str,
    method: &MethodMeta,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    let instance = |typ: &TypeMeta| {
        let instance = format!("'{class_name}'");
        let site = OutputSite::for_method(method, OutputPosition::Activation);
        if output_admits_none(typ, site, surface, context) {
            py_optional_type(instance)
        } else {
            instance
        }
    };
    let progress = |typ: &TypeMeta| {
        render_output(
            typ,
            Spelling::Value,
            OutputSite::for_method(method, OutputPosition::AsyncProgress),
            surface,
            context,
        )
    };
    match method.return_type.as_ref() {
        None => format!("'{class_name}'"),
        Some(TypeMeta::AsyncAction) => "WinRTCoroutine[None]".to_string(),
        Some(TypeMeta::AsyncOperation(result)) => {
            format!("WinRTCoroutine[{}]", instance(result))
        }
        Some(TypeMeta::AsyncActionWithProgress(progress_type)) => {
            format!(
                "WinRTCoroutineWithProgress[None, {}]",
                progress(progress_type)
            )
        }
        Some(TypeMeta::AsyncOperationWithProgress(result, progress_type)) => format!(
            "WinRTCoroutineWithProgress[{}, {}]",
            instance(result),
            progress(progress_type)
        ),
        Some(typ) => instance(typ),
    }
}

pub(super) fn methods_have_async_output<'a>(
    methods: impl IntoIterator<Item = &'a MethodMeta>,
) -> bool {
    methods.into_iter().any(|method| {
        method.return_type.as_ref().is_some_and(TypeMeta::is_async)
            || method.params.iter().any(|param| {
                param.direction != crate::meta::ParamDirection::In && param.typ.is_async()
            })
    })
}

pub(super) fn py_method_abi_output_count(method: &MethodMeta) -> usize {
    method_abi_output_count(method)
}

pub(super) fn py_method_outputs(method: &MethodMeta) -> Vec<(usize, &TypeMeta)> {
    py_method_output_positions(method)
        .into_iter()
        .enumerate()
        .map(|(result_index, (typ, _))| (result_index, typ))
        .collect()
}

/// Logical outputs in result order: out values first, then the return value.
fn py_method_output_positions(method: &MethodMeta) -> Vec<(&TypeMeta, OutputPosition)> {
    let mut outputs = Vec::new();

    for param in &method.params {
        match param.direction {
            crate::meta::ParamDirection::Out => {
                outputs.push((&param.typ, OutputPosition::OutParam));
            }
            crate::meta::ParamDirection::OutFill => {
                // The runtime allocates a distinct filled result buffer; the
                // caller-provided array supplies capacity and is not mutated.
                outputs.push((&param.typ, OutputPosition::OutParam));
            }
            crate::meta::ParamDirection::In => {}
        }
    }

    if let Some(return_type) = method
        .return_type
        .as_ref()
        .filter(|_| !fill_array_uses_retval_count(method))
    {
        outputs.push((return_type, OutputPosition::Return));
    }

    outputs
}

pub(super) fn py_method_return_type(
    method: &MethodMeta,
    surface: AnnotationSurface,
    context: &PythonProjectionContext,
) -> String {
    let outputs = py_method_output_positions(method)
        .into_iter()
        .enumerate()
        .map(|(index, (typ, position))| {
            py_output_annotation(
                typ,
                OutputSite::for_method_output(method, position, index),
                surface,
                context,
            )
        })
        .collect::<Vec<_>>();
    match outputs.as_slice() {
        [] => "None".to_string(),
        [output] => output.clone(),
        _ => format!("tuple[{}]", outputs.join(", ")),
    }
}

fn py_native_element_type(inner: &TypeMeta, context: &PythonProjectionContext) -> String {
    if context.is_delegate_type(inner) {
        return py_delegate_output_type(inner, context);
    }
    match inner {
        TypeMeta::Bool => "bool".to_string(),
        TypeMeta::String => "str".to_string(),
        TypeMeta::Guid => "UUID".to_string(),
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::I64
        | TypeMeta::U64 => "int".to_string(),
        TypeMeta::Char16 => "str".to_string(),
        TypeMeta::Enum { .. } if context.is_known_type(inner) => {
            format!("'{}'", context.reference_name_for_type(inner))
        }
        TypeMeta::Enum { .. } => "int".to_string(),
        TypeMeta::F32 | TypeMeta::F64 => "float".to_string(),
        TypeMeta::Struct { name, .. } if name == "HResult" => "int".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => "datetime".to_string(),
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => "timedelta".to_string(),
        TypeMeta::Struct { .. } => format!("'{}'", context.reference_name_for_type(inner)),
        TypeMeta::RuntimeClass { .. } if context.is_known_type(inner) => {
            format!("'{}'", context.reference_name_for_type(inner))
        }
        TypeMeta::Interface { .. } if context.is_known_type(inner) => {
            format!("'{}'", context.reference_name_for_type(inner))
        }
        TypeMeta::Parameterized { .. } => {
            let concrete = context.reference_name_for_type(inner);
            if context.is_known_type(inner) {
                format!("'{concrete}'")
            } else {
                "'DynWinRTValue'".to_string()
            }
        }
        TypeMeta::Object if !context.raw_object_returns() => context
            .support_symbol_reference(PythonSupportSymbol::ObjectReturn)
            .to_string(),
        _ => "'DynWinRTValue'".to_string(),
    }
}

fn py_array_param_type(inner: &TypeMeta, context: &PythonProjectionContext) -> String {
    let element = py_native_param_element_type(inner, context);
    let element = if matches!(inner, TypeMeta::Object) {
        element
    } else if may_project_none(inner) {
        py_optional_type(element)
    } else {
        element
    };
    if matches!(inner, TypeMeta::U8) {
        format!("DynWinRTArray | bytes | bytearray | memoryview | Sequence[{element}]")
    } else {
        format!("DynWinRTArray | Sequence[{element}]")
    }
}

fn py_native_param_element_type(inner: &TypeMeta, context: &PythonProjectionContext) -> String {
    if ireference_inner_type(inner).is_some() {
        return py_param_type_safe(inner, context);
    }
    if let Some(collection) = py_collection_param_type(inner, context) {
        return collection;
    }
    if context.is_delegate_type(inner) {
        return py_param_type(inner, context);
    }
    match inner {
        TypeMeta::Object => py_param_type(inner, context),
        TypeMeta::Interface { .. }
            if super::collections::is_property_set_type(inner) && context.is_known_type(inner) =>
        {
            format!("'{}Like'", context.reference_name_for_type(inner))
        }
        TypeMeta::Parameterized { .. }
            if super::collections::is_observable_map_type(inner)
                && context.is_known_type(inner) =>
        {
            format!("'{}Like'", context.reference_name_for_type(inner))
        }
        TypeMeta::RuntimeClass { name, .. } if context.is_known_type(inner) => {
            format!(
                "'{}'",
                context.symbol_reference(&inner.type_identity(), PythonSymbol::Like)
            )
        }
        _ => py_native_element_type(inner, context),
    }
}

pub(super) fn py_mapping_input_type(
    key: &TypeMeta,
    value: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    let key_input = py_collection_input_type(key, context);
    let value_input = py_collection_input_type(value, context);
    if may_project_none(key) {
        let protocol = context.support_symbol_reference(PythonSupportSymbol::CovariantMapping);
        format!("{protocol}[{key_input}, {value_input}]")
    } else {
        format!("Mapping[{key_input}, {value_input}]")
    }
}

fn py_collection_param_type(typ: &TypeMeta, context: &PythonProjectionContext) -> Option<String> {
    let TypeMeta::Parameterized { args, .. } = typ else {
        return None;
    };
    let kind = type_kind(typ)?;
    if is_mapping_input(kind, args) {
        let (key, value) = if matches!(
            kind,
            CollectionKind::Mapping | CollectionKind::MutableMapping
        ) {
            (args.first()?, args.get(1)?)
        } else {
            match args.first()? {
                TypeMeta::Parameterized {
                    args: pair_args, ..
                } => (pair_args.first()?, pair_args.get(1)?),
                _ => return None,
            }
        };
        return Some(py_mapping_input_type(key, value, context));
    }
    let element = args.first()?;
    match kind {
        CollectionKind::Iterable
        | CollectionKind::Iterator
        | CollectionKind::Sequence
        | CollectionKind::MutableSequence => Some(format!(
            "{}[{}]",
            if kind == CollectionKind::Iterator {
                "Iterator"
            } else if kind == CollectionKind::Iterable {
                "Iterable"
            } else {
                "Sequence"
            },
            py_collection_input_type(element, context)
        )),
        _ => None,
    }
}

/// Method parameters with collection input roles applied. Supported reference
/// elements, values, and keys gain `None`; general WinRT inputs keep their
/// existing annotations.
pub(super) fn py_method_param_list(
    method: &MethodMeta,
    context: &PythonProjectionContext,
) -> String {
    py_method_param_list_for_receiver(method, context, CollectionInputContract::General)
}

fn collection_input_param_type(
    typ: &TypeMeta,
    role: Option<CollectionInputRole>,
    context: &PythonProjectionContext,
    input_contract: CollectionInputContract,
) -> Option<String> {
    match role {
        Some(role @ (CollectionInputRole::Element | CollectionInputRole::Value))
            if input_contract.is_non_null_json()
                && super::collections::non_null_json_input(role, typ).is_some() =>
        {
            if let TypeMeta::Array(element) = typ {
                Some(format!(
                    "DynWinRTArray | Sequence[{}]",
                    py_param_type_safe(element, context)
                ))
            } else {
                Some(py_param_type_safe(typ, context))
            }
        }
        Some(CollectionInputRole::Element | CollectionInputRole::Value) => {
            Some(py_collection_contract_input_type(typ, context))
        }
        Some(CollectionInputRole::Key) => Some(input_contract.key_input_type(typ, context)),
        None => None,
    }
}

pub(super) fn py_method_param_list_for_receiver(
    method: &MethodMeta,
    context: &PythonProjectionContext,
    input_contract: CollectionInputContract,
) -> String {
    method
        .params
        .iter()
        .enumerate()
        .filter(|(_, param)| {
            matches!(
                param.direction,
                crate::meta::ParamDirection::In | crate::meta::ParamDirection::OutFill
            )
        })
        .map(|(index, param)| {
            let role = method
                .collection_inputs
                .iter()
                .find_map(|(parameter, role)| (*parameter == index).then_some(*role));
            let param_type = collection_input_param_type(&param.typ, role, context, input_contract)
                .unwrap_or_else(|| {
                    if context.is_known_delegate(&param.typ) {
                        super::delegates::py_delegate_param_type(&param.typ, context)
                    } else {
                        py_param_type_safe(&param.typ, context)
                    }
                });
            format!("{}: {}", to_snake_case(&param.name), param_type)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Runtime method parameters use broad, eagerly resolvable delegate
/// annotations while retaining collection element/key/value input contracts.
pub(super) fn py_runtime_method_param_list(
    method: &MethodMeta,
    context: &PythonProjectionContext,
) -> String {
    py_runtime_method_param_list_for_receiver(method, context, CollectionInputContract::General)
}

pub(super) fn py_runtime_method_param_list_for_receiver(
    method: &MethodMeta,
    context: &PythonProjectionContext,
    input_contract: CollectionInputContract,
) -> String {
    method
        .params
        .iter()
        .enumerate()
        .filter(|(_, param)| {
            matches!(
                param.direction,
                crate::meta::ParamDirection::In | crate::meta::ParamDirection::OutFill
            )
        })
        .map(|(index, param)| {
            let role = method
                .collection_inputs
                .iter()
                .find_map(|(parameter, role)| (*parameter == index).then_some(*role));
            let param_type = collection_input_param_type(&param.typ, role, context, input_contract)
                .unwrap_or_else(|| {
                    if context.is_known_delegate(&param.typ) {
                        super::delegates::py_runtime_delegate_param_type().to_string()
                    } else {
                        py_param_type_safe(&param.typ, context)
                    }
                });
            format!("{}: {}", to_snake_case(&param.name), param_type)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn py_constructor_param_list(
    in_params: &[&crate::meta::ParamMeta],
    context: &PythonProjectionContext,
) -> String {
    in_params
        .iter()
        .map(|param| {
            let param_type = if context.is_known_delegate(&param.typ) {
                super::delegates::py_delegate_constructor_param_type(&param.typ, context)
            } else {
                py_param_type_safe(&param.typ, context)
            };
            format!("{}: {}", to_snake_case(&param.name), param_type)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{ParamDirection, ParamMeta};

    fn returned(
        typ: &TypeMeta,
        surface: AnnotationSurface,
        context: &PythonProjectionContext,
    ) -> String {
        py_output_annotation(
            typ,
            OutputSite::of(OutputPosition::Return),
            surface,
            context,
        )
    }

    #[test]
    fn multi_out_returns_typed_tuple_in_abi_order() {
        let method = MethodMeta {
            name: "IndexOf".into(),
            params: vec![
                ParamMeta {
                    name: "value".into(),
                    typ: TypeMeta::String,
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
        };

        assert_eq!(py_method_abi_output_count(&method), 2);
        let outputs = py_method_outputs(&method);
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0], (0, &TypeMeta::U32));
        assert_eq!(outputs[1], (1, &TypeMeta::Bool));
        assert_eq!(
            py_method_return_type(
                &method,
                AnnotationSurface::Stub,
                &PythonProjectionContext::default()
            ),
            "tuple[int, bool]"
        );
    }

    #[test]
    fn fill_array_count_retval_is_not_registered_twice() {
        let method = MethodMeta {
            name: "GetMany".into(),
            params: vec![
                ParamMeta {
                    name: "startIndex".into(),
                    typ: TypeMeta::U32,
                    direction: ParamDirection::In,
                },
                ParamMeta {
                    name: "items".into(),
                    typ: TypeMeta::Array(Box::new(TypeMeta::String)),
                    direction: ParamDirection::OutFill,
                },
            ],
            return_type: Some(TypeMeta::U32),
            ..Default::default()
        };

        assert_eq!(py_method_abi_output_count(&method), 2);
        let outputs = py_method_outputs(&method);
        assert_eq!(outputs.len(), 1);
        assert_eq!(
            outputs[0],
            (0, &TypeMeta::Array(Box::new(TypeMeta::String)))
        );
        assert_eq!(
            py_method_return_type(
                &method,
                AnnotationSurface::Stub,
                &PythonProjectionContext::default()
            ),
            "list[str]"
        );
        assert_eq!(
            crate::codegen::winrt::python::signature::py_build_method_sig(&method),
            "DynWinRTMethodSig().add_in(DynWinRTType.u32_type()).add_out_fill(DynWinRTType.array_type(DynWinRTType.hstring())).add_out(DynWinRTType.u32_type())"
        );
        assert_eq!(
            crate::codegen::winrt::javascript::signature::build_method_sig(
                &crate::codegen::winrt::javascript::create_javascript_projection_context([])
                    .unwrap(),
                &method,
            ),
            "new DynWinRtMethodSig().addIn(DynWinRtType.u32()).addOutFill(DynWinRtType.arrayType(DynWinRtType.hstring())).addOut(DynWinRtType.u32())"
        );
    }

    #[test]
    fn object_arrays_return_typed_runtime_values() {
        let array = TypeMeta::Array(Box::new(TypeMeta::Object));
        let mut raw_context = PythonProjectionContext::default();
        raw_context.set_raw_object_returns(true);
        for surface in [AnnotationSurface::Runtime, AnnotationSurface::Stub] {
            assert_eq!(
                returned(&array, surface, &PythonProjectionContext::default()),
                "list[_DynWinRTObjectReturn]"
            );
            assert_eq!(
                returned(&array, surface, &raw_context),
                "list[DynWinRTValue | None]"
            );
        }
    }

    #[test]
    fn ordinary_reference_array_elements_are_nullable_but_the_array_is_not() {
        let runtime_class = TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "Widget".into(),
            default_interface: None,
        };
        let interface = TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IWidget".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
        };
        let delegate = TypeMeta::Delegate {
            namespace: "Contoso".into(),
            name: "WidgetHandler".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
        };
        let reference = TypeMeta::Parameterized {
            namespace: "Windows.Foundation".into(),
            name: "IReference`1".into(),
            piid: "61c17706-2d65-11e0-9ae8-d48564015472".into(),
            args: vec![TypeMeta::U32],
        };
        let view = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVectorView`1".into(),
            piid: crate::codegen::winrt::python::collections::IVECTOR_VIEW_PIID.into(),
            args: vec![runtime_class.clone()],
        };
        let context = PythonProjectionContext::standalone([
            runtime_class.type_identity(),
            interface.type_identity(),
            delegate.type_identity(),
            reference.type_identity(),
            view.type_identity(),
        ])
        .unwrap();
        let stub = AnnotationSurface::Stub;

        for (inner, expected) in [
            (runtime_class.clone(), "list[Widget | None]"),
            (interface, "list[IWidget | None]"),
            (TypeMeta::Object, "list[_DynWinRTObjectReturn]"),
            (delegate, "list[DynWinRTValue | None]"),
            (reference, "list[IReference_UInt32 | None]"),
            (view, "list[IVectorView_Widget | None]"),
        ] {
            let annotation = returned(&TypeMeta::Array(Box::new(inner)), stub, &context);
            assert_eq!(annotation, expected);
            assert!(
                !annotation.ends_with("] | None"),
                "the array value itself must stay non-null: {annotation}"
            );
        }
        assert_eq!(
            returned(
                &TypeMeta::AsyncOperation(Box::new(TypeMeta::Array(Box::new(runtime_class)))),
                stub,
                &context
            ),
            "WinRTCoroutine[list[Widget | None]]"
        );
        for (inner, expected) in [
            (TypeMeta::String, "list[str]"),
            (TypeMeta::Guid, "list[UUID]"),
            (TypeMeta::I32, "list[int]"),
            (TypeMeta::U8, "bytes"),
        ] {
            assert_eq!(
                returned(&TypeMeta::Array(Box::new(inner)), stub, &context),
                expected
            );
        }
    }

    #[test]
    fn object_inputs_accept_native_wrappers_without_widening_outputs() {
        let context = PythonProjectionContext::default();
        assert_eq!(
            py_param_type_safe(&TypeMeta::Object, &context),
            "_DynWinRTObjectInput"
        );
        assert_eq!(
            py_array_param_type(&TypeMeta::Object, &context),
            "DynWinRTArray | Sequence[_DynWinRTObjectInput]"
        );
        for (name, piid, args, expected) in [
            (
                "IIterable`1",
                "faa585ea-6214-4217-afda-7f46de5869b3",
                vec![TypeMeta::Object],
                "Iterable[_DynWinRTObjectInput]",
            ),
            (
                "IMap`2",
                "3c2925fe-8519-45c1-aa79-197b6718c1c1",
                vec![TypeMeta::String, TypeMeta::Object],
                "Mapping[str, _DynWinRTObjectInput]",
            ),
        ] {
            let typ = TypeMeta::Parameterized {
                namespace: "Windows.Foundation.Collections".into(),
                name: name.into(),
                piid: piid.into(),
                args,
            };
            assert_eq!(py_param_type_safe(&typ, &context), expected);
        }
        assert_eq!(
            returned(&TypeMeta::Object, AnnotationSurface::Stub, &context),
            "_DynWinRTObjectReturn"
        );
        assert_eq!(
            py_collection_input_type(&TypeMeta::Object, &context),
            "_DynWinRTObjectInput"
        );
        assert_eq!(py_collection_input_type(&TypeMeta::I32, &context), "int");
    }

    #[test]
    fn object_input_aliases_reach_collection_inputs_without_changing_outputs() {
        let typ = TypeMeta::Struct {
            namespace: "Audit".into(),
            name: "_DynWinRTObjectInput".into(),
            fields: vec![],
        };
        let context = PythonProjectionContext::packaged([typ.type_identity()]).unwrap();
        let context = context.for_struct_module(&typ, std::slice::from_ref(&typ));
        let mapping = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IMap`2".into(),
            piid: "3c2925fe-8519-45c1-aa79-197b6718c1c1".into(),
            args: vec![TypeMeta::String, TypeMeta::Object],
        };
        assert_eq!(
            py_param_type_safe(&mapping, &context),
            "Mapping[str, _DynWinRTObjectInput_2]"
        );
        assert_eq!(
            py_collection_input_type(&TypeMeta::Object, &context),
            "_DynWinRTObjectInput_2"
        );
        assert_eq!(
            returned(&TypeMeta::Object, AnnotationSurface::Stub, &context),
            "_DynWinRTObjectReturn"
        );
        assert_eq!(
            returned(
                &TypeMeta::Array(Box::new(TypeMeta::Object)),
                AnnotationSurface::Stub,
                &context
            ),
            "list[_DynWinRTObjectReturn]"
        );
    }

    #[test]
    fn runtime_reference_outputs_stay_nullable() {
        let runtime_class = TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "Widget".into(),
            default_interface: None,
        };
        let interface = TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IWidget".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
        };
        let context = PythonProjectionContext::standalone([
            runtime_class.type_identity(),
            interface.type_identity(),
        ])
        .unwrap();
        let runtime = AnnotationSurface::Runtime;

        assert_eq!(returned(&runtime_class, runtime, &context), "Widget | None");
        assert_eq!(returned(&interface, runtime, &context), "IWidget | None");
        assert_eq!(
            returned(&TypeMeta::Object, runtime, &context),
            "_DynWinRTObjectReturn"
        );
        assert_eq!(
            returned(
                &TypeMeta::Array(Box::new(runtime_class.clone())),
                runtime,
                &context
            ),
            "list[Widget | None]"
        );
        assert_eq!(
            py_return_type_safe(Some(&runtime_class), &context),
            "Widget | None"
        );
    }

    #[test]
    fn stub_outputs_are_non_null_except_policy_exceptions() {
        let widget = TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "Widget".into(),
            default_interface: None,
        };
        let interface = TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IWidget".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
        };
        let unknown = TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "NotGenerated".into(),
            default_interface: None,
        };
        let context = PythonProjectionContext::standalone([
            widget.type_identity(),
            interface.type_identity(),
        ])
        .unwrap();
        let widgets = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVectorView`1".into(),
            piid: crate::codegen::winrt::python::collections::IVECTOR_VIEW_PIID.into(),
            args: vec![widget.clone()],
        };
        let stub = AnnotationSurface::Stub;
        let async_of = |typ: &TypeMeta| TypeMeta::AsyncOperation(Box::new(typ.clone()));
        let method = |raw_name: &str, params: Vec<ParamMeta>, return_type: TypeMeta| MethodMeta {
            name: raw_name.into(),
            raw_name: raw_name.into(),
            params,
            return_type: Some(return_type),
            ..Default::default()
        };

        assert_eq!(returned(&widget, stub, &context), "Widget");
        assert_eq!(returned(&interface, stub, &context), "IWidget");
        assert_eq!(returned(&unknown, stub, &context), "DynWinRTValue");
        assert_eq!(
            returned(&TypeMeta::Array(Box::new(widget.clone())), stub, &context),
            "list[Widget | None]"
        );
        assert_eq!(
            returned(&async_of(&widget), stub, &context),
            "WinRTCoroutine[Widget]"
        );
        assert_eq!(
            returned(&async_of(&widgets), stub, &context),
            "WinRTCoroutine[Sequence[Widget | None]]"
        );
        assert_eq!(
            returned(&TypeMeta::Object, stub, &context),
            "_DynWinRTObjectReturn"
        );
        let getter = method("get_Widget", vec![], widget.clone());
        assert_eq!(py_property_type(&getter, &widget, stub, &context), "Widget");
        let documented_getter = MethodMeta {
            documented_null_result: true,
            ..getter.clone()
        };
        assert_eq!(
            py_property_type(&documented_getter, &widget, stub, &context),
            "Widget | None"
        );
        assert_eq!(
            py_collection_item_type(&widget, ElementContainer::View, stub, &context),
            "Widget | None"
        );
        assert_eq!(
            py_collection_item_type(&widget, ElementContainer::Mutable, stub, &context),
            "Widget | None"
        );
        assert_eq!(
            py_collection_base_type(
                CollectionKind::Sequence,
                std::slice::from_ref(&widget),
                stub,
                &context
            ),
            Some("Sequence[Widget | None]".to_string())
        );
        assert_eq!(
            py_collection_base_type(
                CollectionKind::MutableMapping,
                &[TypeMeta::String, widget.clone()],
                stub,
                &context
            ),
            Some("MutableMapping[str, Widget | None]".to_string())
        );
        assert_eq!(
            py_collection_base_type(
                CollectionKind::MutableMapping,
                &[widget.clone(), TypeMeta::Object],
                stub,
                &context
            ),
            Some("MutableMapping[Widget | None, _DynWinRTObjectReturn]".to_string())
        );
        assert_eq!(
            py_collection_base_type(
                CollectionKind::MutableMapping,
                &[TypeMeta::Guid, TypeMeta::Object],
                stub,
                &context
            ),
            Some("MutableMapping[UUID, _DynWinRTObjectReturn]".to_string())
        );
        let vector = |piid: &str| TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVector`1".into(),
            piid: piid.into(),
            args: vec![widget.clone()],
        };
        for piid in [
            crate::codegen::winrt::python::collections::IVECTOR_PIID,
            crate::codegen::winrt::python::collections::IOBSERVABLE_VECTOR_PIID,
        ] {
            assert_eq!(
                returned(&vector(piid), stub, &context),
                "MutableSequence[Widget | None]"
            );
        }
        let get_many = MethodMeta {
            params: vec![ParamMeta {
                name: "items".into(),
                typ: TypeMeta::Array(Box::new(widget.clone())),
                direction: ParamDirection::OutFill,
            }],
            return_type: Some(TypeMeta::U32),
            element_access: Some(crate::meta::ElementAccess::Mutable),
            ..method("GetMany", vec![], TypeMeta::U32)
        };
        assert_eq!(
            py_method_return_type(&get_many, stub, &context),
            "list[Widget | None]"
        );

        let get_item = method("GetItemAsync", vec![], async_of(&widget));
        let try_get_item = method("TryGetItemAsync", vec![], async_of(&widget));
        let try_get_items = method("TryGetItemsAsync", vec![], async_of(&widgets));
        let try_parse = method(
            "TryParse",
            vec![
                ParamMeta {
                    name: "input".into(),
                    typ: TypeMeta::String,
                    direction: ParamDirection::In,
                },
                ParamMeta {
                    name: "result".into(),
                    typ: widget.clone(),
                    direction: ParamDirection::Out,
                },
            ],
            TypeMeta::Bool,
        );
        for (method, stub_type, runtime_type) in [
            (
                &get_item,
                "WinRTCoroutine[Widget]",
                "WinRTCoroutine[Widget | None]",
            ),
            (
                &try_get_item,
                "WinRTCoroutine[Widget | None]",
                "WinRTCoroutine[Widget | None]",
            ),
            (
                &try_get_items,
                "WinRTCoroutine[Sequence[Widget | None] | None]",
                "WinRTCoroutine[Sequence[Widget | None] | None]",
            ),
            (
                &try_parse,
                "tuple[Widget | None, bool]",
                "tuple[Widget | None, bool]",
            ),
        ] {
            assert_eq!(py_method_return_type(method, stub, &context), stub_type);
            assert_eq!(
                py_method_return_type(method, AnnotationSurface::Runtime, &context),
                runtime_type
            );
        }

        let create = method("CreateWidget", vec![], widget.clone());
        let try_create = method("TryCreateWidget", vec![], widget.clone());
        for surface in [AnnotationSurface::Runtime, stub] {
            assert_eq!(
                py_factory_return_type("Widget", &create, surface, &context),
                "'Widget'"
            );
        }
        assert_eq!(
            py_factory_return_type("Widget", &try_create, stub, &context),
            "Widget | None"
        );
        assert_eq!(
            py_factory_return_type("Widget", &try_create, AnnotationSurface::Runtime, &context),
            "'Widget'"
        );
    }

    #[test]
    fn delegate_inputs_accept_callables_and_runtime_values() {
        let param = ParamMeta {
            name: "handler".into(),
            typ: TypeMeta::Interface {
                namespace: "Test".into(),
                name: "Handler".into(),
                iid: "00000000-0000-0000-0000-000000000000".into(),
            },
            direction: ParamDirection::In,
        };
        let context = PythonProjectionContext::standalone([param
            .typ
            .type_identity()
            .with_kind(crate::types::TypeIdentityKind::Delegate)])
        .unwrap();
        let method = MethodMeta {
            params: vec![param],
            ..Default::default()
        };
        assert_eq!(
            py_method_param_list(&method, &context),
            "handler: Callable[..., object] | 'DynWinRTValue | DynWinRtDelegate'"
        );
        assert_eq!(
            py_runtime_method_param_list(&method, &context),
            "handler: Callable[..., object] | DynWinRTValue | DynWinRtDelegate"
        );
    }

    #[test]
    fn runtime_method_params_compose_collection_contracts_and_delegate_annotations() {
        let handler = TypeMeta::Interface {
            namespace: "Test".into(),
            name: "Handler".into(),
            iid: "00000000-0000-0000-0000-000000000000".into(),
        };
        let method = MethodMeta {
            params: vec![
                ParamMeta {
                    name: "value".into(),
                    typ: TypeMeta::Object,
                    direction: ParamDirection::In,
                },
                ParamMeta {
                    name: "handler".into(),
                    typ: handler.clone(),
                    direction: ParamDirection::In,
                },
            ],
            collection_inputs: vec![(0, CollectionInputRole::Value)],
            ..Default::default()
        };
        let context = PythonProjectionContext::standalone([handler
            .type_identity()
            .with_kind(crate::types::TypeIdentityKind::Delegate)])
        .unwrap();

        assert_eq!(
            py_method_param_list(&method, &context),
            "value: _DynWinRTObjectInput, handler: Callable[..., object] | 'DynWinRTValue | DynWinRtDelegate'"
        );
        assert_eq!(
            py_runtime_method_param_list(&method, &context),
            "value: _DynWinRTObjectInput, handler: Callable[..., object] | DynWinRTValue | DynWinRtDelegate"
        );
    }

    #[test]
    fn ireference_returns_are_projected_as_optional_values() {
        let reference = TypeMeta::Parameterized {
            namespace: "Windows.Foundation".into(),
            name: "IReference".into(),
            piid: "61c17706-2d65-11e0-9ae8-d48564015472".into(),
            args: vec![TypeMeta::U32],
        };

        for surface in [AnnotationSurface::Runtime, AnnotationSurface::Stub] {
            assert_eq!(
                returned(&reference, surface, &PythonProjectionContext::default()),
                "int | None"
            );
        }
        assert_eq!(
            py_param_type_safe(&reference, &PythonProjectionContext::default()),
            "int | None | IReference_UInt32"
        );
        assert_eq!(py_optional_type("'DayOfWeek'".into()), "DayOfWeek | None");
    }
}
