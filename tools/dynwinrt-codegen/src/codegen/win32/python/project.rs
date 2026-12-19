// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python projection of language-neutral lowered Flat Win32 APIs.

use std::collections::{BTreeMap, BTreeSet};

use crate::win32_metadata::{RawApis, RawConstant, RawConstantValue, RawHandleConstant};

use super::super::shared::{
    ir::{
        Direction, EnumDefinition, EnumUnderlying, Enumeration, FunctionContract, LoweredFunction,
        LoweredInput, LoweredParameter, LoweredResultDelivery, NativeLayout, NativeOutputFieldKind,
        OmittedFunction, ParameterContract, Scalar, StringEncoding, ValueType,
    },
    lower,
    metadata::{
        RawStructFieldMap, collect_raw_struct_fields, is_ascii_identifier, is_pod_layout,
        layout_contains_pointers, layout_size_field, lower_native_builder, lower_pod_fields,
        qualified_layout_symbol, record_layout_with_nested,
    },
};
use super::ir::{
    PyAsyncFunction, PyConstant, PyConstantValue, PyConversion, PyFunction, PyInputExpression,
    PyNativeBuilder, PyNativeBuilderField, PyNativeOutputField, PyOpaqueLayout, PyOutputField,
    PyParameter, PyPodField, PyPodStruct, PyProjectedApis, PyProjectionResult, PyReturnShape,
    PySurfaceType,
};
use super::naming::{
    PY_RESERVED_AND_GLOBAL_NAMES, is_py_annotation_builtin, is_py_keyword, py_builder_field_name,
    py_function_name, py_input_name, py_output_name, py_pod_field_name,
    py_subsystem_initializer_name, to_snake_case, unique_name,
};

pub(crate) fn project_apis(raw: &RawApis) -> PyProjectionResult {
    let lowered = lower::lower_apis(raw);
    let mut enumerations = lowered.enumerations;
    for f in &mut enumerations {
        f.name = py_function_name(&f.name);
    }
    let mut async_functions = lowered
        .async_functions
        .into_iter()
        .map(|f| PyAsyncFunction {
            py_name: format!("{}_async", py_function_name(&f.metadata_name)),
            metadata_name: f.metadata_name,
            kind: f.kind,
        })
        .collect::<Vec<_>>();
    let mut omitted = lowered.omitted;
    let candidate_functions = lowered
        .functions
        .into_iter()
        .map(|lowered_fn| {
            let projected = project_lowered_function(&lowered_fn);
            (lowered_fn.contract, projected)
        })
        .collect::<Vec<_>>();

    let (mut functions, surviving_enums, native_layouts, layout_symbols, layout_omissions) =
        disambiguate_native_layouts(raw, candidate_functions, &async_functions, &enumerations);
    omitted.extend(layout_omissions);
    functions.sort_by(|left, right| {
        left.py_name
            .cmp(&right.py_name)
            .then_with(|| left.metadata_name.cmp(&right.metadata_name))
    });
    // Ensure distinct Python function names if two distinct Win32 functions ever
    // normalize to the same snake_case identifier.
    let mut used_fn_names = enumerations
        .iter()
        .map(|f| f.name.clone())
        .collect::<BTreeSet<_>>();
    for f in &async_functions {
        used_fn_names.insert(f.py_name.clone());
    }
    for f in &mut functions {
        if !used_fn_names.insert(f.py_name.clone()) {
            f.py_name = unique_name(f.py_name.clone(), &mut used_fn_names);
        }
    }
    async_functions.sort_by(|left, right| left.py_name.cmp(&right.py_name));

    let raw_field_map = collect_raw_struct_fields(raw);
    let mut native_builders = project_native_builders(&functions, &raw_field_map, &surviving_enums);
    let builder_keys = native_builders
        .iter()
        .map(|b| (b.layout_namespace.clone(), b.layout_name.clone()))
        .collect::<BTreeSet<_>>();

    let mut reserved_alias_names = enumerations
        .iter()
        .map(|f| f.name.clone())
        .collect::<BTreeSet<_>>();
    for (symbol, layout) in &native_layouts {
        if !builder_keys.contains(&(layout.namespace.clone(), layout.name.clone())) {
            reserved_alias_names.insert(symbol.clone());
            reserved_alias_names.insert(format!("create_{}", to_snake_case(symbol)));
        }
    }
    for builder in &native_builders {
        reserved_alias_names.insert(builder.factory_name.clone());
    }
    for reserved in PY_RESERVED_AND_GLOBAL_NAMES {
        reserved_alias_names.insert((*reserved).to_string());
    }
    assign_unicode_aliases(&mut functions, &reserved_alias_names);

    let mut claimed_exports = collect_claimed_exports(
        &functions,
        &async_functions,
        &surviving_enums,
        &native_layouts,
        &native_builders,
    );

    claimed_exports.extend(enumerations.iter().map(|f| f.name.clone()));
    // Assign collision-free result dataclass names for structured return shapes.
    for function in &mut functions {
        if let PyReturnShape::Structured { class_name, .. } = &mut function.return_shape {
            let base = format!("{}Result", function.metadata_name);
            *class_name = unique_name(base, &mut claimed_exports);
        }
    }

    let pod_structs = project_pod_structs(
        &native_layouts,
        &layout_symbols,
        &builder_keys,
        &surviving_enums,
        &raw_field_map,
        &mut claimed_exports,
    );

    let mut opaque_layouts = BTreeMap::new();
    for (symbol, layout) in &native_layouts {
        let key = (layout.namespace.clone(), layout.name.clone());
        if builder_keys.contains(&key) || pod_structs.contains_key(symbol) {
            continue;
        }
        let factory_name = format!("create_{}", to_snake_case(symbol));
        claimed_exports.insert(factory_name.clone());
        opaque_layouts.insert(
            symbol.clone(),
            PyOpaqueLayout {
                symbol: symbol.clone(),
                factory_name,
                contains_pointers: layout_contains_pointers(layout),
            },
        );
    }

    for builder in &mut native_builders {
        if let Some(symbol) = layout_symbols.get(&(
            builder.layout_namespace.clone(),
            builder.layout_name.clone(),
        )) {
            let size_name = format!("{symbol}_SIZE");
            let align_name = format!("{symbol}_ALIGNMENT");
            builder.emit_size_const = claimed_exports.insert(size_name);
            builder.emit_alignment_const = claimed_exports.insert(align_name);
        }
    }

    let claimed_type_names =
        collect_claimed_type_names(&functions, &surviving_enums, &native_layouts, &pod_structs);
    let constants = project_constants(&raw.constants, &mut claimed_exports, &claimed_type_names);

    PyProjectionResult {
        projected: PyProjectedApis {
            namespace: raw.namespace.clone(),
            class_name: raw.class_name.clone(),
            functions,
            enums: surviving_enums.into_values().collect(),
            constants,
            native_layouts,
            pod_structs,
            native_builders,
            opaque_layouts,
            async_functions,
            enumerations,
        },
        omitted: omitted
            .into_iter()
            .map(|(identity, reason)| OmittedFunction { identity, reason })
            .collect(),
    }
}

