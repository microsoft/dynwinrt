// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript / TypeScript projection of language-neutral lowered Flat Win32
//! functions, constants, POD structs, builders, and OVERLAPPED async I/O.

use std::collections::{BTreeMap, BTreeSet};

use crate::win32_metadata::{RawApis, RawConstant, RawConstantValue, RawHandleConstant};

use super::super::shared::{
    ir::{
        EnumDefinition, EnumUnderlying, Enumeration, FunctionContract, LoweredFunction,
        LoweredInput, LoweredParameter, LoweredResultDelivery, NativeAggregateKind, NativeLayout,
        NativeOutputFieldKind, OmittedFunction, ParameterContract, Scalar, StringEncoding,
        Subsystem, ValueType,
    },
    lower,
    metadata::{
        RawStructFieldMap, collect_raw_struct_fields, is_ascii_identifier, is_pod_layout,
        layout_contains_pointers, layout_size_field, lower_native_builder, lower_pod_fields,
        qualified_layout_symbol, record_layout_with_nested,
    },
};
use super::ir::{
    Conversion, InputExpression, ProjectedApis, ProjectedAsyncFunction, ProjectedConstant,
    ProjectedConstantValue, ProjectedFunction, ProjectedNativeBuilder, ProjectedNativeBuilderField,
    ProjectedNativeOutputField, ProjectedOutput, ProjectedPodField, ProjectedPodStruct,
    ProjectionResult, ReturnShape, SurfaceParameter, SurfaceType,
};

