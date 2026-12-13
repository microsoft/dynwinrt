// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeMap, BTreeSet};

use crate::win32_contracts::{BuilderKind, FieldContract, FunctionEffect, Registry};
use crate::win32_metadata::{
    RawApis, RawBaseType, RawBufferSize, RawCallingConvention, RawDirection, RawFunction,
    RawNamedKind, RawScalar,
};

use super::ir::{
    AbiType, AsyncIoKind, Cleanup, Conversion, Delivery, Direction, EnumDefinition, EnumUnderlying,
    FunctionContract, InputExpression, NativeBuilderFieldKind, NativeLayout, NativeOutputFieldKind,
    OmittedFunction, ProjectedApis, ProjectedAsyncFunction, ProjectedFunction,
    ProjectedNativeBuilder, ProjectedNativeBuilderField, ProjectedNativeOutputField,
    ProjectedOutput, ProjectionResult, ResultContract, ResultOwnership, ResultPolicy, ResultTarget,
    ReturnShape, RuntimeParameter, RuntimePlan, Scalar, StringEncoding, SurfaceParameter,
    SurfaceType, ValueType,
};
use super::model;

pub(super) fn project_apis(raw: &RawApis) -> ProjectionResult {
    let mut async_functions = Vec::new();
    let mut async_names = BTreeSet::new();
    for function in &raw.functions {
        let candidates = raw
            .functions
            .iter()
            .filter(|candidate| candidate.name == function.name)
            .collect::<Vec<_>>();
        if let [function] = candidates.as_slice()
            && let Some(projected) = project_async_function(function)
        {
            async_names.insert(function.name.clone());
            async_functions.push(projected);
        }
    }
    let sync_raw = RawApis {
        namespace: raw.namespace.clone(),
        class_name: raw.class_name.clone(),
        functions: raw
            .functions
            .iter()
            .filter(|function| !async_names.contains(&function.name))
            .cloned()
            .collect(),
    };
    let (contracts, mut omitted) = model::validate_apis(&sync_raw);
    let mut candidate_functions = Vec::new();
    for contract in contracts {
        match project_function(&contract) {
            Ok(function) => {
                candidate_functions.push((contract, function));
            }
            Err(reason) => omitted.push((
                format!("{}.{}::{}", raw.namespace, raw.class_name, contract.name),
                reason,
            )),
        }
    }
    let (mut functions, surviving_enums, native_layouts, layout_omissions) =
        disambiguate_native_layouts(raw, candidate_functions);
    omitted.extend(layout_omissions);
    functions.sort_by(|left, right| left.js_name.cmp(&right.js_name));
    async_functions.sort_by(|left, right| left.js_name.cmp(&right.js_name));
    assign_unicode_aliases(&mut functions);
    let native_builders = project_native_builders(&functions);
    ProjectionResult {
        projected: ProjectedApis {
            namespace: raw.namespace.clone(),
            class_name: raw.class_name.clone(),
            functions,
            enums: surviving_enums.into_values().collect(),
            native_layouts,
            native_builders,
            async_functions,
        },
        omitted: omitted
            .into_iter()
            .map(|(identity, reason)| OmittedFunction { identity, reason })
            .collect(),
    }
}