fn project_lowered_function(lowered: &LoweredFunction) -> PyFunction {
    let contract = &lowered.contract;
    let mut input_names = reserved_input_bindings(contract, &lowered.inputs);
    let mut output_names = BTreeSet::from([
        "status".to_string(),
        "result".to_string(),
        "last_error".to_string(),
    ]);

    let parameters = lowered
        .parameters
        .iter()
        .enumerate()
        .map(|(surface_index, param)| {
            let writable = matches!(param.direction, Direction::Out | Direction::InOut);
            PyParameter {
                name: unique_name(
                    py_input_name(&param.raw_name, surface_index),
                    &mut input_names,
                ),
                typ: if param.requires_managed_resource {
                    PySurfaceType::ManagedResource(param.typ.handle_name())
                } else if param.raw_handle_input {
                    PySurfaceType::RawHandle(param.typ.handle_name().expect("validated raw handle"))
                } else if param.null_null_terminated
                    && matches!(param.typ, ValueType::StringPointer(_))
                {
                    match param.typ {
                        ValueType::StringPointer(encoding) => PySurfaceType::MultiString(encoding),
                        _ => unreachable!("validated NullNullTerminated string pointer"),
                    }
                } else {
                    input_surface_type(&param.typ, writable)
                },
                nullable: param.nullable,
                minimum_bytes: param.minimum_bytes,
                alignment: param.alignment,
            }
        })
        .collect::<Vec<_>>();

    let inputs = lowered
        .inputs
        .iter()
        .map(|input| match input {
            LoweredInput::Surface { surface_index, .. } => PyInputExpression::Surface {
                parameter_index: *surface_index,
                conversion: input_conversion(&lowered.parameters[*surface_index], &contract.enums),
            },
            LoweredInput::BufferLength {
                surface_index,
                divisor,
                abi,
            } => PyInputExpression::BufferLength {
                parameter_index: *surface_index,
                divisor: *divisor,
                abi: *abi,
            },
            LoweredInput::NullPointer => PyInputExpression::NullPointer,
            LoweredInput::FixedIid(bytes) => PyInputExpression::FixedIid(*bytes),
            LoweredInput::Zero(abi) => PyInputExpression::Zero(*abi),
            LoweredInput::NativeAggregate {
                surface_index,
                layout,
                nullable,
                by_value,
            } => PyInputExpression::NativeAggregate {
                parameter_index: *surface_index,
                layout: layout.clone(),
                nullable: *nullable,
                by_value: *by_value,
            },
            LoweredInput::ScalarPointer {
                surface_index,
                scalar,
                nullable,
            } => PyInputExpression::ScalarPointer {
                parameter_index: *surface_index,
                scalar: *scalar,
                nullable: *nullable,
            },
            LoweredInput::ComInterface {
                surface_index,
                iid,
                call_scoped,
            } => PyInputExpression::ComInterface {
                parameter_index: *surface_index,
                iid: iid.clone(),
                call_scoped: *call_scoped,
            },
            LoweredInput::StringPointerPointer {
                surface_index,
                encoding,
                nullable,
            } => PyInputExpression::StringPointerPointer {
                parameter_index: *surface_index,
                encoding: *encoding,
                nullable: *nullable,
            },
        })
        .collect::<Vec<_>>();

    let outputs = lowered
        .outputs
        .iter()
        .map(|output| {
            let parameter = &contract.parameters[output.native_parameter_index];
            let (typ, conversion) = project_result(
                &output.typ,
                output_surface_type(parameter),
                &output.delivery,
            );
            PyOutputField {
                name: unique_name(py_output_name(parameter), &mut output_names),
                output_index: output.output_index,
                typ,
                conversion,
                may_be_unavailable: output.may_be_unavailable,
            }
        })
        .collect::<Vec<_>>();

    let projected_return = lowered
        .return_value
        .as_ref()
        .map(|ret| project_result(&ret.typ, input_surface_type(&ret.typ, false), &ret.delivery));

    let return_shape = if contract.return_is_status {
        PyReturnShape::Structured {
            class_name: format!("{}Result", contract.name),
            status: true,
            return_value: None,
            return_may_be_unavailable: lowered.return_may_be_unavailable,
            outputs,
            last_error: contract.capture_last_error,
        }
    } else if !outputs.is_empty() || contract.capture_last_error {
        PyReturnShape::Structured {
            class_name: format!("{}Result", contract.name),
            status: false,
            return_value: projected_return,
            return_may_be_unavailable: lowered.return_may_be_unavailable,
            outputs,
            last_error: contract.capture_last_error,
        }
    } else if let Some((typ, conversion)) = projected_return {
        PyReturnShape::Direct {
            typ,
            conversion,
            may_be_unavailable: lowered.return_may_be_unavailable,
        }
    } else {
        PyReturnShape::Void
    };

    PyFunction {
        metadata_name: contract.name.clone(),
        py_name: py_function_name(&contract.name),
        unicode_alias: None,
        parameters,
        inputs,
        runtime: lowered.runtime.clone(),
        return_shape,
        subsystem: contract.subsystem,
    }
}