pub(crate) fn project_apis(raw: &RawApis) -> ProjectionResult {
    let lowered = lower::lower_apis(raw);
    let mut enumerations = lowered.enumerations;
    for f in &mut enumerations {
        f.name = camel_case(&f.name);
    }
    let mut async_functions = lowered
        .async_functions
        .into_iter()
        .map(|f| ProjectedAsyncFunction {
            metadata_name: f.metadata_name.clone(),
            js_name: format!("{}Async", camel_case(&f.metadata_name)),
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
    functions.sort_by(|left, right| left.js_name.cmp(&right.js_name));
    async_functions.sort_by(|left, right| left.js_name.cmp(&right.js_name));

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
            reserved_alias_names.insert(format!("create{symbol}"));
        }
    }
    for builder in &native_builders {
        reserved_alias_names.insert(format!("create{}", builder.js_name));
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
    let pod_structs = project_pod_structs(
        &native_layouts,
        &layout_symbols,
        &builder_keys,
        &surviving_enums,
        &raw_field_map,
        &mut claimed_exports,
    );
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
    let claimed_type_names = collect_claimed_type_names(
        &surviving_enums,
        &native_layouts,
        &native_builders,
        &pod_structs,
    );
    let constants = project_constants(&raw.constants, &mut claimed_exports, &claimed_type_names);

    ProjectionResult {
        projected: ProjectedApis {
            namespace: raw.namespace.clone(),
            class_name: raw.class_name.clone(),
            functions,
            enums: surviving_enums.into_values().collect(),
            constants,
            native_layouts,
            pod_structs,
            native_builders,
            async_functions,
            enumerations,
        },
        omitted,
    }
}

#[cfg(test)]
pub(crate) fn project_function(contract: &FunctionContract) -> Result<ProjectedFunction, String> {
    let lowered = lower::lower_function(contract).map_err(|e| e.reason)?;
    Ok(project_lowered_function(&lowered))
}

fn project_lowered_function(lowered: &LoweredFunction) -> ProjectedFunction {
    let contract = &lowered.contract;
    let mut input_names = reserved_input_bindings(contract);
    let mut output_names = BTreeSet::from([
        "status".to_string(),
        "result".to_string(),
        "lastError".to_string(),
    ]);

    let parameters = lowered
        .parameters
        .iter()
        .enumerate()
        .map(|(surface_index, param)| SurfaceParameter {
            name: unique_name(input_name(&param.raw_name, surface_index), &mut input_names),
            typ: if param.requires_managed_resource {
                SurfaceType::ManagedResource(param.typ.handle_name())
            } else if param.raw_handle_input {
                SurfaceType::RawHandle(param.typ.handle_name().expect("validated raw handle"))
            } else if param.null_null_terminated && matches!(param.typ, ValueType::StringPointer(_))
            {
                match param.typ {
                    ValueType::StringPointer(encoding) => SurfaceType::MultiString(encoding),
                    _ => unreachable!("validated NullNullTerminated string pointer"),
                }
            } else {
                input_surface_type(&param.typ)
            },
            nullable: param.nullable,
            minimum_bytes: param.minimum_bytes,
            alignment: param.alignment,
        })
        .collect::<Vec<_>>();

    let inputs = lowered
        .inputs
        .iter()
        .map(|input| match input {
            LoweredInput::Surface { surface_index, .. } => InputExpression::Surface {
                parameter_index: *surface_index,
                conversion: input_conversion(&lowered.parameters[*surface_index], &contract.enums),
            },
            LoweredInput::BufferLength {
                surface_index,
                divisor,
                abi,
            } => InputExpression::BufferLength {
                parameter_index: *surface_index,
                divisor: *divisor,
                abi: *abi,
            },
            LoweredInput::NullPointer => InputExpression::NullPointer,
            LoweredInput::FixedIid(bytes) => InputExpression::FixedIid(*bytes),
            LoweredInput::Zero(abi) => InputExpression::Zero(*abi),
            LoweredInput::NativeAggregate {
                surface_index,
                layout,
                nullable,
                by_value,
            } => InputExpression::NativeAggregate {
                parameter_index: *surface_index,
                layout: layout.clone(),
                nullable: *nullable,
                by_value: *by_value,
            },
            LoweredInput::ScalarPointer {
                surface_index,
                scalar,
                nullable,
            } => InputExpression::ScalarPointer {
                parameter_index: *surface_index,
                scalar: *scalar,
                nullable: *nullable,
            },
            LoweredInput::ComInterface {
                surface_index,
                iid,
                call_scoped,
            } => InputExpression::ComInterface {
                parameter_index: *surface_index,
                iid: iid.clone(),
                call_scoped: *call_scoped,
            },
            LoweredInput::StringPointerPointer {
                surface_index,
                encoding,
                nullable,
            } => InputExpression::StringPointerPointer {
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
            ProjectedOutput {
                name: unique_name(output_name(parameter), &mut output_names),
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
        .map(|ret| project_result(&ret.typ, input_surface_type(&ret.typ), &ret.delivery));

    let return_shape = if contract.return_is_status {
        ReturnShape::Object {
            status: true,
            return_value: None,
            return_may_be_unavailable: lowered.return_may_be_unavailable,
            outputs,
            last_error: contract.capture_last_error,
        }
    } else if !outputs.is_empty() || contract.capture_last_error {
        ReturnShape::Object {
            status: false,
            return_value: projected_return,
            return_may_be_unavailable: lowered.return_may_be_unavailable,
            outputs,
            last_error: contract.capture_last_error,
        }
    } else if let Some((typ, conversion)) = projected_return {
        ReturnShape::Direct {
            typ,
            conversion,
            may_be_unavailable: lowered.return_may_be_unavailable,
        }
    } else {
        ReturnShape::Void
    };

    ProjectedFunction {
        metadata_name: contract.name.clone(),
        js_name: camel_case(&contract.name),
        unicode_alias: None,
        parameters,
        inputs,
        runtime: lowered.runtime.clone(),
        return_shape,
        subsystem: contract.subsystem,
    }
}

/// Only pass through inputs whose projection is exactly the native scalar.
/// Flags, hidden parameters and handle inputs still need their regular adapters.
pub(super) fn can_invoke_scalar(function: &ProjectedFunction) -> bool {
    use super::ir::AbiType;
    let runtime = &function.runtime;
    if function.subsystem.is_some()
        || runtime.capture_last_error
        || !lower::direct_scalar_return_delivery_guaranteed(runtime)
        || !lower::simple_scalar_inputs(runtime)
        || function.inputs.len() != function.parameters.len()
        || function.inputs.len() != runtime.parameters.len()
    {
        return false;
    }
    let conversion = match &function.return_shape {
        ReturnShape::Direct {
            conversion,
            may_be_unavailable: false,
            ..
        } => Some(*conversion),
        ReturnShape::Void => None,
        _ => return false,
    };
    // Keep the existing typed zero-argument calls.
    if function.inputs.is_empty() && conversion != Some(Conversion::BigInt) {
        return false;
    }
    if !matches!(
        (conversion, runtime.return_abi),
        (
            Some(Conversion::BigInt),
            Some(AbiType::I64 | AbiType::U64 | AbiType::Handle)
        ) | (Some(Conversion::Number), Some(AbiType::I32 | AbiType::U32))
            | (Some(Conversion::Boolean), Some(AbiType::Bool32))
            | (None, None)
    ) {
        return false;
    }
    function
        .inputs
        .iter()
        .zip(&runtime.parameters)
        .enumerate()
        .all(|(index, (input, param))| {
            let InputExpression::Surface {
                parameter_index,
                conversion,
            } = input
            else {
                return false;
            };
            *parameter_index == index
                && matches!(
                    (conversion, param.abi),
                    (Conversion::I32, AbiType::I32)
                        | (Conversion::U32, AbiType::U32)
                        | (Conversion::I64, AbiType::I64)
                        | (Conversion::U64, AbiType::U64)
                        | (Conversion::Boolean, AbiType::Bool32)
                )
        })
}

fn disambiguate_native_layouts(
    raw: &RawApis,
    candidates: Vec<(FunctionContract, ProjectedFunction)>,
    async_functions: &[ProjectedAsyncFunction],
    enumerations: &[Enumeration],
) -> (
    Vec<ProjectedFunction>,
    BTreeMap<(String, String), EnumDefinition>,
    BTreeMap<String, NativeLayout>,
    BTreeMap<(String, String), String>,
    Vec<OmittedFunction>,
) {
    let mut active = candidates;
    let mut forced_qualified = BTreeSet::<(String, String)>::new();
    let mut omitted = Vec::new();

    let (final_entries, final_symbols) = loop {
        let mut higher_priority = BTreeSet::from(["Apis".to_string()]);
        higher_priority.extend(enumerations.iter().map(|f| f.name.clone()));
        for f in async_functions {
            higher_priority.insert(f.js_name.clone());
        }
        for (contract, function) in &active {
            higher_priority.insert(function.js_name.clone());
            if let Some(subsystem) = function.subsystem {
                higher_priority.insert(subsystem_initializer_name(subsystem).to_string());
            }
            for definition in &contract.enums {
                higher_priority.insert(definition.name.clone());
            }
        }
        for reserved in JS_RESERVED_AND_GLOBAL_NAMES {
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
            let collides_higher = higher_priority.contains(name)
                || higher_priority.contains(&format!("create{name}"));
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
                        && !higher_priority.contains(&format!("create{symbol}")) =>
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
                    omitted.push(OmittedFunction::layout_collision(format!(
                        "{}.{}::{}",
                        raw.namespace, raw.class_name, contract.name
                    )));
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

fn subsystem_initializer_name(subsystem: Subsystem) -> &'static str {
    match subsystem {
        Subsystem::Winsock => "initializeWinsock",
        Subsystem::GdiPlus => "initializeGdiPlus",
        Subsystem::MediaFoundation => "initializeMediaFoundation",
    }
}

const JS_RESERVED_AND_GLOBAL_NAMES: &[&str] = &[
    // ECMAScript keywords & strict-mode reserved words
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
    "eval",
    "arguments",
    // Globals / module identifiers / TS utility types referenced by generated Apis.{js,d.ts}
    "AbortError",
    "AbortSignal",
    "Array",
    "BigInt",
    "Boolean",
    "Buffer",
    "Date",
    "DynWin32",
    "DynWin32BrandedNativeStruct",
    "DynWin32Function",
    "DynWin32Handle",
    "DynWin32HandleInput",
    "DynWin32NativeStruct",
    "DynWin32Resource",
    "DynWin32SubsystemContext",
    "DynWinRtValue",
    "Error",
    "Function",
    "Infinity",
    "JSON",
    "Map",
    "Math",
    "NaN",
    "Number",
    "Object",
    "Omit",
    "Partial",
    "Promise",
    "Proxy",
    "RangeError",
    "Readonly",
    "Record",
    "Reflect",
    "RegExp",
    "Required",
    "ReturnType",
    "Set",
    "String",
    "Symbol",
    "TypeError",
    "Uint8Array",
    "WeakMap",
    "exports",
    "globalThis",
    "module",
    "process",
    "require",
    "undefined",
    // Generated runtime helpers
    "_bufferCount",
    "_scalarPointer",
    "_u32Flags",
    "_unwrapNativeStruct",
    "__dynwinrtBindDirectPlan",
];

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
        reserved_locals.insert(symbol.clone());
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

fn project_native_builders(
    functions: &[ProjectedFunction],
    raw_field_map: &RawStructFieldMap,
    surviving_enums: &BTreeMap<(String, String), EnumDefinition>,
) -> Vec<ProjectedNativeBuilder> {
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
        .filter_map(|layout| {
            let lowered = lower_native_builder(layout, raw_field_map, surviving_enums)?;
            Some(ProjectedNativeBuilder {
                layout_namespace: lowered.layout_namespace,
                layout_name: lowered.layout_name,
                js_name: lowered.canonical_name,
                size_field: lowered.size_field,
                fields: lowered
                    .fields
                    .into_iter()
                    .map(|field| ProjectedNativeBuilderField {
                        native_name: field.native_name,
                        surface_name: lower_first(&field.stripped_name),
                        kind: field.kind,
                        optional: field.optional,
                    })
                    .collect(),
                outputs: lowered
                    .outputs
                    .into_iter()
                    .map(|field| ProjectedNativeOutputField {
                        native_name: field.native_name,
                        surface_name: lower_first(&field.stripped_name),
                        kind: field.kind,
                    })
                    .collect(),
                emit_size_const: false,
                emit_alignment_const: false,
            })
        })
        .collect()
}

fn collect_claimed_exports(
    functions: &[ProjectedFunction],
    async_functions: &[ProjectedAsyncFunction],
    enums: &BTreeMap<(String, String), EnumDefinition>,
    native_layouts: &BTreeMap<String, NativeLayout>,
    native_builders: &[ProjectedNativeBuilder],
) -> BTreeSet<String> {
    let mut claimed = BTreeSet::from(["Apis".to_string()]);
    for reserved in JS_RESERVED_AND_GLOBAL_NAMES {
        claimed.insert((*reserved).to_string());
    }
    for function in functions {
        claimed.insert(function.js_name.clone());
        if let Some(alias) = &function.unicode_alias {
            claimed.insert(alias.clone());
        }
        if let Some(subsystem) = function.subsystem {
            claimed.insert(subsystem_initializer_name(subsystem).to_string());
        }
    }
    for function in async_functions {
        claimed.insert(function.js_name.clone());
    }
    for definition in enums.values() {
        claimed.insert(definition.name.clone());
    }
    let builder_keys = native_builders
        .iter()
        .map(|b| (b.layout_namespace.clone(), b.layout_name.clone()))
        .collect::<BTreeSet<_>>();
    for builder in native_builders {
        claimed.insert(format!("create{}", builder.js_name));
        for field in &builder.outputs {
            let prefix = match field.kind {
                NativeOutputFieldKind::U32 => "get",
                NativeOutputFieldKind::Resource { .. }
                | NativeOutputFieldKind::OwnedBytes { .. } => "take",
            };
            let mut chars = field.surface_name.chars();
            let upper = chars
                .next()
                .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default();
            claimed.insert(format!("{prefix}{}{upper}", builder.js_name));
        }
    }
    for (symbol, layout) in native_layouts {
        let is_builder = builder_keys.contains(&(layout.namespace.clone(), layout.name.clone()));
        if !is_builder {
            claimed.insert(format!("create{symbol}"));
            if layout.kind == NativeAggregateKind::Struct
                && layout.output_fields.is_empty()
                && !layout_contains_pointers(layout)
            {
                claimed.insert(symbol.clone());
            }
        }
    }
    claimed
}

fn collect_claimed_type_names(
    enums: &BTreeMap<(String, String), EnumDefinition>,
    native_layouts: &BTreeMap<String, NativeLayout>,
    native_builders: &[ProjectedNativeBuilder],
    pod_structs: &BTreeMap<String, ProjectedPodStruct>,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for reserved in JS_RESERVED_AND_GLOBAL_NAMES {
        names.insert((*reserved).to_string());
    }
    for definition in enums.values() {
        names.insert(definition.name.clone());
    }
    for symbol in native_layouts.keys() {
        names.insert(symbol.clone());
    }
    for builder in native_builders {
        names.insert(format!("{}Init", builder.js_name));
    }
    for symbol in pod_structs.keys() {
        names.insert(format!("{symbol}Init"));
    }
    names
}

fn js_pod_field_name(raw: &str, used: &mut BTreeSet<String>) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut candidate = if chars.first().is_some_and(|c| c.is_ascii_uppercase()) {
        let mut upper_run = 0usize;
        while upper_run < chars.len() && chars[upper_run].is_ascii_uppercase() {
            upper_run += 1;
        }
        let lower_count = if upper_run == chars.len() {
            upper_run
        } else if upper_run > 1 {
            upper_run - 1
        } else {
            1
        };
        let mut s = String::with_capacity(raw.len());
        for (i, ch) in chars.iter().enumerate() {
            if i < lower_count {
                s.push(ch.to_ascii_lowercase());
            } else {
                s.push(*ch);
            }
        }
        s
    } else {
        raw.to_string()
    };
    const RESERVED: &[&str] = &[
        "nativeStruct",
        "length",
        "byteSize",
        "alignment",
        "bytes",
        "clone",
        "constructor",
        "prototype",
        "__proto__",
        "_struct",
    ];
    while RESERVED.contains(&candidate.as_str()) || used.contains(&candidate) {
        candidate.push('_');
    }
    used.insert(candidate.clone());
    candidate
}

fn project_pod_structs(
    native_layouts: &BTreeMap<String, NativeLayout>,
    layout_symbols: &BTreeMap<(String, String), String>,
    builder_keys: &BTreeSet<(String, String)>,
    surviving_enums: &BTreeMap<(String, String), EnumDefinition>,
    raw_field_map: &RawStructFieldMap,
    claimed_exports: &mut BTreeSet<String>,
) -> BTreeMap<String, ProjectedPodStruct> {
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
            let js_name = js_pod_field_name(&field.native_name, &mut used_names);
            let text_js_name = if field.has_utf16_text {
                Some(js_pod_field_name(
                    &format!("{js_name}Text"),
                    &mut used_names,
                ))
            } else {
                None
            };
            fields.push(ProjectedPodField {
                native_name: field.native_name,
                js_name,
                text_js_name,
                key: field.key,
                count: field.count,
                typ: field.typ,
                semantics: field.semantics,
                readonly: field.readonly,
            });
        }
        let emit_size_const = claimed_exports.insert(format!("{symbol}_SIZE"));
        let emit_alignment_const = claimed_exports.insert(format!("{symbol}_ALIGNMENT"));
        result.insert(
            symbol.clone(),
            ProjectedPodStruct {
                symbol: symbol.clone(),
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
) -> Vec<ProjectedConstant> {
    let mut projected = Vec::new();
    for constant in raw_constants {
        if !constant.architectures.x64 || !constant.architectures.arm64 {
            continue;
        }
        if !is_ascii_identifier(&constant.name) {
            continue;
        }
        if !claimed_exports.insert(constant.name.clone()) {
            continue;
        }
        let value = match &constant.value {
            RawConstantValue::Bool(v) => ProjectedConstantValue::Boolean(*v),
            RawConstantValue::I8(v) => ProjectedConstantValue::Integer(i128::from(*v)),
            RawConstantValue::U8(v) => ProjectedConstantValue::Integer(i128::from(*v)),
            RawConstantValue::I16(v) => ProjectedConstantValue::Integer(i128::from(*v)),
            RawConstantValue::U16(v) => ProjectedConstantValue::Integer(i128::from(*v)),
            RawConstantValue::I32(v) => ProjectedConstantValue::Integer(i128::from(*v)),
            RawConstantValue::U32(v) => ProjectedConstantValue::Integer(i128::from(*v)),
            RawConstantValue::I64(v) | RawConstantValue::Isize(v) => {
                ProjectedConstantValue::SignedBigInt(*v)
            }
            RawConstantValue::U64(v) | RawConstantValue::Usize(v) => {
                ProjectedConstantValue::UnsignedBigInt(*v)
            }
            RawConstantValue::F32Bits(bits) => ProjectedConstantValue::Float32Bits(*bits),
            RawConstantValue::F64Bits(bits) => ProjectedConstantValue::Float64Bits(*bits),
            RawConstantValue::String(s) => ProjectedConstantValue::String(s.clone()),
            RawConstantValue::Handle { name, value, .. } => {
                if !is_ascii_identifier(name) || claimed_type_names.contains(name) {
                    match value {
                        RawHandleConstant::Signed(v) => ProjectedConstantValue::SignedBigInt(*v),
                        RawHandleConstant::Unsigned(v) => {
                            ProjectedConstantValue::UnsignedBigInt(*v)
                        }
                    }
                } else {
                    let (signed, unsigned) = match value {
                        RawHandleConstant::Signed(v) => (Some(*v), None),
                        RawHandleConstant::Unsigned(v) => (None, Some(*v)),
                    };
                    ProjectedConstantValue::BrandedHandle {
                        handle_name: name.clone(),
                        signed,
                        unsigned,
                    }
                }
            }
        };
        projected.push(ProjectedConstant {
            name: constant.name.clone(),
            value,
        });
    }
    projected.sort_by(|left, right| left.name.cmp(&right.name));
    projected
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
        ValueType::OwnedStringOut(_) => SurfaceType::OwnedString { nullable: false },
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

fn output_surface_type(parameter: &ParameterContract) -> SurfaceType {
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
        ValueType::OwnedStringOut(_) => SurfaceType::OwnedString {
            nullable: parameter.nullable,
        },
    }
}

fn project_result(
    typ: &ValueType,
    value_surface: SurfaceType,
    delivery: &LoweredResultDelivery,
) -> (SurfaceType, Conversion) {
    match delivery {
        LoweredResultDelivery::OwnedString { .. } => (value_surface, Conversion::OwnedString),
        LoweredResultDelivery::OwnedCom => (value_surface, Conversion::OwnedCom),
        LoweredResultDelivery::ResourceOrHandle { handle_name } => (
            SurfaceType::ResourceOrHandle(handle_name.clone()),
            Conversion::ResourceOrHandle,
        ),
        LoweredResultDelivery::Resource { handle_name } => (
            SurfaceType::Resource(handle_name.clone()),
            Conversion::Resource,
        ),
        LoweredResultDelivery::Value => (value_surface, return_conversion(typ)),
    }
}

fn input_conversion(parameter: &LoweredParameter, enums: &[EnumDefinition]) -> Conversion {
    if parameter.requires_managed_resource {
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
            EnumUnderlying::I8 => Conversion::I8,
            EnumUnderlying::U8 => Conversion::U8,
            EnumUnderlying::I16 => Conversion::I16,
            EnumUnderlying::U16 => Conversion::U16,
            EnumUnderlying::I32 => Conversion::I32,
            EnumUnderlying::U32 => Conversion::U32,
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
        ValueType::OwnedStringOut(_) => {
            unreachable!("owned string outputs have no surface input")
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
        ValueType::OwnedStringOut(_) => Conversion::OwnedString,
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
        "_unwrapNativeStruct",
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

fn output_name(parameter: &ParameterContract) -> String {
    if let Some(name) = parameter.typ.com_output_name() {
        return safe_identifier(camel_case(name));
    }
    if matches!(parameter.typ, ValueType::OwnedStringOut(_)) {
        for prefix in ["lplpsz", "ppsz", "lpsz", "psz"] {
            if let Some(rest) = parameter.name.strip_prefix(prefix) {
                if rest.is_empty() {
                    return "value".into();
                }
                if rest.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    let candidate = lower_first(rest);
                    return safe_identifier(if candidate.eq_ignore_ascii_case("result") {
                        "value".into()
                    } else {
                        candidate
                    });
                }
            }
        }
    }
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

pub(crate) fn camel_case(value: &str) -> String {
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

fn assign_unicode_aliases(functions: &mut [ProjectedFunction], reserved: &BTreeSet<String>) {
    let names = functions
        .iter()
        .map(|function| function.js_name.clone())
        .collect::<BTreeSet<_>>();
    let mut aliases = BTreeSet::new();
    for function in functions {
        let Some(base) = function.js_name.strip_suffix('W') else {
            continue;
        };
        if !base.is_empty()
            && !names.contains(base)
            && !reserved.contains(base)
            && aliases.insert(base.to_string())
        {
            function.unicode_alias = Some(base.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::win32::shared::ir::{
        AbiType, CallContract, CallingConvention, Cleanup, RuntimePlan, SuccessRule,
    };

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
                success_rule: SuccessRule::ReturnZero,
                capture_last_error: false,
                calling_convention: CallingConvention::System,
                call_contract: CallContract::default(),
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
        assign_unicode_aliases(&mut functions, &BTreeSet::new());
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
