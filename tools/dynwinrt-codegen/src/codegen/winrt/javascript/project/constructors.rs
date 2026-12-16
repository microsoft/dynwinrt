// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime class constructor projection.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::codegen::winrt::extensions::winui;
use crate::meta::{ConstructorKind, ConstructorMeta, InterfaceMeta, MethodMeta, ParamMeta};
use crate::types::TypeMeta;

use super::*;
use crate::codegen::winrt::javascript::signature::{lifetime_marker, ref_marker};

struct ConstructorCandidate {
    params: Vec<ProjectedParam>,
    param_types: Vec<TypeMeta>,
    call_expr: String,
    composed_call_expr: Option<String>,
    is_protected: bool,
    nullable: bool,
}

pub(super) fn default_activation_method_name(class: &ClassMeta) -> &'static str {
    let has_create_factory = class.factory_interfaces.iter().any(|iface| {
        iface.methods.iter().any(|method| {
            let name = to_camel_case(&method.name);
            name == "create" || name.starts_with("create")
        })
    });
    if has_create_factory {
        "createDefault"
    } else {
        "create"
    }
}

pub(super) fn project_constructor(
    context: &JavaScriptProjectionContext,
    class: &ClassMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> (ProjectedConstructor, bool) {
    if winui::is_application(class) {
        return (inaccessible_constructor(class), false);
    }

    let mut candidates = Vec::new();
    for constructor in &class.constructors {
        match constructor.kind {
            ConstructorKind::DefaultActivation => {
                candidates.push(ConstructorCandidate {
                    params: Vec::new(),
                    param_types: Vec::new(),
                    call_expr: format!(
                        "{}.{}()",
                        class.name,
                        default_activation_method_name(class)
                    ),
                    composed_call_expr: None,
                    is_protected: false,
                    nullable: false,
                });
            }
            ConstructorKind::FactoryActivation => {
                let Some(factory) = find_factory(class, constructor) else {
                    continue;
                };
                for method in &factory.methods {
                    if !method_constructs_class(method, class) {
                        continue;
                    }
                    let in_params = get_in_params(method);
                    candidates.push(factory_candidate(
                        context,
                        class,
                        factory,
                        method,
                        &in_params,
                        &in_params,
                        None,
                        false,
                        known_types,
                        delegate_names,
                        delegate_sigs,
                    ));
                }
            }
            ConstructorKind::PublicComposition | ConstructorKind::ProtectedComposition => {
                let is_protected = constructor.kind == ConstructorKind::ProtectedComposition;
                let Some(factory) = find_factory(class, constructor) else {
                    continue;
                };
                for method in &factory.methods {
                    if !method_constructs_class(method, class) {
                        continue;
                    }
                    let in_params = get_in_params(method);
                    let Some((outer_index, public_params)) =
                        split_composable_params(method, &in_params)
                    else {
                        continue;
                    };
                    candidates.push(factory_candidate(
                        context,
                        class,
                        factory,
                        method,
                        &public_params,
                        &in_params,
                        Some(outer_index),
                        is_protected,
                        known_types,
                        delegate_names,
                        delegate_sigs,
                    ));
                }
            }
        }
    }

    let candidates = deduplicate_candidates(candidates);
    let supported = supported_candidate_indices(&candidates);
    if supported.is_empty() {
        return (inaccessible_constructor(class), false);
    }

    let has_composable = supported
        .iter()
        .any(|&index| candidates[index].composed_call_expr.is_some());
    (
        constructor_dispatch(class, &candidates, &supported),
        has_composable,
    )
}

fn inaccessible_constructor(class: &ClassMeta) -> ProjectedConstructor {
    ProjectedConstructor {
        overloads: Vec::new(),
        protected_overloads: Vec::new(),
        body_lines: vec![format!(
            "throw new TypeError('{} cannot be constructed directly.');",
            class.name
        )],
    }
}

fn find_factory<'a>(
    class: &'a ClassMeta,
    constructor: &ConstructorMeta,
) -> Option<&'a InterfaceMeta> {
    let reference = constructor.factory_interface.as_ref()?;
    class.factory_interfaces.iter().find(|interface| {
        interface.namespace == reference.namespace && interface.name == reference.name
    })
}