fn disambiguate_native_layouts(
    raw: &RawApis,
    candidates: Vec<(FunctionContract, PyFunction)>,
    async_functions: &[PyAsyncFunction],
    enumerations: &[Enumeration],
) -> (
    Vec<PyFunction>,
    BTreeMap<(String, String), EnumDefinition>,
    BTreeMap<String, NativeLayout>,
    BTreeMap<(String, String), String>,
    Vec<(String, String)>,
) {
    let mut active = candidates;
    let mut forced_qualified = BTreeSet::<(String, String)>::new();
    let mut omitted = Vec::new();

    let (final_entries, final_symbols) = loop {
        let mut higher_priority = BTreeSet::new();
        higher_priority.extend(enumerations.iter().map(|f| f.name.clone()));
        for f in async_functions {
            higher_priority.insert(f.py_name.clone());
        }
        for (contract, function) in &active {
            higher_priority.insert(function.py_name.clone());
            if let Some(subsystem) = function.subsystem {
                higher_priority.insert(py_subsystem_initializer_name(subsystem).to_string());
            }
            for definition in &contract.enums {
                higher_priority.insert(definition.name.clone());
            }
        }
        for reserved in PY_RESERVED_AND_GLOBAL_NAMES {
            higher_priority.insert((*reserved).to_string());
        }

        let mut by_key = BTreeMap::<(String, String), NativeLayout>::new();
        let mut unresolvable = BTreeSet::<(String, String)>::new();
        for rect in enumerations.iter().filter_map(|f| f.rect.as_ref()) {
            record_layout_with_nested(rect, &mut by_key, &mut unresolvable);
        }
        for (_, function) in &active {
            for layout in function_native_layouts(function) {
                record_layout_with_nested(layout, &mut by_key, &mut unresolvable);
            }
        }

        let mut simple_counts = BTreeMap::<String, usize>::new();
        for (_, name) in by_key.keys() {
            *simple_counts.entry(name.clone()).or_default() += 1;
        }

        let mut symbol_owners = BTreeMap::<String, Vec<((String, String), bool)>>::new();
        for (namespace, name) in by_key.keys() {
            let key = (namespace.clone(), name.clone());
            if unresolvable.contains(&key) {
                continue;
            }
            let factory = format!("create_{}", to_snake_case(name));
            let collides_higher =
                higher_priority.contains(name) || higher_priority.contains(&factory);
            let use_qualified = simple_counts.get(name).copied().unwrap_or(0) > 1
                || collides_higher
                || forced_qualified.contains(&key);
            let symbol = if use_qualified {
                qualified_layout_symbol(namespace, name)
            } else {
                Some(name.clone())
            };
            match symbol {
                Some(symbol)
                    if !higher_priority.contains(&symbol)
                        && !higher_priority
                            .contains(&format!("create_{}", to_snake_case(&symbol))) =>
                {
                    symbol_owners
                        .entry(symbol)
                        .or_default()
                        .push((key, use_qualified));
                }
                _ => {
                    unresolvable.insert(key);
                }
            }
        }

        let mut promoted = false;
        for owners in symbol_owners.values() {
            if owners.len() <= 1 {
                continue;
            }
            let unqualified = owners
                .iter()
                .filter(|(_, is_qualified)| !*is_qualified)
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            if !unqualified.is_empty() {
                for key in unqualified {
                    promoted |= forced_qualified.insert(key);
                }
            } else {
                for (key, _) in owners {
                    unresolvable.insert(key.clone());
                }
            }
        }

        if !unresolvable.is_empty() {
            let mut next_active = Vec::with_capacity(active.len());
            for (contract, function) in active {
                let mut fn_layouts = BTreeMap::new();
                let mut fn_unresolvable = BTreeSet::new();
                for layout in function_native_layouts(&function) {
                    record_layout_with_nested(layout, &mut fn_layouts, &mut fn_unresolvable);
                }
                let has_conflict = fn_layouts.keys().any(|key| unresolvable.contains(key))
                    || !fn_unresolvable.is_empty();
                if has_conflict {
                    omitted.push((
                        format!("{}.{}::{}", raw.namespace, raw.class_name, contract.name),
                        "referenced native aggregate layout identifier is ambiguous across namespaces"
                            .into(),
                    ));
                } else {
                    next_active.push((contract, function));
                }
            }
            active = next_active;
            continue;
        }

        if promoted {
            continue;
        }

        let mut entries = BTreeMap::new();
        let mut symbols = BTreeMap::new();
        for (symbol, owners) in symbol_owners {
            let [(key, _)] = owners.as_slice() else {
                unreachable!("fixpoint guarantees unique layout symbols");
            };
            let layout = by_key.remove(key).expect("collected layout for key");
            entries.insert(symbol.clone(), layout);
            symbols.insert(key.clone(), symbol);
        }
        break (entries, symbols);
    };

    let mut surviving = Vec::with_capacity(active.len());
    let mut enums = BTreeMap::new();
    for (contract, mut function) in active {
        apply_resolved_layout_symbols(&mut function, &final_symbols);
        for definition in &contract.enums {
            enums.insert(
                (definition.namespace.clone(), definition.name.clone()),
                definition.clone(),
            );
        }
        surviving.push(function);
    }
    (surviving, enums, final_entries, final_symbols, omitted)
}

