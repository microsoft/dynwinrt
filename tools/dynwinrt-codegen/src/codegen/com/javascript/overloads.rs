// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript-specific projection finalization for validated Classic-COM IR:
//! camelCase naming, JS runtime `typeof` overload dispatch, `<name>AtSlot<N>`
//! disambiguation, JS sink handler names, coclass reserved-member checks, and
//! JS borrowed-copy / native-completion public names.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::super::ir::{
    ActivationPlan, ComEnumUnderlying, ComPrimitive, ComReturnConvention, ComScalarRepr,
    ComSinkReturnConvention, ComType, CopyArguments, CopyResult, ProjectedComCoclass,
    ProjectedComEnum, ProjectedComInterface, ProjectedComMethod, ProjectedComMethodKind,
    ProjectedComParam, ProjectedNativeCompletion,
};
use super::naming::camel_case;

/// The JS runtime `typeof`/shape category a validated value uses at a call
/// site. Only types with a single, unambiguous JS shape participate in
/// overload dispatch — anything that can present as more than one shape (or
/// that overlaps another candidate's shape, e.g. `Buffer` inputs being
/// `typeof 'object'` just like a projected COM object) is deliberately left
/// unclassified (`None` from `dispatch_shape`). The projection can emit explicit
/// slot-named entries for validated ordinary methods, but never guesses an
/// implicit dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::codegen::com) enum DispatchShape {
    Boolean,
    Number,
    BigInt,
    String,
    Object,
}

/// How a single method within a JS overload group is selected at a call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OverloadDispatch {
    /// This method is the only overload with this argument count; dispatch by
    /// `arguments.length` alone.
    Arity,
    /// Multiple overloads share this argument count; dispatch by inspecting
    /// the JS shape of the argument at `key_param_index`.
    ArityAndShape {
        key_param_index: usize,
        shape: DispatchShape,
    },
}