fn method_constructs_class(method: &MethodMeta, class: &ClassMeta) -> bool {
    matches!(
        method.return_type.as_ref(),
        Some(TypeMeta::RuntimeClass {
            namespace,
            name,
            ..
        }) if namespace == &class.namespace && name == &class.name
    )
}

fn split_composable_params<'a>(
    method: &MethodMeta,
    in_params: &[&'a ParamMeta],
) -> Option<(usize, Vec<&'a ParamMeta>)> {
    // MIDL composable factories append baseInterface and innerInterface to the public parameters.
    let outer = *in_params.last()?;
    let outer_name = outer.name.to_ascii_lowercase();
    let is_outer_name = outer_name == "outer"
        || outer_name == "base"
        || outer_name == "baseinterface"
        || outer_name == "outerinterface";
    let has_inner_output = method.params.iter().any(|param| {
        param.direction == ParamDirection::Out
            && matches!(param.typ, TypeMeta::Object)
            && param.name.to_ascii_lowercase().contains("inner")
    });
    if !is_outer_name || !matches!(outer.typ, TypeMeta::Object) || !has_inner_output {
        return None;
    }

    Some((
        in_params.len() - 1,
        in_params[..in_params.len() - 1].to_vec(),
    ))
}

#[allow(clippy::too_many_arguments)]
fn factory_candidate(
    context: &JavaScriptProjectionContext,
    class: &ClassMeta,
    factory: &InterfaceMeta,
    method: &MethodMeta,
    public_params: &[&ParamMeta],
    in_params: &[&ParamMeta],
    outer_index: Option<usize>,
    is_protected: bool,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> ConstructorCandidate {
    let class_meta_type = TypeMeta::RuntimeClass {
        namespace: class.namespace.clone(),
        name: class.name.clone(),
        default_interface: None,
    };
    let nullable = crate::codegen::winrt::javascript::nullability::output_admits_null(
        &class_meta_type,
        crate::codegen::winrt::javascript::nullability::OutputSite::for_method(
            method,
            crate::codegen::winrt::javascript::nullability::OutputPosition::Activation,
        ),
        false,
    );
    let params = project_params(
        context,
        public_params,
        known_types,
        delegate_names,
        delegate_sigs,
    );
    let composed_call_expr = outer_index.map(|outer_idx| {
        let inner_output_index = method
            .params
            .iter()
            .filter(|param| param.direction != ParamDirection::In)
            .position(|param| param.name.to_ascii_lowercase().contains("inner"))
            .expect("split_composable_params verified the inner output");
        let instance_output_index = method
            .params
            .iter()
            .filter(|param| param.direction != ParamDirection::In)
            .count();
        let agile_expr = if class.is_agile {
            "overrides.length === 0"
        } else {
            "false"
        };
        let m_call = interface_method_call(&format!("_{}", factory.name), method.vtable_index);
        if public_params.is_empty() {
            format!(
                "(overrides, dispatch) => {cls}.f_{factory_name}(__factory => {m_call}.invokeComposed(__factory, [], {outer_idx}, {inner_output_index}, {instance_output_index}, {agile_expr}, overrides, dispatch))",
                factory_name = factory.name,
                cls = class.name,
            )
        } else {
            let wrapped_args = public_params
                .iter()
                .enumerate()
                .map(|(index, param)| {
                    if let Some(ref wrap_info) = params[index].delegate_wrap {
                        format!(
                            "(args[{index}] == null ? _own(DynWinRtValue.nullValue()) : _own({}(args[{index}])))",
                            wrap_info.create_function
                        )
                    } else {
                        wrap_owned_arg(context, &format!("args[{index}]"), &param.typ, "_own")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "(overrides, dispatch) => {cls}.f_{factory_name}(__factory => {with_owned}(_own => {m_call}.invokeComposed(__factory, [{wrapped_args}], {outer_idx}, {inner_output_index}, {instance_output_index}, {agile_expr}, overrides, dispatch)))",
                with_owned = lifetime_marker("withOwnedInputs"),
                factory_name = factory.name,
                cls = class.name,
            )
        }
    });
    ConstructorCandidate {
        params,
        param_types: public_params
            .iter()
            .map(|param| param.typ.clone())
            .collect(),
        call_expr: factory_call_expr(class, method, in_params, outer_index),
        composed_call_expr,
        is_protected,
        nullable,
    }
}

fn factory_call_expr(
    class: &ClassMeta,
    method: &MethodMeta,
    in_params: &[&ParamMeta],
    outer_index: Option<usize>,
) -> String {
    let mut public_index = 0;
    let args = in_params
        .iter()
        .enumerate()
        .map(|(index, _)| {
            if outer_index == Some(index) {
                "null".to_string()
            } else {
                let arg = format!("args[{}]", public_index);
                public_index += 1;
                arg
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let callee = if method.raw_name.is_empty() {
        &method.name
    } else {
        &method.raw_name
    };
    format!("{}.{}({})", class.name, to_camel_case(callee), args)
}

fn deduplicate_candidates(candidates: Vec<ConstructorCandidate>) -> Vec<ConstructorCandidate> {
    let mut result: Vec<ConstructorCandidate> = Vec::new();
    let mut indices_by_sig: HashMap<Vec<String>, usize> = HashMap::new();
    for candidate in candidates {
        let key: Vec<String> = candidate
            .params
            .iter()
            .map(|param| param.ts_type.clone())
            .collect();
        if let Some(&existing_index) = indices_by_sig.get(&key) {
            let existing = &mut result[existing_index];
            if existing.composed_call_expr.is_none() {
                existing.composed_call_expr = candidate.composed_call_expr;
            }
            if existing.is_protected && !candidate.is_protected {
                existing.is_protected = false;
                existing.call_expr = candidate.call_expr;
                existing.nullable = candidate.nullable;
            }
        } else {
            indices_by_sig.insert(key, result.len());
            result.push(candidate);
        }
    }
    result
}

fn supported_candidate_indices(candidates: &[ConstructorCandidate]) -> Vec<usize> {
    let mut by_arity: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        by_arity
            .entry(candidate.params.len())
            .or_default()
            .push(index);
    }

    let mut supported = Vec::new();
    for indices in by_arity.values() {
        if indices.len() == 1 {
            supported.push(indices[0]);
            continue;
        }

        let mut predicate_counts = HashMap::new();
        for &index in indices {
            let predicate = candidate_type_predicate(&candidates[index], &candidates);
            *predicate_counts.entry(predicate).or_insert(0usize) += 1;
        }
        for &index in indices {
            let predicate = candidate_type_predicate(&candidates[index], &candidates);
            if !predicate.is_empty() && predicate_counts[&predicate] == 1 {
                supported.push(index);
            }
        }
    }
    supported
}

fn constructor_dispatch(
    class: &ClassMeta,
    candidates: &[ConstructorCandidate],
    supported: &[usize],
) -> ProjectedConstructor {
    let mut indices = supported.to_vec();
    indices.sort_by_key(|&index| {
        let candidate = &candidates[index];
        (
            candidate.params.len(),
            std::cmp::Reverse(predicate_specificity(candidate)),
        )
    });

    let mut arity_counts = HashMap::new();
    for candidate in candidates {
        *arity_counts.entry(candidate.params.len()).or_insert(0usize) += 1;
    }

    let has_composable = indices
        .iter()
        .any(|&index| candidates[index].composed_call_expr.is_some());
    let has_public = indices.iter().any(|&index| !candidates[index].is_protected);

    let format_overload = |index: usize| {
        let mut params = candidates[index].params.clone();
        if arity_counts[&params.len()] > 1 {
            // The dispatch predicate recognizes a function, not an arbitrary
            // raw object. Named factories have no such ambiguity.
            for param in &mut params {
                if let Some(delegate) = &param.delegate_wrap {
                    param.ts_type = format!(
                        "{} | Omit<{}, never>",
                        delegate.delegate_name, delegate.callable_type
                    );
                }
            }
            // If a same-arity constructor accepts byte[] at slot `p` and no
            // other slot distinguishes them, runtime dispatches Uint8Array
            // to the byte[] constructor; narrow the shadowed IBuffer slot.
            let cur_types = &candidates[index].param_types;
            for p in 0..cur_types.len() {
                if !crate::codegen::winrt::is_ibuffer_type(&cur_types[p]) {
                    continue;
                }
                let shadowed = indices.iter().any(|&other_idx| {
                    if other_idx == index {
                        return false;
                    }
                    let other_types = &candidates[other_idx].param_types;
                    other_types.len() == cur_types.len()
                        && matches!(&other_types[p], TypeMeta::Array(inner) if matches!(inner.as_ref(), TypeMeta::U8))
                        && (0..cur_types.len()).all(|q| q == p || cur_types[q] == other_types[q])
                });
                if shadowed {
                    params[p].ts_type = params[p]
                        .ts_type
                        .strip_suffix(" | Uint8Array")
                        .unwrap_or(&params[p].ts_type)
                        .to_string();
                }
            }
        }
        params
    };

    let overloads = indices
        .iter()
        .copied()
        .filter(|&index| !candidates[index].is_protected)
        .map(format_overload)
        .collect();
    let protected_overloads = indices
        .iter()
        .copied()
        .filter(|&index| candidates[index].is_protected)
        .map(format_overload)
        .collect();

    let project_obj_expr = if let Some(ref di) = class.default_interface
        && !di.iid.is_empty()
    {
        format!(
            "v => {}(v, IID_{}, '{}')",
            lifetime_marker("castProjectedValueOwned"),
            di.name,
            class.name
        )
    } else {
        format!(
            "v => {}(v, '{}')",
            lifetime_marker("trackProjectedValue"),
            class.name
        )
    };
    let compose_helper = lifetime_marker("composeWinRtSubclass");
    let assert_no_overrides = lifetime_marker("assertNoNativeOverrides");

    let mut body = Vec::new();
    if has_composable && !has_public {
        body.push(format!("if (new.target === {}) {{", class.name));
        body.push(format!(
            "    throw new TypeError('{} cannot be constructed directly; subclass it to use its protected constructor.');",
            class.name
        ));
        body.push("}".into());
    }
    for index in indices {
        let candidate = &candidates[index];
        let mut conditions = vec![format!("args.length === {}", candidate.params.len())];
        if arity_counts[&candidate.params.len()] > 1 {
            conditions.extend(candidate_type_conditions(candidate, &candidates));
        }
        body.push(format!("if ({}) {{", conditions.join(" && ")));
        if candidate.is_protected && has_public {
            body.push(format!("    if (new.target === {}) {{", class.name));
            body.push(format!(
                "        throw new TypeError('{} cannot be constructed directly with this protected constructor; subclass it to invoke via super().');",
                class.name
            ));
            body.push("    }".into());
        }
        if let Some(ref composed_call) = candidate.composed_call_expr {
            let compose_stmt = format!(
                "{compose_helper}(this, {cls}, '{cls}', __allOverrides_{cls}, __overrideSpecs_{cls}, DynWinRtInterfacePlan, DynWinRtType, {composed_call}, {project_obj_expr});",
                cls = class.name,
            );
            if candidate.is_protected {
                body.push(format!("    {compose_stmt}"));
                body.push("    return;".into());
                body.push("}".into());
                continue;
            }
            body.push(format!("    if (new.target !== {}) {{", class.name));
            body.push(format!("        {compose_stmt}"));
            body.push("        return;".into());
            body.push("    }".into());
        } else if has_composable {
            body.push(format!("    if (new.target !== {}) {{", class.name));
            body.push(format!(
                "        {assert_no_overrides}(this, {cls}, '{cls}', __allOverrides_{cls});",
                cls = class.name,
            ));
            body.push("    }".into());
        }
        if candidate.nullable {
            body.push(format!("    const _inst = {};", candidate.call_expr));
            body.push(format!(
                "    if (_inst === null) throw new Error('Failed to construct {}: activation factory returned null');",
                class.name
            ));
            body.push("    this._obj = _inst._obj;".into());
        } else {
            body.push(format!("    this._obj = {}._obj;", candidate.call_expr));
        }
        body.push("    return;".into());
        body.push("}".into());
    }
    body.push(format!(
        "throw new TypeError('No matching constructor for {}.');",
        class.name
    ));
    ProjectedConstructor {
        overloads,
        protected_overloads,
        body_lines: body,
    }
}

fn candidate_type_predicate(
    candidate: &ConstructorCandidate,
    all_candidates: &[ConstructorCandidate],
) -> String {
    candidate_type_conditions(candidate, all_candidates).join(" && ")
}

fn candidate_type_conditions(
    candidate: &ConstructorCandidate,
    all_candidates: &[ConstructorCandidate],
) -> Vec<String> {
    let arity = candidate.param_types.len();
    candidate
        .param_types
        .iter()
        .enumerate()
        .filter_map(|(index, typ)| {
            if candidate.params[index].delegate_wrap.is_some() {
                Some(format!("typeof args[{index}] === 'function'"))
            } else {
                let has_boxable_peer = all_candidates.iter().any(|peer| {
                    peer.param_types.len() == arity
                        && matches!(peer.param_types.get(index), Some(TypeMeta::Object))
                });
                js_type_condition(index, typ, has_boxable_peer)
            }
        })
        .collect()
}

fn predicate_specificity(candidate: &ConstructorCandidate) -> usize {
    candidate
        .param_types
        .iter()
        .map(|typ| match typ {
            TypeMeta::RuntimeClass { .. } | TypeMeta::Array(_) => 3,
            typ if crate::codegen::winrt::is_ibuffer_type(typ) => 2,
            TypeMeta::String
            | TypeMeta::Bool
            | TypeMeta::I8
            | TypeMeta::U8
            | TypeMeta::I16
            | TypeMeta::U16
            | TypeMeta::I32
            | TypeMeta::U32
            | TypeMeta::F32
            | TypeMeta::F64
            | TypeMeta::Char16
            | TypeMeta::I64
            | TypeMeta::U64
            | TypeMeta::Enum { .. }
            | TypeMeta::Delegate { .. } => 2,
            TypeMeta::Object => 0,
            _ => 1,
        })
        .sum()
}

fn js_type_condition(index: usize, typ: &TypeMeta, has_boxable_peer: bool) -> Option<String> {
    let arg = format!("args[{}]", index);
    match typ {
        TypeMeta::String => Some(format!("typeof {} === 'string'", arg)),
        TypeMeta::Bool => Some(format!("typeof {} === 'boolean'", arg)),
        TypeMeta::I64 | TypeMeta::U64 => Some(format!("typeof {} === 'bigint'", arg)),
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::F32
        | TypeMeta::F64
        | TypeMeta::Char16
        | TypeMeta::Enum { .. } => Some(format!("typeof {} === 'number'", arg)),
        TypeMeta::RuntimeClass { name, .. } => {
            Some(format!("{} instanceof {}", arg, ref_marker(name)))
        }
        TypeMeta::Array(inner) => {
            let arr_cond = if has_boxable_peer {
                super::super::render::javascript::helpers::array_match_condition(
                    &arg,
                    array_element_kind(inner),
                )
            } else {
                format!("Array.isArray({arg})")
            };
            if let Some(typed_array) = super::super::method::scalar_typed_array_name(inner) {
                let is_typed = lifetime_marker("isTypedArray");
                Some(format!(
                    "({is_typed}({arg}, '{typed_array}') || {arr_cond} || {arg} instanceof DynWinRtArray)"
                ))
            } else {
                Some(format!("({arr_cond} || {arg} instanceof DynWinRtArray)"))
            }
        }
        TypeMeta::Delegate { .. } => Some(format!("typeof {} === 'function'", arg)),
        typ if crate::codegen::winrt::is_ibuffer_type(typ) => {
            let is_typed = lifetime_marker("isTypedArray");
            Some(format!(
                "({is_typed}({arg}, 'Uint8Array') || _canCast({arg}, WinGuid.parse('{}')))",
                crate::codegen::winrt::IBUFFER_IID
            ))
        }
        TypeMeta::Object => Some(format!(
            "({0} !== undefined && typeof {0} !== 'number' && typeof {0} !== 'bigint')",
            arg
        )),
        TypeMeta::Interface { .. } | TypeMeta::Guid | TypeMeta::Struct { .. } => Some(format!(
            "({0} === null || (typeof {0} === 'object' && !Array.isArray({0}) && !ArrayBuffer.isView({0})))",
            arg
        )),
        TypeMeta::Parameterized { .. } => {
            match super::super::input::CollectionInput::from_type(typ) {
                Some(super::super::input::CollectionInput::Vector(elem)) if has_boxable_peer => {
                    let arr_cond = super::super::render::javascript::helpers::array_match_condition(
                        &arg,
                        array_element_kind(elem),
                    );
                    Some(format!(
                        "({arg} === null || {arr_cond} || (typeof {arg} === 'object' && !Array.isArray({arg}) && !ArrayBuffer.isView({arg}) && !({arg} instanceof Date) && !({arg} instanceof WinGuid)))"
                    ))
                }
                Some(
                    super::super::input::CollectionInput::Vector(_)
                    | super::super::input::CollectionInput::IterableMap(_, _, _),
                ) => Some(format!(
                    "({0} === null || (typeof {0} === 'object' && !ArrayBuffer.isView({0})))",
                    arg
                )),
                _ => Some(format!(
                    "({0} === null || (typeof {0} === 'object' && !Array.isArray({0}) && !ArrayBuffer.isView({0})))",
                    arg
                )),
            }
        }
        TypeMeta::AsyncAction
        | TypeMeta::AsyncActionWithProgress(_)
        | TypeMeta::AsyncOperation(_)
        | TypeMeta::AsyncOperationWithProgress(_, _) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(ts_type: &str, typ: TypeMeta) -> ConstructorCandidate {
        ConstructorCandidate {
            params: vec![ProjectedParam {
                name: "value".into(),
                ts_type: ts_type.into(),
                optional: false,
                delegate_wrap: None,
            }],
            param_types: vec![typ],
            call_expr: String::new(),
            composed_call_expr: None,
            is_protected: false,
            nullable: false,
        }
    }

    #[test]
    fn same_arity_primitive_overloads_are_distinguished() {
        let candidates = vec![
            candidate("string", TypeMeta::String),
            candidate("boolean", TypeMeta::Bool),
        ];
        assert_eq!(supported_candidate_indices(&candidates), [0, 1]);
    }

    #[test]
    fn indistinguishable_overloads_are_not_exposed() {
        let candidates = vec![
            candidate("FirstEnum", TypeMeta::I32),
            candidate("SecondEnum", TypeMeta::U32),
        ];
        assert!(supported_candidate_indices(&candidates).is_empty());
    }

    #[test]
    fn raw_delegates_are_advertised_only_when_arity_dispatch_accepts_them() {
        let native_input =
            "Handler | Omit<HandlerCallable, never> | DynWinRtDelegate | DynWinRtValue";
        let mut handler = candidate(
            native_input,
            TypeMeta::Delegate {
                namespace: "Test".into(),
                name: "Handler".into(),
                iid: String::new(),
            },
        );
        handler.params[0].delegate_wrap = Some(DelegateWrapInfo {
            delegate_name: "Handler".into(),
            callable_type: "HandlerCallable".into(),
            callback_type: "() => void".into(),
            create_function: "HandlerCreate".into(),
        });
        let class = ClassMeta::default();
        let single = constructor_dispatch(&class, std::slice::from_ref(&handler), &[0]);
        assert_eq!(single.overloads[0][0].ts_type, native_input);
        let ambiguous = constructor_dispatch(
            &class,
            &[handler, candidate("unknown", TypeMeta::Object)],
            &[0, 1],
        );
        assert_eq!(
            ambiguous.overloads[0][0].ts_type,
            "Handler | Omit<HandlerCallable, never>"
        );
        assert!(
            ambiguous
                .body_lines
                .iter()
                .any(|line| line.contains("typeof args[0] === 'function'"))
        );
    }

    #[test]
    fn runtime_class_dispatch_uses_lazy_reference_marker() {
        assert_eq!(
            js_type_condition(
                0,
                &TypeMeta::RuntimeClass {
                    namespace: "Contoso".into(),
                    name: "Widget".into(),
                    default_interface: None,
                },
                false,
            ),
            Some("args[0] instanceof __DWRT_REF__Widget__".into())
        );
    }

    #[test]
    fn same_arity_constructors_recognize_all_scalar_typed_arrays_and_exclude_views_from_objects() {
        let i32_arr = js_type_condition(0, &TypeMeta::Array(Box::new(TypeMeta::I32)), false)
            .expect("i32 array predicate");
        assert!(
            i32_arr.contains("__DWRT_REF__$isTypedArray__(args[0], 'Int32Array')"),
            "{i32_arr}"
        );
        let f32_arr = js_type_condition(0, &TypeMeta::Array(Box::new(TypeMeta::F32)), false)
            .expect("f32 array predicate");
        assert!(
            f32_arr.contains("__DWRT_REF__$isTypedArray__(args[0], 'Float32Array')"),
            "{f32_arr}"
        );
        assert_ne!(i32_arr, f32_arr);
        let obj = js_type_condition(0, &TypeMeta::Object, false).expect("object predicate");
        assert!(
            obj.contains("typeof args[0] !== 'number' && typeof args[0] !== 'bigint'"),
            "{obj}"
        );
        let iface = js_type_condition(
            0,
            &TypeMeta::Interface {
                namespace: "Tests".into(),
                name: "IThing".into(),
                iid: "11111111-1111-1111-1111-111111111111".into(),
            },
            false,
        )
        .expect("interface predicate");
        assert!(iface.contains("!ArrayBuffer.isView(args[0])"), "{iface}");
    }

    #[test]
    fn same_arity_parameterized_collection_overloads_distinguish_array_inputs() {
        let iterable_strings = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IIterable".into(),
            piid: "faa585ea-6214-4217-afda-7f46de5869b3".into(),
            args: vec![TypeMeta::String],
        };
        let iterable_kvp = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IIterable".into(),
            piid: "faa585ea-6214-4217-afda-7f46de5869b3".into(),
            args: vec![TypeMeta::Parameterized {
                namespace: "Windows.Foundation.Collections".into(),
                name: "IKeyValuePair".into(),
                piid: "02b51929-c1c4-4a7e-8940-0312b5c18500".into(),
                args: vec![TypeMeta::String, TypeMeta::String],
            }],
        };
        let imap = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IMap".into(),
            piid: "3c2925fe-8519-45c1-aa79-197b6718c1c1".into(),
            args: vec![TypeMeta::String, TypeMeta::String],
        };

        let vec_cond =
            js_type_condition(0, &iterable_strings, false).expect("IIterable<String> guard");
        assert!(!vec_cond.contains("!Array.isArray"), "{vec_cond}");
        assert!(vec_cond.contains("!ArrayBuffer.isView"), "{vec_cond}");

        let kvp_cond =
            js_type_condition(0, &iterable_kvp, false).expect("IIterable<IKeyValuePair> guard");
        assert!(!kvp_cond.contains("!Array.isArray"), "{kvp_cond}");
        assert!(kvp_cond.contains("!ArrayBuffer.isView"), "{kvp_cond}");

        let map_cond = js_type_condition(0, &imap, false).expect("IMap<String, String> guard");
        assert!(map_cond.contains("!Array.isArray"), "{map_cond}");
        assert!(map_cond.contains("!ArrayBuffer.isView"), "{map_cond}");
    }

    #[test]
    fn nullable_activation_factory_guards_constructor_against_null() {
        let class = ClassMeta {
            name: "Probe".into(),
            namespace: "Contoso".into(),
            full_name: "Contoso.Probe".into(),
            ..Default::default()
        };
        let mut nullable_candidate = candidate("string", TypeMeta::String);
        nullable_candidate.call_expr = "Probe.tryCreate(args[0])".into();
        nullable_candidate.nullable = true;
        let ctor = constructor_dispatch(&class, &[nullable_candidate], &[0]);
        let body = ctor.body_lines.join("\n");
        assert!(
            body.contains("const _inst = Probe.tryCreate(args[0]);"),
            "{body}"
        );
        assert!(
            body.contains(
                "if (_inst === null) throw new Error('Failed to construct Probe: activation factory returned null');"
            ),
            "{body}"
        );
        assert!(body.contains("this._obj = _inst._obj;"), "{body}");
    }
}