fn function_native_layouts(function: &PyFunction) -> Vec<&NativeLayout> {
    let mut layouts = Vec::new();
    for input in &function.inputs {
        if let PyInputExpression::NativeAggregate { layout, .. } = input {
            layouts.push(layout);
        }
    }
    for parameter in &function.runtime.parameters {
        if let Some(layout) = &parameter.aggregate {
            layouts.push(layout);
        }
        if let Some(layout) = &parameter.pointee_aggregate {
            layouts.push(layout);
        }
    }
    if let Some(layout) = &function.runtime.return_aggregate {
        layouts.push(layout);
    }
    layouts
}

fn apply_resolved_layout_symbols(
    function: &mut PyFunction,
    symbols: &BTreeMap<(String, String), String>,
) {
    let mut reserved_locals = BTreeSet::new();
    for input in &function.inputs {
        if let PyInputExpression::NativeAggregate {
            parameter_index,
            layout,
            ..
        } = input
            && let Some(symbol) = symbols.get(&(layout.namespace.clone(), layout.name.clone()))
        {
            reserved_locals.insert(format!("_NATIVE_LAYOUT_{symbol}"));
            match &mut function.parameters[*parameter_index].typ {
                PySurfaceType::NativeStruct(name) | PySurfaceType::NativeUnion(name) => {
                    *name = symbol.clone();
                }
                _ => {}
            }
        }
    }
    for parameter in &function.runtime.parameters {
        if let Some(layout) = &parameter.pointee_aggregate
            && let Some(symbol) = symbols.get(&(layout.namespace.clone(), layout.name.clone()))
        {
            reserved_locals.insert(format!("_NATIVE_LAYOUT_{symbol}"));
        }
    }
    if let Some(layout) = &function.runtime.return_aggregate
        && let Some(symbol) = symbols.get(&(layout.namespace.clone(), layout.name.clone()))
    {
        reserved_locals.insert(format!("_NATIVE_LAYOUT_{symbol}"));
        reserved_locals.insert(symbol.clone());
        match &mut function.return_shape {
            PyReturnShape::Direct {
                typ: PySurfaceType::NativeStruct(name) | PySurfaceType::NativeUnion(name),
                ..
            } => {
                *name = symbol.clone();
            }
            PyReturnShape::Structured {
                return_value:
                    Some((PySurfaceType::NativeStruct(name) | PySurfaceType::NativeUnion(name), _)),
                ..
            } => {
                *name = symbol.clone();
            }
            _ => {}
        }
    }
    if !reserved_locals.is_empty() {
        let mut used = reserved_locals.clone();
        for parameter in &function.parameters {
            used.insert(parameter.name.clone());
        }
        for parameter in &mut function.parameters {
            if reserved_locals.contains(&parameter.name) {
                parameter.name = unique_name(format!("{}_", parameter.name), &mut used);
            }
        }
    }
}