fn disambiguate_native_layouts(
    raw: &RawApis,
    candidates: Vec<(FunctionContract, ProjectedFunction)>,
) -> (
    Vec<ProjectedFunction>,
    BTreeMap<(String, String), EnumDefinition>,
    BTreeMap<String, NativeLayout>,
    Vec<(String, String)>,
) {
    let mut active = candidates;
    let mut forced_qualified = BTreeSet::<(String, String)>::new();
    let mut omitted = Vec::new();

    let (final_entries, final_symbols) = loop {
        let mut by_key = BTreeMap::<(String, String), NativeLayout>::new();
        let mut unresolvable = BTreeSet::<(String, String)>::new();
        for (_, function) in &active {
            for layout in function_native_layouts(function) {
                let key = (layout.namespace.clone(), layout.name.clone());
                if let Some(existing) = by_key.get(&key) {
                    if existing != layout {
                        unresolvable.insert(key);
                    }
                } else {
                    by_key.insert(key, layout.clone());
                }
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
            let use_qualified = simple_counts.get(name).copied().unwrap_or(0) > 1
                || forced_qualified.contains(&key);
            let symbol = if use_qualified {
                super::render::qualified_layout_symbol(namespace, name)
            } else {
                Some(name.clone())
            };
            match symbol {
                Some(symbol) => {
                    symbol_owners
                        .entry(symbol)
                        .or_default()
                        .push((key, use_qualified));
                }
                None => {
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
                let has_conflict = function_native_layouts(&function)
                    .into_iter()
                    .any(|layout| {
                        unresolvable.contains(&(layout.namespace.clone(), layout.name.clone()))
                    });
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
    (surviving, enums, final_entries, omitted)
}

fn function_native_layouts(function: &ProjectedFunction) -> Vec<&NativeLayout> {
    let mut layouts = Vec::new();
    for input in &function.inputs {
        if let InputExpression::NativeAggregate { layout, .. } = input {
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
    function: &mut ProjectedFunction,
    symbols: &BTreeMap<(String, String), String>,
) {
    let mut reserved_locals = BTreeSet::new();
    for input in &function.inputs {
        if let InputExpression::NativeAggregate {
            parameter_index,
            layout,
            ..
        } = input
            && let Some(symbol) = symbols.get(&(layout.namespace.clone(), layout.name.clone()))
        {
            reserved_locals.insert(format!("_nativeLayout_{symbol}"));
            match &mut function.parameters[*parameter_index].typ {
                SurfaceType::NativeStruct(name) | SurfaceType::NativeUnion(name) => {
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
            reserved_locals.insert(format!("_nativeLayout_{symbol}"));
        }
    }
    if let Some(layout) = &function.runtime.return_aggregate
        && let Some(symbol) = symbols.get(&(layout.namespace.clone(), layout.name.clone()))
    {
        reserved_locals.insert(format!("_nativeLayout_{symbol}"));
        match &mut function.return_shape {
            ReturnShape::Direct {
                typ: SurfaceType::NativeStruct(name) | SurfaceType::NativeUnion(name),
                ..
            } => {
                *name = symbol.clone();
            }
            ReturnShape::Object {
                return_value:
                    Some((SurfaceType::NativeStruct(name) | SurfaceType::NativeUnion(name), _)),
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
                let mut renamed = format!("{}_", parameter.name);
                while !used.insert(renamed.clone()) {
                    renamed.push('_');
                }
                parameter.name = renamed;
            }
        }
    }
}

fn project_async_function(function: &RawFunction) -> Option<ProjectedAsyncFunction> {
    let registry = Registry::builtin().ok()?;
    let entry = registry.function_entry(function)?;
    let policy = registry.function_policy(function).ok()?;
    let _ = policy;
    let (kind, roles) = entry.contracts.iter().find_map(|effect| match effect {
        FunctionEffect::OverlappedIo {
            operation,
            file_parameter,
            buffer_parameter,
            count_parameter,
            transferred_parameter,
            overlapped_parameter,
        } => Some((
            *operation,
            [
                *file_parameter,
                *buffer_parameter,
                *count_parameter,
                *transferred_parameter,
                *overlapped_parameter,
            ],
        )),
        _ => None,
    })?;
    // The runtime primitive implements the five-argument OVERLAPPED ABI; the
    // exact import and parameter roles come from pinned evidence.
    if roles != [0, 1, 2, 3, 4] {
        return None;
    }
    if function.parameters.len() != 5
        || function.calling_convention != RawCallingConvention::System
        || function.variadic
        || !function.architectures.x64
        || !function.architectures.arm64
        || !function.supports_last_error
        || !matches!(
            function.return_type.base,
            RawBaseType::Scalar(RawScalar::Bool32)
        )
    {
        return None;
    }
    let [file, buffer, count, transferred, overlapped] = function.parameters.as_slice() else {
        return None;
    };
    let file_ok = file.direction == RawDirection::In
        && file.typ.pointer_depth == 0
        && matches!(
            &file.typ.base,
            RawBaseType::Named {
                name,
                kind: RawNamedKind::Handle { .. },
                ..
            } if name == "HANDLE"
        );
    let buffer_ok = buffer.direction
        == match kind {
            AsyncIoKind::Read => RawDirection::Out,
            AsyncIoKind::Write => RawDirection::In,
        }
        && buffer.typ.pointer_depth > 0
        && matches!(
            buffer.buffer.as_ref().map(|buffer| &buffer.size),
            Some(RawBufferSize::ByteCountParam(2))
        );
    let count_ok = count.direction == RawDirection::In
        && count.typ.pointer_depth == 0
        && matches!(count.typ.base, RawBaseType::Scalar(RawScalar::U32));
    let transferred_ok = transferred.direction == RawDirection::Out
        && transferred.typ.pointer_depth == 1
        && matches!(transferred.typ.base, RawBaseType::Scalar(RawScalar::U32));
    let overlapped_ok = overlapped.direction == RawDirection::InOut
        && overlapped.nullable
        && overlapped.typ.pointer_depth == 1
        && matches!(
            &overlapped.typ.base,
            RawBaseType::Named {
                name,
                kind: RawNamedKind::NativeStruct { .. },
                ..
            } if name == "OVERLAPPED"
        );
    (file_ok && buffer_ok && count_ok && transferred_ok && overlapped_ok).then(|| {
        ProjectedAsyncFunction {
            js_name: format!("{}Async", camel_case(&function.name)),
            kind,
        }
    })
}

fn project_native_builders(functions: &[ProjectedFunction]) -> Vec<ProjectedNativeBuilder> {
    let mut layouts = BTreeMap::<(String, String), &NativeLayout>::new();
    for function in functions {
        for input in &function.inputs {
            if let InputExpression::NativeAggregate { layout, .. } = input {
                layouts
                    .entry((layout.namespace.clone(), layout.name.clone()))
                    .or_insert(layout);
            }
        }
    }
    layouts
        .into_values()
        .filter_map(project_native_builder)
        .collect()
}

fn project_native_builder(layout: &NativeLayout) -> Option<ProjectedNativeBuilder> {
    let contract = Registry::builtin()
        .ok()?
        .type_entry(&layout.namespace, &layout.name)?
        .aggregate
        .as_ref()?;
    let js_name = match contract.builder? {
        BuilderKind::SecurityAttributes => "SecurityAttributes",
        BuilderKind::StartupInfoAnsi => "StartupInfoA",
        BuilderKind::StartupInfoWide => "StartupInfoW",
        BuilderKind::ProcessInformation => "ProcessInformation",
    };
    let surface_name = |name: &str| {
        for prefix in ["lp", "dw", "b", "h"] {
            if let Some(rest) = name.strip_prefix(prefix)
                && rest.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            {
                return lower_first(rest);
            }
        }
        lower_first(name)
    };
    let mut fields = Vec::new();
    let mut outputs = Vec::new();
    for field in &contract.fields {
        let native_name = field.name.clone();
        let surface_name = surface_name(&field.name);
        match field.contract {
            FieldContract::RetainedPointer { nullable, optional } => {
                fields.push(ProjectedNativeBuilderField {
                    native_name,
                    surface_name,
                    kind: NativeBuilderFieldKind::DataPointer { nullable },
                    optional,
                })
            }
            FieldContract::BooleanInput { optional } => fields.push(ProjectedNativeBuilderField {
                native_name,
                surface_name,
                kind: NativeBuilderFieldKind::Boolean,
                optional,
            }),
            FieldContract::OwnedHandle { cleanup } => outputs.push(ProjectedNativeOutputField {
                native_name,
                surface_name,
                kind: NativeOutputFieldKind::Resource { cleanup },
            }),
            FieldContract::OutputU32 {} => outputs.push(ProjectedNativeOutputField {
                native_name,
                surface_name,
                kind: NativeOutputFieldKind::U32,
            }),
            FieldContract::NullPointer {} | FieldContract::BorrowedHandle {} => {}
        }
    }
    Some(ProjectedNativeBuilder {
        layout_namespace: layout.namespace.clone(),
        layout_name: layout.name.clone(),
        js_name: js_name.into(),
        size_field: contract.size_field.clone(),
        fields,
        outputs,
    })
}

pub(super) fn project_function(contract: &FunctionContract) -> Result<ProjectedFunction, String> {
    model::validate_call_contract(contract)?;
    let count_buffers = count_buffer_relations(contract)?;
    let mut input_names = reserved_input_bindings(contract);
    let mut output_names = BTreeSet::from([
        "status".to_string(),
        "result".to_string(),
        "lastError".to_string(),
    ]);
    let mut parameters = Vec::<SurfaceParameter>::new();
    let mut native_surface = vec![None; contract.parameters.len()];
    let mut inputs = Vec::<InputExpression>::new();
    let mut runtime_parameters = Vec::<RuntimeParameter>::new();

    for (index, parameter) in contract.parameters.iter().enumerate() {
        let is_buffer_count = count_buffers.contains_key(&index);
        if should_surface_input(parameter, is_buffer_count) {
            let surface_index = parameters.len();
            let minimum_bytes = parameter
                .buffer
                .as_ref()
                .and_then(|buffer| {
                    buffer.constant_count.map(|count| {
                        count.checked_mul(buffer.element_size).ok_or_else(|| {
                            format!("buffer `{}` fixed size overflows usize", parameter.name)
                        })
                    })
                })
                .transpose()?
                .or(matches!(parameter.typ, ValueType::GuidPointer).then_some(16));
            parameters.push(SurfaceParameter {
                name: unique_name(input_name(&parameter.name, surface_index), &mut input_names),
                typ: if parameter.consumes_resource {
                    SurfaceType::ManagedResource
                } else if parameter.null_null_terminated
                    && matches!(parameter.typ, ValueType::StringPointer(_))
                {
                    match parameter.typ {
                        ValueType::StringPointer(encoding) => SurfaceType::MultiString(encoding),
                        _ => unreachable!("validated NullNullTerminated string pointer"),
                    }
                } else {
                    input_surface_type(&parameter.typ)
                },
                nullable: parameter.nullable,
                minimum_bytes,
                alignment: parameter
                    .buffer
                    .as_ref()
                    .map(|buffer| buffer.element_alignment)
                    .or(matches!(parameter.typ, ValueType::GuidPointer).then_some(4)),
            });
            native_surface[index] = Some(surface_index);
        }
    }

    for (index, parameter) in contract.parameters.iter().enumerate() {
        let reserved_pointer =
            parameter.reserved && matches!(parameter.typ, ValueType::DataPointer);
        let surface_index = native_surface[index];

        let runtime = if let ValueType::NativeStruct { layout } = &parameter.typ {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: false,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: Some(layout.clone()),
                pointee_aggregate: None,
            }
        } else if let ValueType::NativeStructPointer { layout }
        | ValueType::NativeUnionPointer { layout } = &parameter.typ
        {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: (parameter.direction != Direction::In
                    && !layout.output_fields.is_empty())
                .then(|| layout.clone()),
            }
        } else if matches!(parameter.typ, ValueType::ScalarPointer { .. }) {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if matches!(parameter.typ, ValueType::GuidPointer) {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if matches!(parameter.typ, ValueType::NullPointer) {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: true,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if matches!(parameter.typ, ValueType::ComInterface { .. }) {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if matches!(parameter.typ, ValueType::StringPointerPointer(_)) {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if parameter.buffer.is_some() {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if reserved_pointer {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: true,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if parameter.pointer_depth == 0 {
            RuntimeParameter {
                abi: parameter.abi,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: parameter.consumes_resource,
                resource_cleanup: parameter.resource_cleanup,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else {
            RuntimeParameter {
                abi: parameter.abi,
                direction: parameter.direction,
                nullable: parameter.nullable,
                cleanup: parameter.cleanup,
                consumes_resource: parameter.consumes_resource,
                resource_cleanup: if matches!(parameter.direction, Direction::In | Direction::InOut)
                {
                    parameter.resource_cleanup
                } else {
                    Cleanup::None
                },
                aggregate: None,
                pointee_aggregate: None,
            }
        };

        if matches!(runtime.direction, Direction::In | Direction::InOut) {
            let expression = if parameter.reserved {
                if runtime.abi == AbiType::Pointer {
                    InputExpression::NullPointer
                } else {
                    InputExpression::Zero(runtime.abi)
                }
            } else if let ValueType::NativeStruct { layout } = &parameter.typ {
                InputExpression::NativeAggregate {
                    parameter_index: surface_index.ok_or_else(|| {
                        format!(
                            "native aggregate parameter `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    layout: layout.clone(),
                    nullable: false,
                    by_value: true,
                }
            } else if let ValueType::NativeStructPointer { layout }
            | ValueType::NativeUnionPointer { layout } = &parameter.typ
            {
                InputExpression::NativeAggregate {
                    parameter_index: surface_index.ok_or_else(|| {
                        format!(
                            "native aggregate parameter `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    layout: layout.clone(),
                    nullable: parameter.nullable,
                    by_value: false,
                }
            } else if let ValueType::ScalarPointer { scalar } = parameter.typ {
                InputExpression::ScalarPointer {
                    parameter_index: surface_index.ok_or_else(|| {
                        format!(
                            "scalar pointer parameter `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    scalar,
                    nullable: parameter.nullable,
                }
            } else if let ValueType::ComInterface { iid, .. } = &parameter.typ {
                InputExpression::ComInterface {
                    parameter_index: surface_index.ok_or_else(|| {
                        format!(
                            "COM interface parameter `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    iid: iid.clone(),
                }
            } else if let ValueType::StringPointerPointer(encoding) = parameter.typ {
                InputExpression::StringPointerPointer {
                    parameter_index: surface_index.ok_or_else(|| {
                        format!(
                            "string pointer slot `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    encoding,
                    nullable: parameter.nullable,
                }
            } else if matches!(parameter.typ, ValueType::NullPointer) {
                InputExpression::NullPointer
            } else if let Some(buffer_index) = count_buffers.get(&index).copied() {
                let buffer = &contract.parameters[buffer_index];
                let buffer_surface = native_surface[buffer_index]
                    .ok_or_else(|| format!("buffer `{}` has no projected input", buffer.name))?;
                let buffer_contract = buffer.buffer.as_ref().expect("count relation");
                InputExpression::BufferLength {
                    parameter_index: buffer_surface,
                    divisor: if buffer_contract.count_is_bytes {
                        1
                    } else {
                        buffer_contract.element_size
                    },
                    abi: parameter.abi,
                }
            } else {
                let surface = surface_index.ok_or_else(|| {
                    format!(
                        "input parameter `{}` has no projected input",
                        parameter.name
                    )
                })?;
                InputExpression::Surface {
                    parameter_index: surface,
                    conversion: input_conversion(parameter, &contract.enums),
                }
            };
            inputs.push(expression);
        }

        runtime_parameters.push(runtime);
    }

    let mut runtime = RuntimePlan {
        dll: contract.dll.clone(),
        entry_point: contract.entry_point.clone(),
        parameters: runtime_parameters,
        return_abi: contract.return_abi,
        return_aggregate: contract.return_aggregate.clone(),
        return_cleanup: contract.return_cleanup,
        success_rule: contract.success_rule,
        capture_last_error: contract.capture_last_error,
        calling_convention: contract.calling_convention,
        call_contract: contract.call_contract.clone(),
    };
    // Caller-owned aggregates remain physical inputs, but their declared field
    // results must survive lowering without inventing native output cells.
    let shape = runtime.signature_shape(64);
    for (index, parameter) in contract.parameters.iter().enumerate() {
        if let ValueType::NativeStructPointer { layout } | ValueType::NativeUnionPointer { layout } =
            &parameter.typ
            && parameter.direction != Direction::In
            && shape.parameters[index].result_fields.len() != layout.output_fields.len()
        {
            return Err("win32.contract-shape-conflict: aggregate result fields were lost during physical pointer lowering".into());
        }
    }
    runtime.call_contract = contract
        .call_contract
        .upgrade_metadata(&shape)
        .map_err(|error| error.to_string())?;
    if contract.call_contract.version == dynwinrt_win32_contracts::LEGACY_VERSION {
        for result in &mut runtime.call_contract.results {
            if matches!(result.target, ResultTarget::AggregateField { .. }) {
                result.on_failure = ResultPolicy::Undefined {};
            }
        }
    }
    for evidence in &contract.result_contracts {
        let result = runtime.call_contract.results.iter_mut()
            .find(|result| result.target == evidence.target)
            .ok_or("win32.contract-shape-conflict: result evidence does not target a declared native result")?;
        *result = evidence.clone();
    }
    runtime
        .call_contract
        .validate_signature(&shape)
        .map_err(|error| error.to_string())?;

    let outputs = contract
        .parameters
        .iter()
        .zip(&runtime.parameters)
        .enumerate()
        .filter(|(_, (_, parameter))| parameter.direction != Direction::In)
        .enumerate()
        .map(|(output_index, (index, (parameter, _)))| {
            let result = runtime
                .call_contract
                .result(ResultTarget::Parameter { index })
                .expect("validated native output policy");
            let (typ, conversion) =
                project_result(&parameter.typ, output_surface_type(parameter), result);
            ProjectedOutput {
                name: unique_name(output_name(parameter), &mut output_names),
                output_index,
                typ,
                conversion,
                may_be_unavailable: result.may_be_unavailable(),
            }
        })
        .collect::<Vec<_>>();
    let return_policy = runtime.call_contract.result(ResultTarget::Return {});
    let return_may_be_unavailable = return_policy.is_some_and(ResultContract::may_be_unavailable);
    let projected_return = contract.return_type.as_ref().map(|typ| {
        project_result(
            typ,
            input_surface_type(typ),
            return_policy.expect("validated native return policy"),
        )
    });
    let return_shape = if contract.return_is_status {
        ReturnShape::Object {
            status: true,
            return_value: None,
            return_may_be_unavailable,
            outputs,
            last_error: contract.capture_last_error,
        }
    } else if !outputs.is_empty() || contract.capture_last_error {
        ReturnShape::Object {
            status: false,
            return_value: projected_return,
            return_may_be_unavailable,
            outputs,
            last_error: contract.capture_last_error,
        }
    } else if let Some((typ, conversion)) = projected_return {
        ReturnShape::Direct {
            typ,
            conversion,
            may_be_unavailable: return_may_be_unavailable,
        }
    } else {
        ReturnShape::Void
    };

    Ok(ProjectedFunction {
        metadata_name: contract.name.clone(),
        js_name: camel_case(&contract.name),
        unicode_alias: None,
        parameters,
        inputs,
        runtime,
        return_shape,
        subsystem: contract.subsystem,
    })
}

fn count_buffer_relations(contract: &FunctionContract) -> Result<BTreeMap<usize, usize>, String> {
    let mut relations = BTreeMap::new();
    for (buffer_index, parameter) in contract.parameters.iter().enumerate() {
        let Some(count_index) = parameter
            .buffer
            .as_ref()
            .and_then(|buffer| buffer.count_parameter)
        else {
            continue;
        };
        if let Some(existing) = relations.insert(count_index, buffer_index)
            && existing != buffer_index
        {
            return Err(format!(
                "count parameter {} controls multiple buffers; grouped buffer projection is not implemented",
                contract.parameters[count_index].name
            ));
        }
    }
    Ok(relations)
}

fn should_surface_input(parameter: &super::ir::ParameterContract, is_buffer_count: bool) -> bool {
    if parameter.reserved || is_buffer_count || matches!(parameter.typ, ValueType::NullPointer) {
        return false;
    }
    parameter.buffer.is_some()
        || matches!(
            &parameter.typ,
            ValueType::NativeStructPointer { .. } | ValueType::NativeUnionPointer { .. }
        )
        || matches!(parameter.typ, ValueType::NativeStruct { .. })
        || matches!(parameter.typ, ValueType::ScalarPointer { .. })
        || matches!(parameter.typ, ValueType::GuidPointer)
        || matches!(parameter.direction, Direction::In | Direction::InOut)
}

fn input_surface_type(typ: &ValueType) -> SurfaceType {
    match typ {
        ValueType::Scalar(Scalar::Bool8 | Scalar::Bool32) => SurfaceType::Boolean,
        ValueType::Scalar(
            Scalar::I64 | Scalar::U64 | Scalar::NativeIsize | Scalar::NativeUsize,
        ) => SurfaceType::BigInt,
        ValueType::Scalar(_) => SurfaceType::Number,
        ValueType::Enum { name, .. } => SurfaceType::Enum(name.clone()),
        ValueType::Handle { name, .. } => SurfaceType::Handle(name.clone()),
        ValueType::DataPointer => SurfaceType::Buffer,
        ValueType::StringPointer(encoding) => SurfaceType::String(*encoding),
        ValueType::FunctionPointer => SurfaceType::BigInt,
        ValueType::NativeStructPointer { layout } => SurfaceType::NativeStruct(layout.name.clone()),
        ValueType::NativeUnionPointer { layout } => SurfaceType::NativeUnion(layout.name.clone()),
        ValueType::NativeStruct { layout } => SurfaceType::NativeStruct(layout.name.clone()),
        ValueType::ScalarPointer { scalar } => scalar_surface_type(*scalar),
        ValueType::GuidPointer => SurfaceType::Buffer,
        ValueType::NullPointer => unreachable!("null-only pointer is hidden"),
        ValueType::ComInterface { name, .. } => SurfaceType::ComInterface(name.clone()),
        ValueType::StringPointerPointer(encoding) => SurfaceType::String(*encoding),
    }
}

fn scalar_surface_type(scalar: Scalar) -> SurfaceType {
    match scalar {
        Scalar::Bool8 | Scalar::Bool32 => SurfaceType::Boolean,
        Scalar::I64 | Scalar::U64 | Scalar::NativeIsize | Scalar::NativeUsize => {
            SurfaceType::BigInt
        }
        Scalar::I8
        | Scalar::U8
        | Scalar::I16
        | Scalar::U16
        | Scalar::I32
        | Scalar::U32
        | Scalar::F32
        | Scalar::F64 => SurfaceType::Number,
    }
}

fn output_surface_type(parameter: &super::ir::ParameterContract) -> SurfaceType {
    match &parameter.typ {
        ValueType::Scalar(Scalar::Bool8 | Scalar::Bool32) => SurfaceType::Boolean,
        ValueType::Scalar(
            Scalar::I64 | Scalar::U64 | Scalar::NativeIsize | Scalar::NativeUsize,
        ) => SurfaceType::BigInt,
        ValueType::Scalar(_) => SurfaceType::Number,
        ValueType::Enum { name, .. } => SurfaceType::Enum(name.clone()),
        ValueType::Handle { name, .. } => SurfaceType::Handle(name.clone()),
        ValueType::DataPointer | ValueType::FunctionPointer => SurfaceType::BigInt,
        ValueType::StringPointer(_) => SurfaceType::BigInt,
        ValueType::NativeStructPointer { layout } => SurfaceType::NativeStruct(layout.name.clone()),
        ValueType::NativeUnionPointer { layout } => SurfaceType::NativeUnion(layout.name.clone()),
        ValueType::NativeStruct { layout } => SurfaceType::NativeStruct(layout.name.clone()),
        ValueType::ScalarPointer { scalar } => scalar_surface_type(*scalar),
        ValueType::GuidPointer => SurfaceType::Buffer,
        ValueType::NullPointer => unreachable!("null-only pointer has no output"),
        ValueType::ComInterface { name, .. } => SurfaceType::ComInterface(name.clone()),
        ValueType::StringPointerPointer(encoding) => SurfaceType::String(*encoding),
    }
}

fn project_result(
    typ: &ValueType,
    value_surface: SurfaceType,
    result: &ResultContract,
) -> (SurfaceType, Conversion) {
    let delivered = || {
        result.policies().filter_map(|policy| match policy {
            ResultPolicy::Defined {
                ownership,
                delivery: Delivery::Deliver,
            } => Some(ownership),
            _ => None,
        })
    };
    let owns = delivered().any(|ownership| matches!(ownership, ResultOwnership::Owned { .. }));
    let borrows = delivered().any(|ownership| matches!(ownership, ResultOwnership::Borrowed {}));
    let aliases =
        delivered().any(|ownership| matches!(ownership, ResultOwnership::AliasInput { .. }));
    if aliases || (owns && borrows) {
        (SurfaceType::ResourceOrHandle, Conversion::ResourceOrHandle)
    } else if owns {
        (SurfaceType::Resource, Conversion::Resource)
    } else {
        (value_surface, return_conversion(typ))
    }
}

fn input_conversion(
    parameter: &super::ir::ParameterContract,
    enums: &[EnumDefinition],
) -> Conversion {
    if parameter.consumes_resource {
        return Conversion::ResourceInput(parameter.resource_cleanup);
    }
    if parameter.null_null_terminated && matches!(parameter.typ, ValueType::StringPointer(_)) {
        return match parameter.typ {
            ValueType::StringPointer(StringEncoding::Wide) => Conversion::WideMultiString,
            ValueType::StringPointer(StringEncoding::Ansi) => Conversion::AnsiMultiString,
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
        return Conversion::U32Flags;
    }
    match &parameter.typ {
        ValueType::Scalar(Scalar::Bool8) => Conversion::Boolean8,
        ValueType::Scalar(Scalar::Bool32) => Conversion::Boolean,
        ValueType::Scalar(Scalar::I8) => Conversion::I8,
        ValueType::Scalar(Scalar::U8) => Conversion::U8,
        ValueType::Scalar(Scalar::I16) => Conversion::I16,
        ValueType::Scalar(Scalar::U16) => Conversion::U16,
        ValueType::Scalar(Scalar::I32) => Conversion::I32,
        ValueType::Scalar(Scalar::U32) => Conversion::U32,
        ValueType::Scalar(Scalar::I64) => Conversion::I64,
        ValueType::Scalar(Scalar::U64) => Conversion::U64,
        ValueType::Scalar(Scalar::F32) => Conversion::F32,
        ValueType::Scalar(Scalar::F64) => Conversion::F64,
        ValueType::Scalar(Scalar::NativeIsize) => Conversion::I64,
        ValueType::Scalar(Scalar::NativeUsize) => Conversion::U64,
        ValueType::Enum { underlying, .. } => match underlying {
            super::ir::EnumUnderlying::I8 => Conversion::I8,
            super::ir::EnumUnderlying::U8 => Conversion::U8,
            super::ir::EnumUnderlying::I16 => Conversion::I16,
            super::ir::EnumUnderlying::U16 => Conversion::U16,
            super::ir::EnumUnderlying::I32 => Conversion::I32,
            super::ir::EnumUnderlying::U32 => Conversion::U32,
        },
        ValueType::Handle { .. } => Conversion::Handle,
        ValueType::DataPointer => Conversion::DataPointer,
        ValueType::StringPointer(StringEncoding::Wide) => Conversion::WideString,
        ValueType::StringPointer(StringEncoding::Ansi) => Conversion::AnsiString,
        ValueType::FunctionPointer => Conversion::BigInt,
        ValueType::NativeStructPointer { .. } | ValueType::NativeUnionPointer { .. } => {
            unreachable!("native aggregate inputs use a dedicated expression")
        }
        ValueType::NativeStruct { .. } => {
            unreachable!("by-value native aggregate inputs use a dedicated expression")
        }
        ValueType::ScalarPointer { .. } => {
            unreachable!("scalar pointer inputs use a dedicated expression")
        }
        ValueType::GuidPointer => Conversion::DataPointer,
        ValueType::NullPointer => unreachable!("null-only pointer has no surface input"),
        ValueType::ComInterface { .. } => {
            unreachable!("COM interface inputs use a dedicated expression")
        }
        ValueType::StringPointerPointer(_) => {
            unreachable!("string pointer slots use a dedicated expression")
        }
    }
}

fn return_conversion(typ: &ValueType) -> Conversion {
    match typ {
        ValueType::Scalar(Scalar::Bool8 | Scalar::Bool32) => Conversion::Boolean,
        ValueType::Scalar(
            Scalar::I64 | Scalar::U64 | Scalar::NativeIsize | Scalar::NativeUsize,
        ) => Conversion::BigInt,
        ValueType::Scalar(_) | ValueType::Enum { .. } => Conversion::Number,
        ValueType::Handle { .. }
        | ValueType::DataPointer
        | ValueType::StringPointer(_)
        | ValueType::FunctionPointer => Conversion::BigInt,
        ValueType::NativeStructPointer { .. } | ValueType::NativeUnionPointer { .. } => {
            unreachable!("native aggregate pointer results are not projected")
        }
        ValueType::NativeStruct { .. } => Conversion::NativeAggregate,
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
    }
}

fn input_name(raw: &str, index: usize) -> String {
    let stripped = strip_prefix(raw);
    safe_identifier(if stripped.is_empty() {
        format!("arg{index}")
    } else {
        lower_first(stripped)
    })
}

fn reserved_input_bindings(contract: &FunctionContract) -> BTreeSet<String> {
    // Parameters must not shadow wrapper locals or the helpers they close over.
    let mut names = [
        "_call",
        "_return",
        "_outputs",
        "_subsystem",
        "_nativeAggregate",
        "_bufferCount",
        "_scalarPointer",
        "_u32Flags",
        "DynWin32",
        "DynWin32Function",
        "BigInt",
        "Number",
        "RangeError",
        "TypeError",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<BTreeSet<_>>();
    names.insert(format!("_bind{}Plan", contract.name));
    for parameter in &contract.parameters {
        match &parameter.typ {
            ValueType::NativeStruct { layout }
            | ValueType::NativeStructPointer { layout }
            | ValueType::NativeUnionPointer { layout } => {
                names.insert(format!("_nativeLayout_{}", layout.name));
            }
            _ => {}
        }
    }
    if let Some(layout) = &contract.return_aggregate {
        names.insert(format!("_nativeLayout_{}", layout.name));
    }
    names
}

fn unique_name(mut name: String, used: &mut BTreeSet<String>) -> String {
    while !used.insert(name.clone()) {
        name.push('_');
    }
    name
}

fn output_name(parameter: &super::ir::ParameterContract) -> String {
    if let ValueType::Handle { name, .. } = &parameter.typ
        && parameter.name.to_ascii_lowercase().ends_with("result")
    {
        return lower_first(name.trim_start_matches('H'));
    }
    let mut name = strip_prefix(&parameter.name).to_string();
    let lower = parameter.name.to_ascii_lowercase();
    if lower.contains("cb") {
        name.push_str("Size");
    } else if lower.contains("cch") || lower.contains("ch") {
        name.push_str("Length");
    }
    if name.eq_ignore_ascii_case("result") {
        name = "value".into();
    }
    safe_identifier(lower_first(&name))
}

fn strip_prefix(value: &str) -> &str {
    for prefix in [
        "lpp", "lpcb", "lpch", "lpcch", "lpdw", "lp", "pp", "phk", "ph", "pcb", "pdw", "pcch",
        "pch", "p",
    ] {
        if let Some(rest) = value.strip_prefix(prefix)
            && rest
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_uppercase())
        {
            return rest;
        }
    }
    value
}

fn lower_first(value: &str) -> String {
    if value
        .chars()
        .all(|character| !character.is_ascii_alphabetic() || character.is_ascii_uppercase())
    {
        return value.to_ascii_lowercase();
    }
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    first.to_ascii_lowercase().to_string() + characters.as_str()
}

fn safe_identifier(value: String) -> String {
    let value = crate::codegen::winrt::javascript::naming::to_camel_case(&value);
    if matches!(value.as_str(), "await" | "status" | "result" | "lastError") {
        format!("{value}_")
    } else {
        value
    }
}

fn camel_case(value: &str) -> String {
    let uppercase = value
        .chars()
        .take_while(|character| character.is_ascii_uppercase())
        .count();
    if uppercase <= 1 {
        return lower_first(value);
    }
    if uppercase == value.len() {
        return value.to_ascii_lowercase();
    }
    value[..uppercase - 1].to_ascii_lowercase() + &value[uppercase - 1..]
}

fn assign_unicode_aliases(functions: &mut [ProjectedFunction]) {
    let names = functions
        .iter()
        .map(|function| function.js_name.clone())
        .collect::<BTreeSet<_>>();
    let mut aliases = BTreeSet::new();
    for function in functions {
        let Some(base) = function.js_name.strip_suffix('W') else {
            continue;
        };
        if !base.is_empty() && !names.contains(base) && aliases.insert(base.to_string()) {
            function.unicode_alias = Some(base.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_name_gets_natural_alias() {
        let mut functions = vec![ProjectedFunction {
            metadata_name: "RegOpenKeyExW".into(),
            js_name: "regOpenKeyExW".into(),
            unicode_alias: None,
            parameters: vec![],
            inputs: vec![],
            runtime: RuntimePlan {
                dll: "advapi32.dll".into(),
                entry_point: "RegOpenKeyExW".into(),
                parameters: vec![],
                return_abi: Some(AbiType::I32),
                return_aggregate: None,
                return_cleanup: Cleanup::None,
                success_rule: super::super::ir::SuccessRule::ReturnZero,
                capture_last_error: false,
                calling_convention: super::super::ir::CallingConvention::System,
                call_contract: super::super::ir::CallContract::default(),
            },
            return_shape: ReturnShape::Object {
                status: true,
                return_may_be_unavailable: false,
                return_value: None,
                outputs: vec![],
                last_error: false,
            },
            subsystem: None,
        }];
        assign_unicode_aliases(&mut functions);
        assert_eq!(functions[0].unicode_alias.as_deref(), Some("regOpenKeyEx"));
    }

    #[test]
    fn javascript_reserved_parameter_names_are_escaped() {
        assert_eq!(input_name("lpIn", 0), "in_");
        assert_eq!(input_name("class", 0), "class_");
        assert_eq!(input_name("eval", 0), "eval_");
        assert_eq!(input_name("arguments", 0), "arguments_");
        assert_eq!(input_name("lpArguments", 0), "arguments_");
        assert_eq!(input_name("await", 0), "await_");
    }
}
