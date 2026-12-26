// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python-specific projection finalization for validated Classic-COM IR:
//! `snake_case` naming, Python runtime overload dispatch (`bool` strictly
//! before `int`, all integer widths collapsed into one `Int` shape),
//! deterministic `<snake_name>_at_slot_<N>` disambiguation, and coclass
//! reserved-member checks.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::super::ir::{
    ActivationPlan, ComPrimitive, ComReturnConvention, ComScalarRepr, ComSinkReturnConvention,
    ComType, CopyArguments, CopyResult, ProjectedComCoclass, ProjectedComEnum,
    ProjectedComInterface, ProjectedComMethod, ProjectedComMethodKind, ProjectedComParam,
    ProjectedNativeCompletion,
};
use super::naming::py_method_name;

/// Unambiguous Python runtime type category for same-arity overload dispatch.
///
/// Only shapes that can be distinguished unambiguously with `isinstance(...)`
/// participate in implicit dispatch. All integer widths (`i8..u64`, `isize`,
/// `usize`, `HRESULT`, enums, and integer scalar aliases) collapse to `Int`.
/// `Bool` MUST always be tested strictly before `Int` at runtime because
/// `issubclass(bool, int)` is `True` in Python.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PyDispatchShape {
    /// Checked strictly before `Int` (`isinstance(arg, bool)`).
    Bool,
    /// Checked with `isinstance(arg, int) and not isinstance(arg, bool)`.
    Int,
    /// Checked with `isinstance(arg, (int, float)) and not isinstance(arg, bool)`.
    /// Never coexists with `Int` in the same arity bucket because `int` is
    /// accepted by both `Int` and `Float` parameters in Python.
    Float,
    /// Checked with `isinstance(arg, str)`.
    Str,
    /// Checked with managed COM/object runtime types (non-primitive, non-str).
    Object,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PyOverloadDispatch {
    /// Unique argument count within the overload group.
    Arity,
    /// Same-arity dispatch keyed on the unambiguous Python runtime shape of
    /// `args[key_param_index]`.
    ArityAndShape {
        key_param_index: usize,
        shape: PyDispatchShape,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PyOverloadInfo {
    pub(super) public_name: String,
    pub(super) impl_name: String,
    pub(super) dispatch: PyOverloadDispatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PyProjectedMethod {
    pub(super) semantic: ProjectedComMethod,
    pub(super) py_name: String,
    pub(super) doc: Option<String>,
    pub(super) overload: Option<PyOverloadInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PyProjectedSinkMethod {
    pub(super) vtable_index: usize,
    pub(super) handler_name: String,
    pub(super) return_convention: ComSinkReturnConvention,
    pub(super) output_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PySinkPlan {
    pub(super) methods: Vec<PyProjectedSinkMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::codegen::com) struct PyBorrowedOperation {
    pub(in crate::codegen::com) name: &'static str,
    pub(super) runtime_method: &'static str,
    pub(super) arguments: CopyArguments,
    pub(super) result: CopyResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::codegen::com) struct PyProjectedBorrowedCopy {
    pub(super) descriptor: String,
    pub(in crate::codegen::com) operations: Vec<PyBorrowedOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::codegen::com) struct PyProjectedBorrowedStorage {
    pub(in crate::codegen::com) copy: Option<PyProjectedBorrowedCopy>,
    pub(super) context_effects: BTreeMap<usize, String>,
    pub(super) copy_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PyProjectedInterface {
    pub(super) name: String,
    pub(super) namespace: String,
    pub(super) iid: String,
    pub(super) base_iids: Vec<String>,
    pub(super) is_iunknown_rooted: bool,
    pub(super) methods: Vec<PyProjectedMethod>,
    pub(super) activation: ActivationPlan,
    pub(super) referenced_enums: Vec<ProjectedComEnum>,
    pub(super) flag_enums: BTreeSet<(String, String)>,
    pub(super) sink: Option<PySinkPlan>,
    pub(in crate::codegen::com) borrowed_storage: Option<PyProjectedBorrowedStorage>,
}

#[derive(Debug, Clone)]
pub(in crate::codegen::com) struct PyProjectedNativeCompletion {
    pub(super) plan: ProjectedNativeCompletion,
    pub(in crate::codegen::com) function_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PyProjectedCoclass {
    pub(super) name: String,
    pub(super) namespace: String,
    pub(super) clsid: String,
    pub(super) primary_interface: PyProjectedInterface,
    pub(super) associated_interfaces: Vec<PyProjectedInterface>,
}

/// Exhaustively classify the unambiguous Python runtime shape of a `ComType`
/// for overload dispatch. Returns `None` for any type whose Python input
/// representation overlaps other shapes (GUIDs accept `WinGUID | UUID | str`,
/// pointers/buffers accept `bytes`/`bytearray`/`memoryview`, handles accept
/// `SupportsIndex`, BSTR/strings may be nullable, etc.) so overload grouping
/// fails closed deterministically to `<name>_at_slot_<N>`.
pub(crate) fn dispatch_shape(typ: &ComType) -> Option<PyDispatchShape> {
    match typ {
        ComType::Primitive(ComPrimitive::Bool) | ComType::Win32Bool => Some(PyDispatchShape::Bool),
        ComType::Primitive(
            ComPrimitive::I8
            | ComPrimitive::U8
            | ComPrimitive::I16
            | ComPrimitive::U16
            | ComPrimitive::I32
            | ComPrimitive::U32
            | ComPrimitive::I64
            | ComPrimitive::U64,
        )
        | ComType::NativeIsize
        | ComType::NativeUsize
        | ComType::HResult
        | ComType::Enum { .. } => Some(PyDispatchShape::Int),
        ComType::Primitive(ComPrimitive::F32 | ComPrimitive::F64) => Some(PyDispatchShape::Float),
        ComType::Primitive(ComPrimitive::Char16) | ComType::HString => Some(PyDispatchShape::Str),
        ComType::ScalarAlias { underlying, .. } => match underlying {
            ComScalarRepr::Primitive(ComPrimitive::Bool) => Some(PyDispatchShape::Bool),
            ComScalarRepr::Primitive(
                ComPrimitive::I8
                | ComPrimitive::U8
                | ComPrimitive::I16
                | ComPrimitive::U16
                | ComPrimitive::I32
                | ComPrimitive::U32
                | ComPrimitive::I64
                | ComPrimitive::U64,
            )
            | ComScalarRepr::NativeIsize
            | ComScalarRepr::NativeUsize => Some(PyDispatchShape::Int),
            ComScalarRepr::Primitive(ComPrimitive::F32 | ComPrimitive::F64) => {
                Some(PyDispatchShape::Float)
            }
            ComScalarRepr::Primitive(ComPrimitive::Char16) => Some(PyDispatchShape::Str),
        },
        ComType::ManagedInterface { .. }
        | ComType::DispatchParams
        | ComType::FormatEtc
        | ComType::StgMedium
        | ComType::AudioFormat => Some(PyDispatchShape::Object),
        ComType::Guid
        | ComType::GuidPointer
        | ComType::RawPointer
        | ComType::ExactNullPointer
        | ComType::AllocatorPointer
        | ComType::ConsumedAllocatorPointer
        | ComType::InspectedAllocatorPointer
        | ComType::PointerAlias { .. }
        | ComType::NativePod { .. }
        | ComType::NativePodPointer { .. }
        | ComType::NativeUnionPointer { .. }
        | ComType::Bstr
        | ComType::Variant
        | ComType::VariantByValue
        | ComType::SafeArray { .. }
        | ComType::PropVariant
        | ComType::ExcepInfo
        | ComType::StatStg
        | ComType::CoTaskMemWideString
        | ComType::StringArray { .. }
        | ComType::TypedBuffer { .. }
        | ComType::OwningArray { .. } => None,
    }
}

pub(super) fn finalize_py_interface(
    meta: &ProjectedComInterface,
    flag_enums: &BTreeSet<(String, String)>,
) -> Result<PyProjectedInterface, String> {
    validate_py_surface_names(meta)?;
    let methods = group_py_overloads(meta.methods.clone(), &meta.name)?;
    let borrowed_storage =
        meta.borrowed_storage
            .as_ref()
            .map(|storage| PyProjectedBorrowedStorage {
                copy: storage.copy.as_ref().map(|copy| PyProjectedBorrowedCopy {
                    descriptor: copy.descriptor.clone(),
                    operations: copy
                        .operations
                        .iter()
                        .map(|op| PyBorrowedOperation {
                            name: op.op.snake_name(),
                            runtime_method: op.op.snake_name(),
                            arguments: op.arguments,
                            result: op.result,
                        })
                        .collect(),
                }),
                context_effects: storage.context_effects.clone(),
                copy_only: storage.copy_only,
            });

    let borrowed_names: BTreeSet<&str> = borrowed_storage
        .as_ref()
        .and_then(|storage| storage.copy.as_ref())
        .into_iter()
        .flat_map(|copy| copy.operations.iter().map(|op| op.name))
        .collect();

    for method in &methods {
        let public_name = method
            .overload
            .as_ref()
            .map_or(method.py_name.as_str(), |overload| {
                overload.public_name.as_str()
            });
        let collides_with_wrapper =
            matches!(
                public_name,
                "IID"
                    | "_obj"
                    | "__init__"
                    | "__enter__"
                    | "__exit__"
                    | "_from_com_native"
                    | "from_value"
                    | "release"
            ) || (matches!(meta.activation, ActivationPlan::WinRtFactory { .. })
                && public_name == "create")
                || (meta.sink.is_some()
                    && matches!(
                        public_name,
                        "_sink"
                            | "native_value"
                            | "as_interface"
                            | "sink_handle"
                            | "implementation"
                            | "implement"
                    ))
                || borrowed_names.contains(public_name);
        if collides_with_wrapper {
            return Err(format!(
                "{}.{} projected Python method `{public_name}` conflicts with the COM wrapper API",
                meta.namespace, meta.name
            ));
        }
    }

    let sink = meta.sink.as_ref().map(|sink_plan| {
        let sink_methods = sink_plan
            .methods
            .iter()
            .map(|sink_method| {
                let py_method = methods
                    .iter()
                    .find(|method| method.semantic.vtable_index == sink_method.vtable_index)
                    .expect("validated sink method exists in finalized Python methods");
                let handler_name = py_method.overload.as_ref().map_or_else(
                    || py_method.py_name.clone(),
                    |overload| overload.impl_name.trim_start_matches('_').to_string(),
                );
                PyProjectedSinkMethod {
                    vtable_index: sink_method.vtable_index,
                    handler_name,
                    return_convention: sink_method.return_convention,
                    output_count: sink_method.output_count,
                }
            })
            .collect();
        PySinkPlan {
            methods: sink_methods,
        }
    });

    Ok(PyProjectedInterface {
        name: meta.name.clone(),
        namespace: meta.namespace.clone(),
        iid: meta.iid.clone(),
        base_iids: meta.base_iids.clone(),
        is_iunknown_rooted: meta.is_iunknown_rooted,
        methods,
        activation: meta.activation.clone(),
        referenced_enums: meta.referenced_enums.clone(),
        flag_enums: flag_enums.clone(),
        sink,
        borrowed_storage,
    })
}

pub(in crate::codegen::com) fn finalize_py_native_completion(
    plan: ProjectedNativeCompletion,
) -> PyProjectedNativeCompletion {
    let function_name = py_method_name(&plan.export);
    PyProjectedNativeCompletion {
        plan,
        function_name,
    }
}

fn validate_py_surface_names(meta: &ProjectedComInterface) -> Result<(), String> {
    if meta.sink.is_none() {
        return Ok(());
    }
    let handlers_name = format!("{}Handlers", meta.name);
    let handlers_identity = format!("handlers {}.{}", meta.namespace, meta.name);
    let check = |name: &str, identity: String| {
        if name == handlers_name && identity != handlers_identity {
            return Err(format!(
                "projected Python module identifier `{name}` is ambiguous between `{handlers_identity}` and `{identity}`"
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
                ComReturnConvention::HResult
                | ComReturnConvention::SemanticHResult
                | ComReturnConvention::DispatchInvokeHResult
                | ComReturnConvention::Void => None,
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
                ComType::Primitive(_)
                | ComType::NativeIsize
                | ComType::NativeUsize
                | ComType::Win32Bool
                | ComType::HResult
                | ComType::Guid
                | ComType::GuidPointer
                | ComType::HString
                | ComType::RawPointer
                | ComType::ExactNullPointer
                | ComType::AllocatorPointer
                | ComType::ConsumedAllocatorPointer
                | ComType::InspectedAllocatorPointer
                | ComType::Bstr
                | ComType::Variant
                | ComType::VariantByValue
                | ComType::SafeArray { .. }
                | ComType::PropVariant
                | ComType::DispatchParams
                | ComType::ExcepInfo
                | ComType::StatStg
                | ComType::FormatEtc
                | ComType::StgMedium
                | ComType::AudioFormat
                | ComType::ManagedInterface { .. }
                | ComType::CoTaskMemWideString
                | ComType::StringArray { .. }
                | ComType::OwningArray { .. } => {}
            }
        }
    }
    Ok(())
}

pub(super) fn finalize_py_coclass(
    meta: &ProjectedComCoclass,
    flag_enums: &BTreeSet<(String, String)>,
) -> Result<PyProjectedCoclass, String> {
    let associated_interfaces = meta
        .associated_interfaces
        .iter()
        .map(|interface| finalize_py_interface(interface, flag_enums))
        .collect::<Result<Vec<_>, _>>()?;
    let primary_interface = finalize_py_interface(&meta.primary_interface, flag_enums)?;
    for method in &primary_interface.methods {
        let public_name = method
            .overload
            .as_ref()
            .map_or(method.py_name.as_str(), |overload| {
                overload.public_name.as_str()
            });
        if matches!(
            public_name,
            "CLSID" | "as_interface" | "try_as" | "supports"
        ) {
            return Err(format!(
                "{}.{} primary interface method `{public_name}` conflicts with the coclass interface-view API",
                meta.namespace, meta.name
            ));
        }
    }
    Ok(PyProjectedCoclass {
        name: meta.name.clone(),
        namespace: meta.namespace.clone(),
        clsid: meta.clsid.clone(),
        primary_interface,
        associated_interfaces,
    })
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

pub(super) fn group_py_overloads(
    methods: Vec<ProjectedComMethod>,
    interface_name: &str,
) -> Result<Vec<PyProjectedMethod>, String> {
    let mut py_methods = methods
        .into_iter()
        .map(|semantic| {
            let py_name = py_method_name(&semantic.name);
            let doc = semantic.doc.clone();
            PyProjectedMethod {
                semantic,
                py_name,
                doc,
                overload: None,
            }
        })
        .collect::<Vec<_>>();

    let mut order = Vec::new();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, method) in py_methods.iter().enumerate() {
        groups
            .entry(method.py_name.clone())
            .or_insert_with(|| {
                order.push(method.py_name.clone());
                Vec::new()
            })
            .push(index);
    }

    let mut public_names = py_methods
        .iter()
        .map(|method| method.py_name.clone())
        .collect::<BTreeSet<_>>();
    let mut overloads = vec![None; py_methods.len()];

    for name in &order {
        let indices = &groups[name];
        if indices.len() < 2 {
            continue;
        }
        let mut explicit = false;
        for &index in indices {
            let method = &py_methods[index].semantic;
            if !matches!(
                method.kind,
                ProjectedComMethodKind::Normal | ProjectedComMethodKind::CallerOutputArray { .. }
            ) {
                return Err(format!(
                    "{interface_name}.{name}: cannot project {} overloads sharing the name `{name}` \
                     because at least one is a synthesized/dynamic-IID method, which is not a \
                     safely dispatchable Python shape",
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
                .entry(input_arity(&py_methods[index].semantic))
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
                    PyOverloadInfo {
                        public_name: name.clone(),
                        impl_name: format!(
                            "_{name}_{}",
                            py_methods[bucket[0]].semantic.vtable_index
                        ),
                        dispatch: PyOverloadDispatch::Arity,
                    },
                ));
                continue;
            }
            let key_param_index = (0..arity).find(|&key_index| {
                let mut seen: Vec<PyDispatchShape> = Vec::new();
                let all_distinct = bucket.iter().all(|&index| {
                    let (_, param) = input_params_of(&py_methods[index].semantic)[key_index];
                    if param.nullable {
                        return false;
                    }
                    match dispatch_shape(&param.typ) {
                        Some(shape) if !seen.contains(&shape) => {
                            seen.push(shape);
                            true
                        }
                        _ => false,
                    }
                });
                // In Python, `int` is accepted by both integer and float
                // parameters (and PEP 484 treats `int` as a subtype of `float`),
                // so Int and Float cannot disambiguate the same slot safely.
                all_distinct
                    && !(seen.contains(&PyDispatchShape::Int)
                        && seen.contains(&PyDispatchShape::Float))
            });
            let Some(key_param_index) = key_param_index else {
                explicit = true;
                break;
            };
            for &index in &bucket {
                let (_, param) = input_params_of(&py_methods[index].semantic)[key_param_index];
                let shape =
                    dispatch_shape(&param.typ).expect("validated distinguishable shape above");
                planned.push((
                    index,
                    PyOverloadInfo {
                        public_name: name.clone(),
                        impl_name: format!("_{name}_{}", py_methods[index].semantic.vtable_index),
                        dispatch: PyOverloadDispatch::ArityAndShape {
                            key_param_index,
                            shape,
                        },
                    },
                ));
            }
        }

        if explicit {
            for &index in indices {
                let method = &mut py_methods[index];
                let alias = format!("{name}_at_slot_{}", method.semantic.vtable_index);
                if !public_names.insert(alias.clone()) {
                    return Err(format!(
                        "{interface_name}.{name}: explicit overload name `{alias}` collides with another projected member"
                    ));
                }
                method.py_name = alias;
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

    for (method, overload) in py_methods.iter_mut().zip(overloads) {
        method.overload = overload;
    }
    Ok(py_methods)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::com::ir::{
        ComEnumUnderlying, ComParamDirection, ComReturnConvention, ProjectedComParam,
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
    fn collapses_all_integer_widths_into_explicit_slot_names() {
        let projected = group_py_overloads(
            vec![
                overload_method("SetValue", 3, vec![ComType::Primitive(ComPrimitive::I32)]),
                overload_method("SetValue", 4, vec![ComType::Primitive(ComPrimitive::U64)]),
            ],
            "IExample",
        )
        .unwrap();
        assert_eq!(
            projected
                .iter()
                .map(|m| m.py_name.as_str())
                .collect::<Vec<_>>(),
            ["set_value_at_slot_3", "set_value_at_slot_4"]
        );
        assert!(projected.iter().all(|m| m.overload.is_none()));
    }

    #[test]
    fn int_and_float_same_arity_fail_closed_to_slot_names() {
        let projected = group_py_overloads(
            vec![
                overload_method("SetNumber", 3, vec![ComType::Primitive(ComPrimitive::I32)]),
                overload_method("SetNumber", 4, vec![ComType::Primitive(ComPrimitive::F64)]),
            ],
            "IExample",
        )
        .unwrap();
        assert_eq!(
            projected
                .iter()
                .map(|m| m.py_name.as_str())
                .collect::<Vec<_>>(),
            ["set_number_at_slot_3", "set_number_at_slot_4"]
        );
    }

    #[test]
    fn bool_and_int_same_arity_dispatch_unambiguously() {
        let projected = group_py_overloads(
            vec![
                overload_method("Pick", 3, vec![ComType::Primitive(ComPrimitive::I32)]),
                overload_method("Pick", 4, vec![ComType::Primitive(ComPrimitive::Bool)]),
            ],
            "IExample",
        )
        .unwrap();
        assert!(projected.iter().all(|m| m.py_name == "pick"));
        assert_eq!(
            projected[0].overload.as_ref().unwrap().dispatch,
            PyOverloadDispatch::ArityAndShape {
                key_param_index: 0,
                shape: PyDispatchShape::Int,
            }
        );
        assert_eq!(
            projected[1].overload.as_ref().unwrap().dispatch,
            PyOverloadDispatch::ArityAndShape {
                key_param_index: 0,
                shape: PyDispatchShape::Bool,
            }
        );
    }

    #[test]
    fn distinct_arities_dispatch_by_arity() {
        let projected = group_py_overloads(
            vec![
                overload_method("Reset", 3, Vec::new()),
                overload_method("Reset", 4, vec![ComType::Primitive(ComPrimitive::I32)]),
            ],
            "IExample",
        )
        .unwrap();
        assert!(projected.iter().all(|m| m.py_name == "reset"));
        assert!(
            projected
                .iter()
                .all(|m| m.overload.as_ref().unwrap().dispatch == PyOverloadDispatch::Arity)
        );
    }

    #[test]
    fn enum_and_i32_same_arity_fail_closed_to_slot_names() {
        let projected = group_py_overloads(
            vec![
                overload_method("SetMode", 3, vec![ComType::Primitive(ComPrimitive::I32)]),
                overload_method(
                    "SetMode",
                    4,
                    vec![ComType::Enum {
                        namespace: "Tests".into(),
                        name: "Mode".into(),
                        underlying: ComEnumUnderlying::U32,
                        signed_bit_pattern_input: false,
                    }],
                ),
            ],
            "IExample",
        )
        .unwrap();
        assert_eq!(
            projected
                .iter()
                .map(|m| m.py_name.as_str())
                .collect::<Vec<_>>(),
            ["set_mode_at_slot_3", "set_mode_at_slot_4"]
        );
    }

    #[test]
    fn slot_alias_collision_fails_closed() {
        let err = group_py_overloads(
            vec![
                overload_method("Pick", 3, vec![ComType::Primitive(ComPrimitive::I32)]),
                overload_method("Pick", 4, vec![ComType::Primitive(ComPrimitive::U32)]),
                overload_method("PickAtSlot_3", 5, Vec::new()),
            ],
            "IExample",
        )
        .unwrap_err();
        assert!(
            err.contains("pick_at_slot_3") && err.contains("collides"),
            "{err}"
        );
    }
}