fn project_native_builders(
    functions: &[PyFunction],
    raw_field_map: &RawStructFieldMap,
    surviving_enums: &BTreeMap<(String, String), EnumDefinition>,
) -> Vec<PyNativeBuilder> {
    let mut layouts = BTreeMap::<(String, String), &NativeLayout>::new();
    for function in functions {
        for input in &function.inputs {
            if let PyInputExpression::NativeAggregate { layout, .. } = input {
                layouts
                    .entry((layout.namespace.clone(), layout.name.clone()))
                    .or_insert(layout);
            }
        }
    }
    layouts
        .into_values()
        .filter_map(|layout| {
            let lowered = lower_native_builder(layout, raw_field_map, surviving_enums)?;
            let snake_builder = to_snake_case(&lowered.canonical_name);
            let factory_name = format!("create_{snake_builder}");
            let mut used_fields = BTreeSet::new();
            let fields = lowered
                .fields
                .into_iter()
                .map(|field| PyNativeBuilderField {
                    native_name: field.native_name,
                    py_name: py_builder_field_name(&field.stripped_name, &mut used_fields),
                    kind: field.kind,
                    optional: field.optional,
                })
                .collect();
            let mut used_outputs = BTreeSet::new();
            let outputs = lowered
                .outputs
                .into_iter()
                .map(|field| {
                    let py_name = py_builder_field_name(&field.stripped_name, &mut used_outputs);
                    let prefix = match field.kind {
                        NativeOutputFieldKind::U32 => "get",
                        NativeOutputFieldKind::Resource { .. }
                        | NativeOutputFieldKind::OwnedBytes { .. } => "take",
                    };
                    let extractor_name = format!("{prefix}_{snake_builder}_{py_name}");
                    PyNativeOutputField {
                        native_name: field.native_name,
                        py_name,
                        extractor_name,
                        kind: field.kind,
                    }
                })
                .collect();
            Some(PyNativeBuilder {
                layout_namespace: lowered.layout_namespace,
                layout_name: lowered.layout_name,
                canonical_name: lowered.canonical_name,
                factory_name,
                size_field: lowered.size_field,
                fields,
                outputs,
                emit_size_const: false,
                emit_alignment_const: false,
            })
        })
        .collect()
}

fn collect_claimed_exports(
    functions: &[PyFunction],
    async_functions: &[PyAsyncFunction],
    enums: &BTreeMap<(String, String), EnumDefinition>,
    native_layouts: &BTreeMap<String, NativeLayout>,
    native_builders: &[PyNativeBuilder],
) -> BTreeSet<String> {
    let mut claimed = BTreeSet::new();
    for reserved in PY_RESERVED_AND_GLOBAL_NAMES {
        claimed.insert((*reserved).to_string());
    }
    for function in functions {
        claimed.insert(function.py_name.clone());
        if let Some(alias) = &function.unicode_alias {
            claimed.insert(alias.clone());
        }
        if let Some(subsystem) = function.subsystem {
            claimed.insert(py_subsystem_initializer_name(subsystem).to_string());
        }
    }
    for function in async_functions {
        claimed.insert(function.py_name.clone());
    }
    for definition in enums.values() {
        claimed.insert(definition.name.clone());
    }
    let builder_keys = native_builders
        .iter()
        .map(|b| (b.layout_namespace.clone(), b.layout_name.clone()))
        .collect::<BTreeSet<_>>();
    for builder in native_builders {
        claimed.insert(builder.factory_name.clone());
        for field in &builder.outputs {
            claimed.insert(field.extractor_name.clone());
        }
    }
    for (symbol, layout) in native_layouts {
        claimed.insert(symbol.clone());
        let is_builder = builder_keys.contains(&(layout.namespace.clone(), layout.name.clone()));
        if !is_builder {
            claimed.insert(format!("create_{}", to_snake_case(symbol)));
        }
    }
    claimed
}

fn collect_claimed_type_names(
    functions: &[PyFunction],
    enums: &BTreeMap<(String, String), EnumDefinition>,
    native_layouts: &BTreeMap<String, NativeLayout>,
    pod_structs: &BTreeMap<String, PyPodStruct>,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for reserved in PY_RESERVED_AND_GLOBAL_NAMES {
        names.insert((*reserved).to_string());
    }
    for definition in enums.values() {
        names.insert(definition.name.clone());
    }
    for symbol in native_layouts.keys() {
        names.insert(symbol.clone());
    }
    for symbol in pod_structs.keys() {
        names.insert(symbol.clone());
    }
    for function in functions {
        if let PyReturnShape::Structured { class_name, .. } = &function.return_shape {
            names.insert(class_name.clone());
        }
    }
    names
}

fn project_pod_structs(
    native_layouts: &BTreeMap<String, NativeLayout>,
    layout_symbols: &BTreeMap<(String, String), String>,
    builder_keys: &BTreeSet<(String, String)>,
    surviving_enums: &BTreeMap<(String, String), EnumDefinition>,
    raw_field_map: &RawStructFieldMap,
    claimed_exports: &mut BTreeSet<String>,
) -> BTreeMap<String, PyPodStruct> {
    let pod_symbols: BTreeSet<String> = native_layouts
        .iter()
        .filter(|(_, layout)| is_pod_layout(layout, builder_keys))
        .map(|(symbol, _)| symbol.clone())
        .collect();

    let mut result = BTreeMap::new();
    for (symbol, layout) in native_layouts {
        if !pod_symbols.contains(symbol) {
            continue;
        }
        let size_field = layout_size_field(layout);
        let lowered_fields = lower_pod_fields(
            layout,
            size_field.as_deref(),
            layout_symbols,
            &pod_symbols,
            surviving_enums,
            raw_field_map,
        );
        let mut used_names = BTreeSet::new();
        let mut fields = Vec::with_capacity(lowered_fields.len());
        for field in lowered_fields {
            let py_name = py_pod_field_name(&field.native_name, &mut used_names);
            let text_py_name = if field.has_utf16_text {
                Some(py_pod_field_name(
                    &format!("{py_name}_text"),
                    &mut used_names,
                ))
            } else {
                None
            };
            fields.push(PyPodField {
                native_name: field.native_name,
                py_name,
                text_py_name,
                key: field.key,
                count: field.count,
                typ: field.typ,
                semantics: field.semantics,
                readonly: field.readonly,
            });
        }
        let factory_name = format!("create_{}", to_snake_case(symbol));
        let emit_size_const = claimed_exports.insert(format!("{symbol}_SIZE"));
        let emit_alignment_const = claimed_exports.insert(format!("{symbol}_ALIGNMENT"));
        result.insert(
            symbol.clone(),
            PyPodStruct {
                symbol: symbol.clone(),
                factory_name,
                namespace: layout.namespace.clone(),
                name: layout.name.clone(),
                size_field,
                fields,
                emit_size_const,
                emit_alignment_const,
            },
        );
    }
    result
}

