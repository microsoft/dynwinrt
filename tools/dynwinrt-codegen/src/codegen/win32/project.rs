// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeMap, BTreeSet};

use crate::win32_contracts::{BuilderKind, FieldContract, FunctionEffect, Registry};
use crate::win32_metadata::{
    RawApis, RawBaseType, RawBufferSize, RawCallingConvention, RawConstant, RawConstantValue,
    RawDirection, RawFunction, RawHandleConstant, RawNamedKind, RawScalar, RawType,
};

use super::ir::{
    AbiType, AsyncIoKind, Cleanup, Conversion, Delivery, Direction, EnumDefinition, EnumUnderlying,
    FunctionContract, InputExpression, NativeAggregateKind, NativeArchitectureLayout,
    NativeBuilderFieldKind, NativeField, NativeFieldType, NativeLayout, NativeOutputFieldKind,
    OmittedFunction, PodFieldKey, PodFieldSemantics, ProjectedApis, ProjectedAsyncFunction,
    ProjectedConstant, ProjectedConstantValue, ProjectedFunction, ProjectedNativeBuilder,
    ProjectedNativeBuilderField, ProjectedNativeOutputField, ProjectedOutput, ProjectedPodField,
    ProjectedPodStruct, ProjectionResult, ResultContract, ResultOwnership, ResultPolicy,
    ResultTarget, ReturnShape, RuntimeParameter, RuntimePlan, Scalar, StringEncoding, Subsystem,
    SurfaceParameter, SurfaceType, ValueType,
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
        constants: Vec::new(),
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
    let (mut functions, surviving_enums, native_layouts, layout_symbols, layout_omissions) =
        disambiguate_native_layouts(raw, candidate_functions, &async_functions);
    omitted.extend(layout_omissions);
    functions.sort_by(|left, right| left.js_name.cmp(&right.js_name));
    async_functions.sort_by(|left, right| left.js_name.cmp(&right.js_name));

    let raw_field_map = collect_raw_struct_fields(raw);
    let mut native_builders = project_native_builders(&functions, &raw_field_map);
    let builder_keys = native_builders
        .iter()
        .map(|b| (b.layout_namespace.clone(), b.layout_name.clone()))
        .collect::<BTreeSet<_>>();

    let mut reserved_alias_names = BTreeSet::new();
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
    async_functions: &[ProjectedAsyncFunction],
) -> (
    Vec<ProjectedFunction>,
    BTreeMap<(String, String), EnumDefinition>,
    BTreeMap<String, NativeLayout>,
    BTreeMap<(String, String), String>,
    Vec<(String, String)>,
) {
    let mut active = candidates;
    let mut forced_qualified = BTreeSet::<(String, String)>::new();
    let mut omitted = Vec::new();

    let (final_entries, final_symbols) = loop {
        let mut higher_priority = BTreeSet::from(["Apis".to_string()]);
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
                super::render::qualified_layout_symbol(namespace, name)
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

fn record_layout_with_nested(
    layout: &NativeLayout,
    by_key: &mut BTreeMap<(String, String), NativeLayout>,
    unresolvable: &mut BTreeSet<(String, String)>,
) {
    let key = (layout.namespace.clone(), layout.name.clone());
    if let Some(existing) = by_key.get(&key) {
        if existing != layout {
            unresolvable.insert(key);
        }
        return;
    }
    by_key.insert(key, layout.clone());
    if !layout.output_fields.is_empty() || layout_contains_pointers(layout) {
        return;
    }
    for nested in direct_nested_pod_layouts(layout) {
        record_layout_with_nested(&nested, by_key, unresolvable);
    }
}

fn direct_nested_pod_layouts(parent: &NativeLayout) -> Vec<NativeLayout> {
    let mut out = Vec::new();
    for x64_field in &parent.x64.fields {
        let NativeFieldType::Struct {
            name: full_name,
            layout: x64_nested,
            by_value_compatible: x64_bv,
        } = &x64_field.typ
        else {
            continue;
        };
        if full_name.contains('+') {
            continue;
        }
        let Some((namespace, short_name)) = full_name.rsplit_once('.') else {
            continue;
        };
        if namespace.is_empty() || short_name.is_empty() {
            continue;
        }
        let Some(NativeFieldType::Struct {
            name: x86_name,
            layout: x86_nested,
            by_value_compatible: x86_bv,
        }) = parent
            .x86
            .fields
            .iter()
            .find(|f| f.name == x64_field.name)
            .map(|f| &f.typ)
        else {
            continue;
        };
        let Some(NativeFieldType::Struct {
            name: arm64_name,
            layout: arm64_nested,
            by_value_compatible: arm64_bv,
        }) = parent
            .arm64
            .fields
            .iter()
            .find(|f| f.name == x64_field.name)
            .map(|f| &f.typ)
        else {
            continue;
        };
        if x86_name != full_name || arm64_name != full_name {
            continue;
        }
        let nested = NativeLayout {
            namespace: namespace.to_string(),
            name: short_name.to_string(),
            kind: NativeAggregateKind::Struct,
            by_value_compatible: *x86_bv
                && *x64_bv
                && *arm64_bv
                && !matches!(x64_nested.size, 3 | 5 | 6 | 7),
            require_explicit_output_contract: false,
            output_fields: Vec::new(),
            x86: (**x86_nested).clone(),
            x64: (**x64_nested).clone(),
            arm64: (**arm64_nested).clone(),
        };
        if !layout_contains_pointers(&nested) {
            out.push(nested);
        }
    }
    out
}

pub(super) fn layout_contains_pointers(layout: &NativeLayout) -> bool {
    fn fields_have_pointers(fields: &[NativeField]) -> bool {
        fields.iter().any(|field| match &field.typ {
            NativeFieldType::Pointer { .. } | NativeFieldType::Handle { .. } => true,
            NativeFieldType::Struct { layout, .. } | NativeFieldType::Union { layout, .. } => {
                fields_have_pointers(&layout.fields)
            }
            NativeFieldType::Scalar(_) | NativeFieldType::Guid => false,
        })
    }
    fields_have_pointers(&layout.x86.fields)
        || fields_have_pointers(&layout.x64.fields)
        || fields_have_pointers(&layout.arm64.fields)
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

type RawStructFieldMap = BTreeMap<(String, String), BTreeMap<String, RawType>>;

fn collect_raw_struct_fields(raw: &RawApis) -> RawStructFieldMap {
    fn visit_type(typ: &RawType, out: &mut RawStructFieldMap) {
        let RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::NativeStruct { layout },
        } = &typ.base
        else {
            return;
        };
        let key = (namespace.clone(), name.clone());
        let already_visited = out.contains_key(&key);
        let entry = out.entry(key).or_default();
        for variant in &layout.variants {
            for field in &variant.fields {
                entry
                    .entry(field.name.clone())
                    .or_insert_with(|| field.typ.clone());
            }
        }
        if !already_visited {
            for variant in &layout.variants {
                for field in &variant.fields {
                    visit_type(&field.typ, out);
                }
            }
        }
    }

    let mut out = RawStructFieldMap::new();
    for function in &raw.functions {
        visit_type(&function.return_type, &mut out);
        for parameter in &function.parameters {
            visit_type(&parameter.typ, &mut out);
        }
    }
    out
}

fn project_native_builders(
    functions: &[ProjectedFunction],
    raw_field_map: &RawStructFieldMap,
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
        .filter_map(|layout| project_native_builder(layout, raw_field_map))
        .collect()
}

fn project_native_builder(
    layout: &NativeLayout,
    raw_field_map: &RawStructFieldMap,
) -> Option<ProjectedNativeBuilder> {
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
        BuilderKind::CryptIntegerBlob => "CryptIntegerBlob",
        BuilderKind::CryptProtectPromptStruct => "CryptProtectPromptStruct",
        BuilderKind::WsaBuf => "WsaBuf",
        BuilderKind::ShellExecuteInfoAnsi => "ShellExecuteInfoA",
        BuilderKind::ShellExecuteInfoWide => "ShellExecuteInfoW",
    };
    let surface_name = |name: &str| {
        for prefix in ["lp", "dw", "pb", "sz", "w", "b", "h", "f", "n"] {
            if let Some(rest) = name.strip_prefix(prefix)
                && rest.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            {
                return lower_first(rest);
            }
        }
        lower_first(name)
    };
    let raw_fields = raw_field_map.get(&(layout.namespace.clone(), layout.name.clone()));
    let mut fields = Vec::new();
    let mut outputs = Vec::new();
    for field in &contract.fields {
        let native_name = field.name.clone();
        let surface_name = surface_name(&field.name);
        match &field.contract {
            FieldContract::RetainedPointer { nullable, optional } => {
                fields.push(ProjectedNativeBuilderField {
                    native_name,
                    surface_name,
                    kind: NativeBuilderFieldKind::DataPointer {
                        nullable: *nullable,
                    },
                    optional: *optional,
                })
            }
            FieldContract::RetainedString {
                encoding,
                nullable,
                optional,
            } => fields.push(ProjectedNativeBuilderField {
                native_name,
                surface_name,
                kind: NativeBuilderFieldKind::String {
                    encoding: match encoding {
                        crate::win32_contracts::Encoding::Utf16 => StringEncoding::Wide,
                        crate::win32_contracts::Encoding::Ansi => StringEncoding::Ansi,
                    },
                    nullable: *nullable,
                },
                optional: *optional,
            }),
            FieldContract::RetainedCountedBuffer {
                length_field,
                nullable,
                optional,
            } => fields.push(ProjectedNativeBuilderField {
                native_name,
                surface_name,
                kind: NativeBuilderFieldKind::CountedBuffer {
                    length_field: length_field.clone(),
                    nullable: *nullable,
                },
                optional: *optional,
            }),
            FieldContract::BooleanInput { optional } => fields.push(ProjectedNativeBuilderField {
                native_name,
                surface_name,
                kind: NativeBuilderFieldKind::Boolean,
                optional: *optional,
            }),
            FieldContract::U16Input { optional } => fields.push(ProjectedNativeBuilderField {
                native_name,
                surface_name,
                kind: NativeBuilderFieldKind::U16,
                optional: *optional,
            }),
            FieldContract::I32Input { optional } => fields.push(ProjectedNativeBuilderField {
                native_name,
                surface_name,
                kind: NativeBuilderFieldKind::I32,
                optional: *optional,
            }),
            FieldContract::U32Input {
                optional,
                allowed_bits,
            } => fields.push(ProjectedNativeBuilderField {
                native_name,
                surface_name,
                kind: NativeBuilderFieldKind::U32 {
                    allowed_bits: *allowed_bits,
                },
                optional: *optional,
            }),
            FieldContract::BorrowedHandle {} => {
                let raw_field = raw_fields.and_then(|map| map.get(&native_name));
                let handle_name = raw_field.and_then(|t| match &t.base {
                    RawBaseType::Named {
                        name,
                        kind: RawNamedKind::Handle { .. },
                        ..
                    } if t.pointer_depth == 0 => Some(name.clone()),
                    _ => None,
                });
                let cleanup = raw_field
                    .map(model::handle_resource_cleanup)
                    .unwrap_or(Cleanup::None);
                fields.push(ProjectedNativeBuilderField {
                    native_name,
                    surface_name,
                    kind: NativeBuilderFieldKind::BorrowedHandle {
                        handle_name,
                        cleanup,
                        nullable: true,
                    },
                    optional: true,
                });
            }
            FieldContract::OwnedHandle { cleanup } => {
                let handle_name = raw_fields
                    .and_then(|map| map.get(&native_name))
                    .and_then(|t| match &t.base {
                        RawBaseType::Named {
                            name,
                            kind: RawNamedKind::Handle { .. },
                            ..
                        } if t.pointer_depth == 0 => Some(name.clone()),
                        _ => None,
                    });
                outputs.push(ProjectedNativeOutputField {
                    native_name,
                    surface_name,
                    kind: NativeOutputFieldKind::Resource {
                        cleanup: *cleanup,
                        handle_name,
                    },
                });
            }
            FieldContract::OwnedBytesPointer {
                length_field,
                cleanup,
                input_nullable,
                input_optional,
            } => {
                fields.push(ProjectedNativeBuilderField {
                    native_name: native_name.clone(),
                    surface_name: surface_name.clone(),
                    kind: NativeBuilderFieldKind::CountedBuffer {
                        length_field: length_field.clone(),
                        nullable: *input_nullable,
                    },
                    optional: *input_optional,
                });
                outputs.push(ProjectedNativeOutputField {
                    native_name,
                    surface_name,
                    kind: NativeOutputFieldKind::OwnedBytes {
                        length_field: length_field.clone(),
                        cleanup: *cleanup,
                    },
                });
            }
            FieldContract::OutputU32 {} => outputs.push(ProjectedNativeOutputField {
                native_name,
                surface_name,
                kind: NativeOutputFieldKind::U32,
            }),
            FieldContract::NullPointer {}
            | FieldContract::ZeroedPointerUnion {}
            | FieldContract::NullHandle {} => {}
        }
    }
    Some(ProjectedNativeBuilder {
        layout_namespace: layout.namespace.clone(),
        layout_name: layout.name.clone(),
        js_name: js_name.into(),
        size_field: contract.size_field.clone(),
        fields,
        outputs,
        emit_size_const: false,
        emit_alignment_const: false,
    })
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

fn field_types_compatible(left: &NativeFieldType, right: &NativeFieldType) -> bool {
    match (left, right) {
        (NativeFieldType::Scalar(a), NativeFieldType::Scalar(b)) => a == b,
        (NativeFieldType::Guid, NativeFieldType::Guid) => true,
        (NativeFieldType::Pointer { cleanup: a }, NativeFieldType::Pointer { cleanup: b }) => {
            a == b
        }
        (NativeFieldType::Handle { cleanup: a }, NativeFieldType::Handle { cleanup: b }) => a == b,
        (NativeFieldType::Struct { name: a, .. }, NativeFieldType::Struct { name: b, .. }) => {
            a == b
        }
        (NativeFieldType::Union { name: a, .. }, NativeFieldType::Union { name: b, .. }) => a == b,
        _ => false,
    }
}

fn nested_layout_contains_pointers(layout: &NativeArchitectureLayout) -> bool {
    layout.fields.iter().any(|field| match &field.typ {
        NativeFieldType::Pointer { .. } | NativeFieldType::Handle { .. } => true,
        NativeFieldType::Struct { layout, .. } | NativeFieldType::Union { layout, .. } => {
            nested_layout_contains_pointers(layout)
        }
        NativeFieldType::Scalar(_) | NativeFieldType::Guid => false,
    })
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
        .filter(|(_, layout)| {
            !builder_keys.contains(&(layout.namespace.clone(), layout.name.clone()))
                && layout.kind == NativeAggregateKind::Struct
                && layout.output_fields.is_empty()
                && !layout_contains_pointers(layout)
        })
        .map(|(symbol, _)| symbol.clone())
        .collect();

    let mut result = BTreeMap::new();
    for (symbol, layout) in native_layouts {
        if !pod_symbols.contains(symbol) {
            continue;
        }
        let size_field = Registry::builtin()
            .ok()
            .and_then(|registry| registry.type_entry(&layout.namespace, &layout.name))
            .and_then(|entry| entry.aggregate.as_ref())
            .and_then(|agg| agg.size_field.clone());
        let raw_fields = raw_field_map.get(&(layout.namespace.clone(), layout.name.clone()));
        let mut used_names = BTreeSet::new();
        let mut fields = Vec::new();
        for (x64_index, field) in layout.x64.fields.iter().enumerate() {
            let Some((arm64_index, arm64_field)) = layout
                .arm64
                .fields
                .iter()
                .enumerate()
                .find(|(_, candidate)| candidate.name == field.name)
            else {
                continue;
            };
            if field.count == 0
                || arm64_field.count != field.count
                || !field_types_compatible(&field.typ, &arm64_field.typ)
            {
                continue;
            }
            match &field.typ {
                NativeFieldType::Pointer { .. } => continue,
                NativeFieldType::Handle { cleanup } if *cleanup != Cleanup::None => continue,
                NativeFieldType::Struct { layout: nested, .. }
                | NativeFieldType::Union { layout: nested, .. }
                    if nested_layout_contains_pointers(nested) =>
                {
                    continue;
                }
                _ => {}
            }
            let same_index_all_arches = arm64_index == x64_index
                && layout.x86.fields.get(x64_index).is_some_and(|x86_field| {
                    x86_field.name == field.name
                        && x86_field.count == field.count
                        && field_types_compatible(&field.typ, &x86_field.typ)
                });
            let key = if same_index_all_arches {
                PodFieldKey::Index(x64_index)
            } else {
                PodFieldKey::Name(field.name.clone())
            };
            let raw_field = raw_fields.and_then(|map| map.get(&field.name));
            let semantics = match &field.typ {
                NativeFieldType::Guid => PodFieldSemantics::Guid,
                NativeFieldType::Handle { .. } => {
                    if let Some(RawBaseType::Named {
                        name: handle_name,
                        kind: RawNamedKind::Handle { .. },
                        ..
                    }) = raw_field.map(|t| &t.base)
                    {
                        PodFieldSemantics::Handle {
                            name: handle_name.clone(),
                        }
                    } else {
                        PodFieldSemantics::Scalar
                    }
                }
                NativeFieldType::Struct {
                    name: full_name, ..
                } => {
                    if !full_name.contains('+')
                        && let Some((nested_ns, nested_name)) = full_name.rsplit_once('.')
                        && let Some(nested_symbol) =
                            layout_symbols.get(&(nested_ns.to_string(), nested_name.to_string()))
                        && pod_symbols.contains(nested_symbol)
                    {
                        PodFieldSemantics::NestedStruct {
                            symbol: nested_symbol.clone(),
                        }
                    } else {
                        PodFieldSemantics::AnonymousNestedAggregate
                    }
                }
                NativeFieldType::Union { .. } => PodFieldSemantics::AnonymousNestedAggregate,
                NativeFieldType::Scalar(_) => match raw_field.map(|t| &t.base) {
                    Some(RawBaseType::Scalar(RawScalar::Bool8)) => PodFieldSemantics::Bool8,
                    Some(RawBaseType::Scalar(RawScalar::Bool32)) => PodFieldSemantics::Bool32,
                    Some(RawBaseType::Scalar(RawScalar::Char16)) => PodFieldSemantics::Char16,
                    Some(RawBaseType::Named {
                        namespace: enum_ns,
                        name: enum_name,
                        kind:
                            RawNamedKind::Enum {
                                underlying,
                                is_flags,
                                ..
                            },
                    }) if surviving_enums.contains_key(&(enum_ns.clone(), enum_name.clone())) => {
                        PodFieldSemantics::Enum {
                            name: enum_name.clone(),
                            is_flags: *is_flags,
                            is_64bit: matches!(underlying, RawScalar::I64 | RawScalar::U64),
                        }
                    }
                    _ => PodFieldSemantics::Scalar,
                },
                NativeFieldType::Pointer { .. } => continue,
            };
            let readonly = size_field.as_deref() == Some(field.name.as_str());
            let js_name = js_pod_field_name(&field.name, &mut used_names);
            let text_js_name =
                if !readonly && field.count > 1 && matches!(semantics, PodFieldSemantics::Char16) {
                    Some(js_pod_field_name(
                        &format!("{js_name}Text"),
                        &mut used_names,
                    ))
                } else {
                    None
                };
            fields.push(ProjectedPodField {
                native_name: field.name.clone(),
                js_name,
                text_js_name,
                key,
                count: field.count,
                typ: field.typ.clone(),
                semantics,
                readonly,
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

fn is_valid_js_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|character| character.is_ascii_alphanumeric() || character == '_')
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
        if !is_valid_js_identifier(&constant.name) {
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
                if !is_valid_js_identifier(name) || claimed_type_names.contains(name) {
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
                    SurfaceType::ManagedResource(value_handle_name(&parameter.typ))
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
    for (index, parameter) in contract.parameters.iter().enumerate() {
        if matches!(parameter.typ, ValueType::OwnedStringOut(_))
            && let Some(result) = runtime
                .call_contract
                .results
                .iter_mut()
                .find(|result| result.target == ResultTarget::Parameter { index })
        {
            result.on_failure = ResultPolicy::discarded(ResultOwnership::Owned {
                cleanup: parameter.cleanup,
            });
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
        ValueType::OwnedStringOut(_) => SurfaceType::OwnedString {
            nullable: parameter.nullable,
        },
    }
}

fn value_handle_name(typ: &ValueType) -> Option<String> {
    match typ {
        ValueType::Handle { name, .. } => Some(name.clone()),
        _ => None,
    }
}

fn project_result(
    typ: &ValueType,
    value_surface: SurfaceType,
    result: &ResultContract,
) -> (SurfaceType, Conversion) {
    if matches!(typ, ValueType::OwnedStringOut(_)) {
        return (value_surface, Conversion::OwnedString);
    }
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
    let handle_name = value_handle_name(typ);
    if aliases || (owns && borrows) {
        (
            SurfaceType::ResourceOrHandle(handle_name),
            Conversion::ResourceOrHandle,
        )
    } else if owns {
        (SurfaceType::Resource(handle_name), Conversion::Resource)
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

fn output_name(parameter: &super::ir::ParameterContract) -> String {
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