/// Identifies a method as one branch of a same-name JS overload set, and how
/// the public dispatcher routes to it. Built once during JS finalization — the
/// renderer only *renders* this decision, it never re-derives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OverloadInfo {
    /// The public JS name shared by every method in the group (e.g. `setOpacity`).
    pub(super) public_name: String,
    /// The private per-branch implementation name (e.g. `_setOpacity_7`).
    pub(super) impl_name: String,
    pub(super) dispatch: OverloadDispatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JsProjectedMethod {
    pub(super) semantic: ProjectedComMethod,
    pub(super) js_name: String,
    pub(super) doc: Option<String>,
    pub(super) overload: Option<OverloadInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JsProjectedSinkMethod {
    pub(super) vtable_index: usize,
    pub(super) handler_name: String,
    pub(super) return_convention: ComSinkReturnConvention,
    pub(super) output_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JsSinkPlan {
    pub(super) methods: Vec<JsProjectedSinkMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::codegen::com) struct JsBorrowedOperation {
    pub(in crate::codegen::com) name: &'static str,
    pub(super) runtime_method: &'static str,
    pub(super) arguments: CopyArguments,
    pub(super) result: CopyResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::codegen::com) struct JsProjectedBorrowedCopy {
    pub(super) descriptor: String,
    pub(in crate::codegen::com) operations: Vec<JsBorrowedOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::codegen::com) struct JsProjectedBorrowedStorage {
    pub(in crate::codegen::com) copy: Option<JsProjectedBorrowedCopy>,
    pub(super) context_effects: BTreeMap<usize, String>,
    pub(super) copy_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::codegen::com) struct JsProjectedInterface {
    pub(super) name: String,
    pub(super) namespace: String,
    pub(super) iid: String,
    pub(super) base_iids: Vec<String>,
    pub(super) is_iunknown_rooted: bool,
    pub(super) methods: Vec<JsProjectedMethod>,
    pub(super) activation: ActivationPlan,
    pub(super) referenced_enums: Vec<ProjectedComEnum>,
    pub(super) sink: Option<JsSinkPlan>,
    pub(in crate::codegen::com) borrowed_storage: Option<JsProjectedBorrowedStorage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::codegen::com) struct JsProjectedCoclass {
    pub(super) name: String,
    pub(super) namespace: String,
    pub(super) clsid: String,
    pub(super) primary_interface: JsProjectedInterface,
    pub(super) associated_interfaces: Vec<JsProjectedInterface>,
}

#[derive(Debug, Clone)]
pub(in crate::codegen::com) struct JsProjectedNativeCompletion {
    pub(super) plan: ProjectedNativeCompletion,
    pub(in crate::codegen::com) function_name: String,
}

/// Classifies the JS runtime shape a validated `ComType` presents as, for
/// overload-dispatch purposes. Returns `None` for any type whose JS
/// representation is ambiguous or overlaps another candidate shape (pointer
/// types accept `Buffer`/`bigint`/`number` in ways that collide with other
/// categories), so overload grouping cannot invent an implicit dispatcher.
pub(in crate::codegen::com) fn dispatch_shape(typ: &ComType) -> Option<DispatchShape> {
    match typ {
        ComType::Primitive(ComPrimitive::Bool) | ComType::Win32Bool => Some(DispatchShape::Boolean),
        ComType::Primitive(
            ComPrimitive::I8
            | ComPrimitive::U8
            | ComPrimitive::I16
            | ComPrimitive::U16
            | ComPrimitive::I32
            | ComPrimitive::U32
            | ComPrimitive::F32
            | ComPrimitive::F64
            | ComPrimitive::Char16,
        )
        | ComType::HResult => Some(DispatchShape::Number),
        ComType::Primitive(ComPrimitive::I64 | ComPrimitive::U64)
        | ComType::NativeIsize
        | ComType::NativeUsize => Some(DispatchShape::BigInt),
        ComType::Guid | ComType::HString => Some(DispatchShape::String),
        ComType::Enum { underlying, .. } => match underlying {
            ComEnumUnderlying::I64 | ComEnumUnderlying::U64 => Some(DispatchShape::BigInt),
            _ => Some(DispatchShape::Number),
        },
        ComType::ScalarAlias { underlying, .. } => match underlying {
            ComScalarRepr::Primitive(ComPrimitive::I64 | ComPrimitive::U64)
            | ComScalarRepr::NativeIsize
            | ComScalarRepr::NativeUsize => Some(DispatchShape::BigInt),
            ComScalarRepr::Primitive(_) => Some(DispatchShape::Number),
        },
        ComType::ManagedInterface { .. }
        | ComType::DispatchParams
        | ComType::FormatEtc
        | ComType::StgMedium
        | ComType::AudioFormat => Some(DispatchShape::Object),
        ComType::RawPointer
        | ComType::ExactNullPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer
        | ComType::GuidPointer
        | ComType::PointerAlias { .. }
        | ComType::NativePod { .. }
        | ComType::NativePodPointer { .. }
        | ComType::NativeUnionPointer { .. }
        | ComType::Variant
        | ComType::VariantByValue
        | ComType::SafeArray { .. }
        | ComType::PropVariant
        | ComType::ExcepInfo
        | ComType::StatStg
        | ComType::Bstr
        | ComType::CoTaskMemWideString
        | ComType::StringArray { .. }
        | ComType::TypedBuffer { .. }
        | ComType::OwningArray { .. } => None,
    }
}

pub(in crate::codegen::com) fn finalize_js_interface(
    meta: &ProjectedComInterface,
) -> Result<JsProjectedInterface, String> {
    validate_js_surface_names(meta)?;
    let methods = group_js_overloads(meta.methods.clone(), &meta.name)?;
    let sink = meta.sink.as_ref().map(|sink_plan| {
        let sink_methods = sink_plan
            .methods
            .iter()
            .map(|sink_method| {
                let js_method = methods
                    .iter()
                    .find(|method| method.semantic.vtable_index == sink_method.vtable_index)
                    .expect("validated sink method exists in finalized JS methods");
                let handler_name = js_method.overload.as_ref().map_or_else(
                    || js_method.js_name.clone(),
                    |overload| overload.impl_name.trim_start_matches('_').to_string(),
                );
                JsProjectedSinkMethod {
                    vtable_index: sink_method.vtable_index,
                    handler_name,
                    return_convention: sink_method.return_convention,
                    output_count: sink_method.output_count,
                }
            })
            .collect();
        JsSinkPlan {
            methods: sink_methods,
        }
    });
    let borrowed_storage =
        meta.borrowed_storage
            .as_ref()
            .map(|storage| JsProjectedBorrowedStorage {
                copy: storage.copy.as_ref().map(|copy| JsProjectedBorrowedCopy {
                    descriptor: copy.descriptor.clone(),
                    operations: copy
                        .operations
                        .iter()
                        .map(|op| JsBorrowedOperation {
                            name: op.op.name(),
                            runtime_method: op.op.name(),
                            arguments: op.arguments,
                            result: op.result,
                        })
                        .collect(),
                }),
                context_effects: storage.context_effects.clone(),
                copy_only: storage.copy_only,
            });
    Ok(JsProjectedInterface {
        name: meta.name.clone(),
        namespace: meta.namespace.clone(),
        iid: meta.iid.clone(),
        base_iids: meta.base_iids.clone(),
        is_iunknown_rooted: meta.is_iunknown_rooted,
        methods,
        activation: meta.activation.clone(),
        referenced_enums: meta.referenced_enums.clone(),
        sink,
        borrowed_storage,
    })
}

pub(in crate::codegen::com) fn finalize_js_coclass(
    meta: &ProjectedComCoclass,
) -> Result<JsProjectedCoclass, String> {
    let associated_interfaces = meta
        .associated_interfaces
        .iter()
        .map(finalize_js_interface)
        .collect::<Result<Vec<_>, _>>()?;
    let primary_interface = finalize_js_interface(&meta.primary_interface)?;
    for method in &primary_interface.methods {
        let public_name = method
            .overload
            .as_ref()
            .map_or(method.js_name.as_str(), |overload| {
                overload.public_name.as_str()
            });
        if matches!(public_name, "as" | "tryAs" | "supports") {
            return Err(format!(
                "{}.{} primary interface method `{public_name}` conflicts with the coclass interface-view API",
                meta.namespace, meta.name
            ));
        }
    }
    Ok(JsProjectedCoclass {
        name: meta.name.clone(),
        namespace: meta.namespace.clone(),
        clsid: meta.clsid.clone(),
        primary_interface,
        associated_interfaces,
    })
}

pub(in crate::codegen::com) fn finalize_js_native_completion(
    plan: ProjectedNativeCompletion,
) -> JsProjectedNativeCompletion {
    let function_name = camel_case(&plan.export);
    JsProjectedNativeCompletion {
        plan,
        function_name,
    }
}

fn validate_js_surface_names(meta: &ProjectedComInterface) -> Result<(), String> {
    if meta.sink.is_none() {
        return Ok(());
    }
    let impl_name = format!("{}Implementation", meta.name);
    let impl_identity = format!("implementation {}.{}", meta.namespace, meta.name);
    let check = |name: &str, identity: String| {
        if name == impl_name && identity != impl_identity {
            return Err(format!(
                "projected module identifier `{name}` is ambiguous between `{impl_identity}` and `{identity}`"
            ));
        }
        Ok(())
    };
    for definition in &meta.referenced_enums {
        check(
            &definition.name,
            format!("enum {}.{}", definition.namespace, definition.name),
        )?;
    }
    for method in &meta.methods {
        for typ in method
            .params
            .iter()
            .map(|param| &param.typ)
            .chain(method.results.iter().map(|result| &result.typ))
            .chain(match &method.return_convention {
                ComReturnConvention::Direct(typ) => Some(typ),
                _ => None,
            })
        {
            match typ {
                ComType::NativePod { layout } | ComType::NativePodPointer { layout } => check(
                    &layout.name,
                    format!("native POD {}.{}", layout.namespace, layout.name),
                )?,
                ComType::NativeUnionPointer { layout } => check(
                    &layout.name,
                    format!("native union {}.{}", layout.namespace, layout.name),
                )?,
                ComType::ScalarAlias {
                    namespace, name, ..
                } => check(name, format!("scalar alias {namespace}.{name}"))?,
                ComType::PointerAlias {
                    namespace, name, ..
                } => check(name, format!("pointer alias {namespace}.{name}"))?,
                ComType::Enum {
                    namespace, name, ..
                } => check(name, format!("enum {namespace}.{name}"))?,
                ComType::TypedBuffer { element } => {
                    if let ComType::NativePod { layout } = element.as_ref() {
                        check(
                            &layout.name,
                            format!("native POD {}.{}", layout.namespace, layout.name),
                        )?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn input_arity(method: &ProjectedComMethod) -> usize {
    method
        .params
        .iter()
        .filter(|param| param.surface_input)
        .count()
}

fn input_params_of(method: &ProjectedComMethod) -> Vec<(usize, &ProjectedComParam)> {
    method
        .params
        .iter()
        .enumerate()
        .filter(|(_, param)| param.surface_input)
        .collect()
}

pub(super) fn group_js_overloads(
    methods: Vec<ProjectedComMethod>,
    interface_name: &str,
) -> Result<Vec<JsProjectedMethod>, String> {
    let mut js_methods = methods
        .into_iter()
        .map(|semantic| {
            let js_name = camel_case(&semantic.name);
            let doc = semantic.doc.clone();
            JsProjectedMethod {
                semantic,
                js_name,
                doc,
                overload: None,
            }
        })
        .collect::<Vec<_>>();

    let mut order = Vec::new();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, method) in js_methods.iter().enumerate() {
        groups
            .entry(method.js_name.clone())
            .or_insert_with(|| {
                order.push(method.js_name.clone());
                Vec::new()
            })
            .push(index);
    }

    let mut public_names = js_methods
        .iter()
        .map(|method| method.js_name.clone())
        .collect::<BTreeSet<_>>();
    let mut overloads = vec![None; js_methods.len()];
    for name in &order {
        let indices = &groups[name];
        if indices.len() < 2 {
            continue;
        }
        let mut explicit = false;
        for &index in indices {
            let method = &js_methods[index].semantic;
            if !matches!(
                method.kind,
                ProjectedComMethodKind::Normal | ProjectedComMethodKind::CallerOutputArray { .. }
            ) {
                return Err(format!(
                    "{interface_name}.{name}: cannot project {} overloads sharing the name `{name}` \
                     because at least one is a synthesized/dynamic-IID method, which is not a \
                     safely dispatchable JS shape",
                    indices.len()
                ));
            }
            if method.string_buffer.is_some() || !method.typed_buffers.is_empty() {
                explicit = true;
            }
        }

        let mut arity_buckets: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &index in indices {
            arity_buckets
                .entry(input_arity(&js_methods[index].semantic))
                .or_default()
                .push(index);
        }

        let mut planned = Vec::new();
        for (arity, bucket) in arity_buckets {
            if explicit {
                break;
            }
            if bucket.len() == 1 {
                planned.push((
                    bucket[0],
                    OverloadInfo {
                        public_name: name.clone(),
                        impl_name: format!(
                            "_{name}_{}",
                            js_methods[bucket[0]].semantic.vtable_index
                        ),
                        dispatch: OverloadDispatch::Arity,
                    },
                ));
                continue;
            }
            let key_param_index = (0..arity).find(|&key_index| {
                let mut seen: Vec<DispatchShape> = Vec::new();
                bucket.iter().all(|&index| {
                    let (_, param) = input_params_of(&js_methods[index].semantic)[key_index];
                    // A nullable slot or GUID object has no single typeof discriminator.
                    if param.is_plain_in_out() && (param.nullable || param.typ == ComType::Guid) {
                        return false;
                    }
                    match dispatch_shape(&param.typ) {
                        Some(shape) if !seen.contains(&shape) => {
                            seen.push(shape);
                            true
                        }
                        _ => false,
                    }
                })
            });
            let Some(key_param_index) = key_param_index else {
                explicit = true;
                break;
            };
            for &index in &bucket {
                let (_, param) = input_params_of(&js_methods[index].semantic)[key_param_index];
                let shape =
                    dispatch_shape(&param.typ).expect("validated distinguishable shape above");
                planned.push((
                    index,
                    OverloadInfo {
                        public_name: name.clone(),
                        impl_name: format!("_{name}_{}", js_methods[index].semantic.vtable_index),
                        dispatch: OverloadDispatch::ArityAndShape {
                            key_param_index,
                            shape,
                        },
                    },
                ));
            }
        }
        if explicit {
            for &index in indices {
                let method = &mut js_methods[index];
                let alias = format!("{name}AtSlot{}", method.semantic.vtable_index);
                if !public_names.insert(alias.clone()) {
                    return Err(format!(
                        "{interface_name}.{name}: explicit overload name `{alias}` collides with another projected member"
                    ));
                }
                method.js_name = alias;
                let note = format!(
                    "Explicit overload of `{name}` at native vtable slot {}. The ambiguous unsuffixed method is not exposed.",
                    method.semantic.vtable_index
                );
                method.doc = Some(match method.doc.take() {
                    Some(doc) => format!("{doc}\n\n{note}"),
                    None => note,
                });
            }
        } else {
            for (index, plan) in planned {
                overloads[index] = Some(plan);
            }
        }
    }

    for (method, overload) in js_methods.iter_mut().zip(overloads) {
        method.overload = overload;
    }
    Ok(js_methods)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::com::ir::{
        BufferCountUnit, ComParamDirection, TypedBufferPlan, TypedBufferRelation,
    };

    fn overload_method(name: &str, slot: usize, types: Vec<ComType>) -> ProjectedComMethod {
        ProjectedComMethod {
            name: name.into(),
            vtable_index: slot,
            params: types
                .into_iter()
                .enumerate()
                .map(|(index, typ)| ProjectedComParam {
                    name: format!("value{index}"),
                    typ,
                    direction: ComParamDirection::In,
                    surface_input: true,
                    surface_result: false,
                    nullable: false,
                })
                .collect(),
            return_convention: ComReturnConvention::HResult,
            results: Vec::new(),
            string_buffer: None,
            typed_buffers: Vec::new(),
            shared_counts: Vec::new(),
            kind: ProjectedComMethodKind::Normal,
            doc: None,
        }
    }

    #[test]
    fn ambiguous_overloads_get_stable_explicit_slot_names() {
        let methods = vec![
            overload_method("Pick", 3, Vec::new()),
            overload_method("Pick", 4, vec![ComType::Primitive(ComPrimitive::I32)]),
            overload_method("Pick", 8, vec![ComType::Primitive(ComPrimitive::F64)]),
        ];
        let projected = group_js_overloads(methods.clone(), "IExample").unwrap();
        assert_eq!(
            projected
                .iter()
                .map(|method| method.js_name.as_str())
                .collect::<Vec<_>>(),
            ["pickAtSlot3", "pickAtSlot4", "pickAtSlot8"]
        );
        assert!(projected.iter().all(|method| method.overload.is_none()));
        assert!(
            projected
                .iter()
                .all(|method| method.semantic.name == "Pick")
        );
        let mut reordered = methods;
        reordered.reverse();
        let reordered = group_js_overloads(reordered, "IExample").unwrap();
        for method in reordered {
            assert_eq!(
                method.js_name,
                format!("pickAtSlot{}", method.semantic.vtable_index)
            );
            assert!(
                method
                    .doc
                    .unwrap()
                    .contains("ambiguous unsuffixed method is not exposed")
            );
        }
    }

    #[test]
    fn in_out_unions_are_not_single_shape_overload_keys() {
        for (typ, nullable) in [(ComType::Guid, false), (ComType::Win32Bool, true)] {
            let mut update = overload_method("Pick", 3, vec![typ]);
            update.params[0].direction = ComParamDirection::InOut;
            update.params[0].nullable = nullable;
            let other = overload_method("Pick", 4, vec![ComType::Primitive(ComPrimitive::I32)]);
            let methods = group_js_overloads(vec![update, other], "IExample").unwrap();
            assert_eq!(methods[0].js_name, "pickAtSlot3");
        }
    }

    #[test]
    fn distinguishable_overload_dispatch_is_unchanged() {
        for methods in [
            vec![
                overload_method("Pick", 3, Vec::new()),
                overload_method("Pick", 4, vec![ComType::Primitive(ComPrimitive::I32)]),
            ],
            vec![
                overload_method("Pick", 3, vec![ComType::Primitive(ComPrimitive::Bool)]),
                overload_method("Pick", 4, vec![ComType::Primitive(ComPrimitive::I32)]),
            ],
        ] {
            let projected = group_js_overloads(methods, "IExample").unwrap();
            assert!(projected.iter().all(|method| method.js_name == "pick"));
            assert!(projected.iter().all(|method| method.overload.is_some()));
        }
    }

    #[test]
    fn explicit_overload_names_never_overwrite_a_declared_member() {
        let error = group_js_overloads(
            vec![
                overload_method("Pick", 3, vec![ComType::Primitive(ComPrimitive::I32)]),
                overload_method("Pick", 4, vec![ComType::Primitive(ComPrimitive::U32)]),
                overload_method("PickAtSlot3", 5, Vec::new()),
            ],
            "IExample",
        )
        .unwrap_err();
        assert!(
            error.contains("pickAtSlot3") && error.contains("collides"),
            "{error}"
        );
    }

    #[test]
    fn explicit_overloads_do_not_relax_synthesized_method_contracts() {
        let ordinary = overload_method("Pick", 3, Vec::new());
        let mut synthesized = overload_method("Pick", 4, Vec::new());
        synthesized.kind = ProjectedComMethodKind::FixedCapacityBytes {
            guid_param_index: 0,
        };
        let error = group_js_overloads(vec![ordinary, synthesized], "IExample").unwrap_err();
        assert!(error.contains("synthesized/dynamic-IID"), "{error}");
    }

    #[test]
    fn buffer_overloads_use_explicit_entries_without_losing_their_plan() {
        let mut buffer = overload_method(
            "Put",
            4,
            vec![ComType::TypedBuffer {
                element: Box::new(ComType::Primitive(ComPrimitive::U8)),
            }],
        );
        buffer.params[0].direction = ComParamDirection::InputBuffer;
        buffer.params.push(ProjectedComParam {
            name: "count".into(),
            typ: ComType::Primitive(ComPrimitive::U32),
            direction: ComParamDirection::In,
            surface_input: false,
            surface_result: false,
            nullable: false,
        });
        let plan = TypedBufferPlan {
            buffer_param_index: 0,
            element: ComType::Primitive(ComPrimitive::U8),
            relation: TypedBufferRelation::Input {
                count_param_index: 1,
                actual_length_param_index: None,
                unit: BufferCountUnit::Bytes,
            },
        };
        buffer.typed_buffers.push(plan.clone());
        let result = group_js_overloads(
            vec![
                overload_method("Put", 3, vec![ComType::Primitive(ComPrimitive::I32)]),
                buffer,
            ],
            "IExample",
        )
        .unwrap();
        assert_eq!(result[0].js_name, "putAtSlot3");
        assert_eq!(result[1].js_name, "putAtSlot4");
        assert_eq!(result[1].semantic.typed_buffers, [plan]);
    }

    #[test]
    fn explicit_overload_javascript_routes_without_runtime_guessing() {
        let interface = ProjectedComInterface {
            name: "IOverloads".into(),
            namespace: "Tests".into(),
            iid: "73552640-8c23-43df-93f7-24d7842430f1".into(),
            base_iids: Vec::new(),
            is_iunknown_rooted: true,
            methods: vec![
                overload_method("Pick", 3, vec![ComType::Primitive(ComPrimitive::I32)]),
                overload_method("Pick", 4, vec![ComType::Primitive(ComPrimitive::F64)]),
            ],
            activation: ActivationPlan::None,
            referenced_enums: Vec::new(),
            sink: None,
            evidence_dependencies: crate::contract_registry::EvidenceDependencies::default(),
            borrowed_storage: None,
        };
        let js_interface = finalize_js_interface(&interface).unwrap();
        let output =
            crate::codegen::com::javascript::render::render_com_interface(&js_interface).unwrap();
        let runtime_source = output
            .extra_files
            .iter()
            .find(|(path, _)| path == "_com_runtime.js")
            .map(|(_, content)| content.as_str())
            .expect("_com_runtime.js must be emitted");
        let source = serde_json::to_string(&output.js).unwrap();
        let runtime_source = serde_json::to_string(runtime_source).unwrap();
        let script = format!(
            r#"
const assert = require('node:assert/strict');
const vm = require('node:vm');
const calls = [];
const registrations = [];
class Sig {{ addIn() {{ return this; }} }}
const nativeRuntime = {{
  DynComMethodSig: Sig,
  WinGuid: {{ parse: value => value }},
  __registerComProjection() {{}},
  DynCom: {{
    i32Type() {{}}, f64Type() {{}}, bindComObject() {{}},
    i32: value => ['i32', value], f64: value => ['f64', value],
    registerIUnknownInterface() {{
      return {{
        addMethodAt(slot, name) {{ registrations.push([slot, name]); return this; }},
        method(slot) {{ return {{ invoke(_object, args) {{ calls.push([slot, args]); }} }}; }}
      }};
    }}
  }}
}};
const comRuntime = {{}};
vm.runInNewContext({runtime_source}, {{ require: require('./tests/com/support.cjs')(nativeRuntime), exports: comRuntime }});
const exported = {{}};
vm.runInNewContext({source}, {{ require: (spec) => spec.endsWith('_com_runtime.js') ? comRuntime : nativeRuntime, exports: exported }});
const raw = {{ cast() {{ return this; }}, release() {{}} }};
const value = exported.IOverloads._fromNative(raw);
assert.equal(value.pick, undefined);
value.pickAtSlot3(7);
value.pickAtSlot4(1.5);
assert.deepEqual(registrations, [[3, 'Pick'], [4, 'Pick']]);
assert.deepEqual(JSON.parse(JSON.stringify(calls)), [[3, [['i32', 7]]], [4, [['f64', 1.5]]]]);
"#
        );
        let result = std::process::Command::new("node")
            .arg("-e")
            .arg(script)
            .output()
            .expect("Node is required for explicit overload routing coverage");
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