fn project_constants(
    raw_constants: &[RawConstant],
    claimed_exports: &mut BTreeSet<String>,
    claimed_type_names: &BTreeSet<String>,
) -> Vec<PyConstant> {
    let mut projected = Vec::new();
    for constant in raw_constants {
        if !constant.architectures.x64 || !constant.architectures.arm64 {
            continue;
        }
        if !is_ascii_identifier(&constant.name)
            || is_py_keyword(&constant.name)
            || is_py_annotation_builtin(&constant.name)
        {
            continue;
        }
        if !claimed_exports.insert(constant.name.clone()) {
            continue;
        }
        let value = match &constant.value {
            RawConstantValue::Bool(v) => PyConstantValue::Bool(*v),
            RawConstantValue::I8(v) => PyConstantValue::Int(i128::from(*v)),
            RawConstantValue::U8(v) => PyConstantValue::Int(i128::from(*v)),
            RawConstantValue::I16(v) => PyConstantValue::Int(i128::from(*v)),
            RawConstantValue::U16(v) => PyConstantValue::Int(i128::from(*v)),
            RawConstantValue::I32(v) => PyConstantValue::Int(i128::from(*v)),
            RawConstantValue::U32(v) => PyConstantValue::Int(i128::from(*v)),
            RawConstantValue::I64(v) | RawConstantValue::Isize(v) => {
                PyConstantValue::Int(i128::from(*v))
            }
            RawConstantValue::U64(v) | RawConstantValue::Usize(v) => {
                PyConstantValue::Int(i128::from(*v))
            }
            RawConstantValue::F32Bits(bits) => PyConstantValue::Float32Bits(*bits),
            RawConstantValue::F64Bits(bits) => PyConstantValue::Float64Bits(*bits),
            RawConstantValue::String(s) => PyConstantValue::String(s.clone()),
            RawConstantValue::Handle { name, value, .. } => {
                let int_val = match value {
                    RawHandleConstant::Signed(v) => i128::from(*v),
                    RawHandleConstant::Unsigned(v) => i128::from(*v),
                };
                if !is_ascii_identifier(name)
                    || is_py_keyword(name)
                    || is_py_annotation_builtin(name)
                    || claimed_type_names.contains(name)
                {
                    PyConstantValue::Int(int_val)
                } else {
                    PyConstantValue::BrandedHandle {
                        handle_name: name.clone(),
                        value: int_val,
                    }
                }
            }
        };
        projected.push(PyConstant {
            name: constant.name.clone(),
            value,
        });
    }
    projected.sort_by(|left, right| left.name.cmp(&right.name));
    projected
}

fn input_surface_type(typ: &ValueType, writable: bool) -> PySurfaceType {
    match typ {
        ValueType::Scalar(Scalar::Bool8 | Scalar::Bool32) => PySurfaceType::Bool,
        ValueType::Scalar(Scalar::F32 | Scalar::F64) => PySurfaceType::Float,
        ValueType::Scalar(_) => PySurfaceType::Int,
        ValueType::Enum { name, .. } => PySurfaceType::Enum(name.clone()),
        ValueType::Handle { name, .. } => PySurfaceType::Handle(name.clone()),
        ValueType::DataPointer => PySurfaceType::Buffer { writable },
        ValueType::StringPointer(encoding) => PySurfaceType::String(*encoding),
        ValueType::FunctionPointer => PySurfaceType::Int,
        ValueType::NativeStructPointer { layout } => {
            PySurfaceType::NativeStruct(layout.name.clone())
        }
        ValueType::NativeUnionPointer { layout } => PySurfaceType::NativeUnion(layout.name.clone()),
        ValueType::NativeStruct { layout } => PySurfaceType::NativeStruct(layout.name.clone()),
        ValueType::ScalarPointer { scalar } => scalar_surface_type(*scalar),
        ValueType::GuidPointer => PySurfaceType::Buffer { writable },
        ValueType::NullPointer => unreachable!("null-only pointer is hidden"),
        ValueType::ComInterface { name, .. } => PySurfaceType::ComInterface(name.clone()),
        ValueType::StringPointerPointer(encoding) => PySurfaceType::String(*encoding),
        ValueType::OwnedStringOut(_) => PySurfaceType::OwnedString { nullable: false },
    }
}

fn scalar_surface_type(scalar: Scalar) -> PySurfaceType {
    match scalar {
        Scalar::Bool8 | Scalar::Bool32 => PySurfaceType::Bool,
        Scalar::F32 | Scalar::F64 => PySurfaceType::Float,
        Scalar::I8
        | Scalar::U8
        | Scalar::I16
        | Scalar::U16
        | Scalar::I32
        | Scalar::U32
        | Scalar::I64
        | Scalar::U64
        | Scalar::NativeIsize
        | Scalar::NativeUsize => PySurfaceType::Int,
    }
}

fn output_surface_type(parameter: &ParameterContract) -> PySurfaceType {
    match &parameter.typ {
        ValueType::Scalar(Scalar::Bool8 | Scalar::Bool32) => PySurfaceType::Bool,
        ValueType::Scalar(Scalar::F32 | Scalar::F64) => PySurfaceType::Float,
        ValueType::Scalar(_) => PySurfaceType::Int,
        ValueType::Enum { name, .. } => PySurfaceType::Enum(name.clone()),
        ValueType::Handle { name, .. } => PySurfaceType::Handle(name.clone()),
        ValueType::DataPointer | ValueType::FunctionPointer | ValueType::StringPointer(_) => {
            PySurfaceType::Int
        }
        ValueType::NativeStructPointer { layout } => {
            PySurfaceType::NativeStruct(layout.name.clone())
        }
        ValueType::NativeUnionPointer { layout } => PySurfaceType::NativeUnion(layout.name.clone()),
        ValueType::NativeStruct { layout } => PySurfaceType::NativeStruct(layout.name.clone()),
        ValueType::ScalarPointer { scalar } => scalar_surface_type(*scalar),
        ValueType::GuidPointer => PySurfaceType::Buffer { writable: true },
        ValueType::NullPointer => unreachable!("null-only pointer has no output"),
        ValueType::ComInterface { name, .. } => PySurfaceType::ComInterface(name.clone()),
        ValueType::StringPointerPointer(encoding) => PySurfaceType::String(*encoding),
        ValueType::OwnedStringOut(_) => PySurfaceType::OwnedString {
            nullable: parameter.nullable,
        },
    }
}

fn project_result(
    typ: &ValueType,
    value_surface: PySurfaceType,
    delivery: &LoweredResultDelivery,
) -> (PySurfaceType, PyConversion) {
    match delivery {
        LoweredResultDelivery::OwnedString { .. } => (value_surface, PyConversion::ToOwnedString),
        LoweredResultDelivery::OwnedCom => (value_surface, PyConversion::ToOwnedCom),
        LoweredResultDelivery::ResourceOrHandle { handle_name } => (
            PySurfaceType::ResourceOrHandle(handle_name.clone()),
            PyConversion::ToResourceOrHandle,
        ),
        LoweredResultDelivery::Resource { handle_name } => (
            PySurfaceType::Resource(handle_name.clone()),
            PyConversion::ToResource,
        ),
        LoweredResultDelivery::Value => (value_surface, return_conversion(typ)),
    }
}

fn input_conversion(parameter: &LoweredParameter, enums: &[EnumDefinition]) -> PyConversion {
    if parameter.requires_managed_resource {
        return PyConversion::ResourceInput(parameter.resource_cleanup);
    }
    if parameter.null_null_terminated && matches!(parameter.typ, ValueType::StringPointer(_)) {
        return match parameter.typ {
            ValueType::StringPointer(StringEncoding::Wide) => PyConversion::WideMultiString,
            ValueType::StringPointer(StringEncoding::Ansi) => PyConversion::AnsiMultiString,
            _ => unreachable!("validated NullNullTerminated string pointer"),
        };
    }
    if let ValueType::Enum {
        namespace,
        name,
        underlying: EnumUnderlying::U32,
    } = &parameter.typ
        && enums.iter().any(|definition| {
            definition.namespace == *namespace && definition.name == *name && definition.is_flags
        })
    {
        return PyConversion::U32Flags;
    }
    let writable = matches!(parameter.direction, Direction::Out | Direction::InOut);
    match &parameter.typ {
        ValueType::Scalar(Scalar::Bool8) => PyConversion::Bool8,
        ValueType::Scalar(Scalar::Bool32) => PyConversion::Bool32,
        ValueType::Scalar(Scalar::I8) => PyConversion::I8,
        ValueType::Scalar(Scalar::U8) => PyConversion::U8,
        ValueType::Scalar(Scalar::I16) => PyConversion::I16,
        ValueType::Scalar(Scalar::U16) => PyConversion::U16,
        ValueType::Scalar(Scalar::I32) => PyConversion::I32,
        ValueType::Scalar(Scalar::U32) => PyConversion::U32,
        ValueType::Scalar(Scalar::I64) => PyConversion::I64,
        ValueType::Scalar(Scalar::U64) => PyConversion::U64,
        ValueType::Scalar(Scalar::F32) => PyConversion::F32,
        ValueType::Scalar(Scalar::F64) => PyConversion::F64,
        ValueType::Scalar(Scalar::NativeIsize) => PyConversion::Isize,
        ValueType::Scalar(Scalar::NativeUsize) => PyConversion::Usize,
        ValueType::Enum { underlying, .. } => match underlying {
            EnumUnderlying::I8 => PyConversion::I8,
            EnumUnderlying::U8 => PyConversion::U8,
            EnumUnderlying::I16 => PyConversion::I16,
            EnumUnderlying::U16 => PyConversion::U16,
            EnumUnderlying::I32 => PyConversion::I32,
            EnumUnderlying::U32 => PyConversion::U32,
        },
        ValueType::Handle { .. } => PyConversion::Handle,
        ValueType::DataPointer | ValueType::GuidPointer => {
            if writable {
                PyConversion::WritableDataPointer
            } else {
                PyConversion::DataPointer
            }
        }
        ValueType::StringPointer(StringEncoding::Wide) => PyConversion::WideString,
        ValueType::StringPointer(StringEncoding::Ansi) => PyConversion::AnsiString,
        ValueType::FunctionPointer => PyConversion::Handle,
        ValueType::NativeStructPointer { .. } | ValueType::NativeUnionPointer { .. } => {
            unreachable!("native aggregate inputs use a dedicated expression")
        }
        ValueType::NativeStruct { .. } => {
            unreachable!("by-value native aggregate inputs use a dedicated expression")
        }
        ValueType::ScalarPointer { .. } => {
            unreachable!("scalar pointer inputs use a dedicated expression")
        }
        ValueType::NullPointer => unreachable!("null-only pointer has no surface input"),
        ValueType::ComInterface { .. } => {
            unreachable!("COM interface inputs use a dedicated expression")
        }
        ValueType::StringPointerPointer(_) => {
            unreachable!("string pointer slots use a dedicated expression")
        }
        ValueType::OwnedStringOut(_) => {
            unreachable!("owned string outputs have no surface input")
        }
    }
}

fn return_conversion(typ: &ValueType) -> PyConversion {
    match typ {
        ValueType::Scalar(Scalar::Bool8 | Scalar::Bool32) => PyConversion::ToBool,
        ValueType::Scalar(Scalar::F32 | Scalar::F64) => PyConversion::ToFloat,
        ValueType::Scalar(_)
        | ValueType::Enum { .. }
        | ValueType::Handle { .. }
        | ValueType::DataPointer
        | ValueType::StringPointer(_)
        | ValueType::FunctionPointer => PyConversion::ToInt,
        ValueType::NativeStructPointer { .. } | ValueType::NativeUnionPointer { .. } => {
            unreachable!("native aggregate pointer results are not projected")
        }
        ValueType::NativeStruct { .. } => PyConversion::ToNativeAggregate,
        ValueType::ScalarPointer { .. } => {
            unreachable!("scalar pointer results are not projected")
        }
        ValueType::GuidPointer => {
            unreachable!("GUID pointer results are caller-owned buffers")
        }
        ValueType::NullPointer => unreachable!("null-only pointer cannot be a return"),
        ValueType::ComInterface { .. } => {
            unreachable!("COM interface returns require ownership projection")
        }
        ValueType::StringPointerPointer(_) => {
            unreachable!("string pointer slot returns require ownership projection")
        }
        ValueType::OwnedStringOut(_) => PyConversion::ToOwnedString,
    }
}

fn reserved_input_bindings(
    contract: &FunctionContract,
    inputs: &[LoweredInput],
) -> BTreeSet<String> {
    let mut names = [
        "_call",
        "_return",
        "_outputs",
        "_subsystem",
        "subsystem",
        "_to_enum",
        "_scalar_pointer",
        "_u32_flags",
        "_u32_flags_int",
        "_dw_operator",
        "_unwrap_native_struct",
        "_DynWin32",
        "_DynWin32Function",
        "_native_struct",
        "_native_struct_value",
        "_to_native_struct",
        "_assert_native_struct_layout",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<BTreeSet<_>>();
    names.insert(format!("_bind_{}_plan", contract.name));
    for input in inputs {
        if let LoweredInput::BufferLength { surface_index, .. } = input {
            names.insert(format!("_buf_len_{surface_index}"));
        }
    }
    for parameter in &contract.parameters {
        match &parameter.typ {
            ValueType::NativeStruct { layout }
            | ValueType::NativeStructPointer { layout }
            | ValueType::NativeUnionPointer { layout } => {
                names.insert(format!("_NATIVE_LAYOUT_{}", layout.name));
            }
            _ => {}
        }
    }
    if let Some(layout) = &contract.return_aggregate {
        names.insert(format!("_NATIVE_LAYOUT_{}", layout.name));
    }
    names
}

fn assign_unicode_aliases(functions: &mut [PyFunction], reserved: &BTreeSet<String>) {
    let names = functions
        .iter()
        .map(|function| function.py_name.clone())
        .collect::<BTreeSet<_>>();
    let mut aliases = BTreeSet::new();
    for function in functions {
        let Some(base_meta) = function.metadata_name.strip_suffix('W') else {
            continue;
        };
        if base_meta.is_empty() {
            continue;
        }
        let alias = py_function_name(base_meta);
        if alias != function.py_name
            && !names.contains(&alias)
            && !reserved.contains(&alias)
            && aliases.insert(alias.clone())
        {
            function.unicode_alias = Some(alias);
        }
    }
}
