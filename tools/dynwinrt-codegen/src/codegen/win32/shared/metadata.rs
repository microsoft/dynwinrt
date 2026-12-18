// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Language-neutral metadata, layout, POD, builder, descriptor-JSON, and ABI
//! name helpers shared across Flat Win32 language projections.

use std::collections::{BTreeMap, BTreeSet};

use crate::win32_contracts::{BuilderKind, FieldContract, Registry};
use crate::win32_metadata::{RawApis, RawBaseType, RawNamedKind, RawScalar, RawType};

use super::super::model;
use super::ir::{
    AbiType, CallingConvention, Cleanup, Direction, EnumDefinition, LoweredNativeBuilder,
    LoweredNativeBuilderField, LoweredNativeOutputField, LoweredPodField, NativeAggregateKind,
    NativeArchitectureLayout, NativeBuilderFieldKind, NativeField, NativeFieldType, NativeLayout,
    NativeOutputFieldKind, NativeScalar, PodFieldKey, PodFieldSemantics, Scalar, StringEncoding,
    Subsystem, SuccessRule,
};

/// Assign module-local IDs in first-use order, comparing the exact wire strings.
pub(crate) fn contract_ids<'a>(
    plans: impl Iterator<Item = &'a super::ir::RuntimePlan>,
    mut emit: impl FnMut(usize, &str),
) -> Vec<usize> {
    let mut ids = BTreeMap::new();
    plans
        .map(|plan| {
            let json =
                serde_json::to_string(&plan.call_contract).expect("validated native call contract");
            let next = ids.len();
            *ids.entry(json).or_insert_with_key(|descriptor| {
                emit(next, descriptor);
                next
            })
        })
        .collect()
}

pub(crate) type RawStructFieldMap = BTreeMap<(String, String), BTreeMap<String, RawType>>;

pub(crate) fn collect_raw_struct_fields(raw: &RawApis) -> RawStructFieldMap {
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

pub(crate) fn record_layout_with_nested(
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

pub(crate) fn direct_nested_pod_layouts(parent: &NativeLayout) -> Vec<NativeLayout> {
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

pub(crate) fn layout_contains_pointers(layout: &NativeLayout) -> bool {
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

pub(crate) fn nested_layout_contains_pointers(layout: &NativeArchitectureLayout) -> bool {
    layout.fields.iter().any(|field| match &field.typ {
        NativeFieldType::Pointer { .. } | NativeFieldType::Handle { .. } => true,
        NativeFieldType::Struct { layout, .. } | NativeFieldType::Union { layout, .. } => {
            nested_layout_contains_pointers(layout)
        }
        NativeFieldType::Scalar(_) | NativeFieldType::Guid => false,
    })
}

pub(crate) fn field_types_compatible(left: &NativeFieldType, right: &NativeFieldType) -> bool {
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

pub(crate) fn is_pod_layout(
    layout: &NativeLayout,
    builder_keys: &BTreeSet<(String, String)>,
) -> bool {
    !builder_keys.contains(&(layout.namespace.clone(), layout.name.clone()))
        && layout.kind == NativeAggregateKind::Struct
        && layout.output_fields.is_empty()
        && !layout_contains_pointers(layout)
}

pub(crate) fn layout_size_field(layout: &NativeLayout) -> Option<String> {
    Registry::builtin()
        .ok()
        .and_then(|registry| registry.type_entry(&layout.namespace, &layout.name))
        .and_then(|entry| entry.aggregate.as_ref())
        .and_then(|agg| agg.size_field.clone())
}

pub(crate) fn lower_pod_fields(
    layout: &NativeLayout,
    size_field: Option<&str>,
    layout_symbols: &BTreeMap<(String, String), String>,
    pod_symbols: &BTreeSet<String>,
    surviving_enums: &BTreeMap<(String, String), EnumDefinition>,
    raw_field_map: &RawStructFieldMap,
) -> Vec<LoweredPodField> {
    let raw_fields = raw_field_map.get(&(layout.namespace.clone(), layout.name.clone()));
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
        let readonly = size_field == Some(field.name.as_str());
        let has_utf16_text =
            !readonly && field.count > 1 && matches!(semantics, PodFieldSemantics::Char16);
        fields.push(LoweredPodField {
            native_name: field.name.clone(),
            key,
            count: field.count,
            typ: field.typ.clone(),
            semantics,
            readonly,
            has_utf16_text,
        });
    }
    fields
}

pub(crate) fn strip_builder_prefix(name: &str) -> &str {
    for prefix in ["lp", "dw", "pb", "sz", "w", "b", "h", "f", "n"] {
        if let Some(rest) = name.strip_prefix(prefix)
            && rest.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        {
            return rest;
        }
    }
    name
}

pub(crate) fn canonical_builder_name(kind: BuilderKind) -> &'static str {
    match kind {
        BuilderKind::SecurityAttributes => "SecurityAttributes",
        BuilderKind::StartupInfoAnsi => "StartupInfoA",
        BuilderKind::StartupInfoWide => "StartupInfoW",
        BuilderKind::ProcessInformation => "ProcessInformation",
        BuilderKind::CryptIntegerBlob => "CryptIntegerBlob",
        BuilderKind::CryptProtectPromptStruct => "CryptProtectPromptStruct",
        BuilderKind::WsaBuf => "WsaBuf",
        BuilderKind::ShellExecuteInfoAnsi => "ShellExecuteInfoA",
        BuilderKind::ShellExecuteInfoWide => "ShellExecuteInfoW",
        BuilderKind::NotifyIconDataWide => "NotifyIconDataW",
    }
}

pub(crate) fn lower_native_builder(
    layout: &NativeLayout,
    raw_field_map: &RawStructFieldMap,
    surviving_enums: &BTreeMap<(String, String), EnumDefinition>,
) -> Option<LoweredNativeBuilder> {
    let contract = Registry::builtin()
        .ok()?
        .type_entry(&layout.namespace, &layout.name)?
        .aggregate
        .as_ref()?;
    let builder_kind = contract.builder?;
    let canonical_name = canonical_builder_name(builder_kind).to_string();
    let raw_fields = raw_field_map.get(&(layout.namespace.clone(), layout.name.clone()));
    let scalar_enum = |field: &str| {
        let RawType {
            base:
                RawBaseType::Named {
                    namespace,
                    name,
                    kind: RawNamedKind::Enum { .. },
                },
            pointer_depth: 0,
            ..
        } = raw_fields?.get(field)?
        else {
            return None;
        };
        surviving_enums
            .get(&(namespace.clone(), name.clone()))
            .map(|definition| definition.name.clone())
    };
    let mut fields = Vec::new();
    let mut outputs = Vec::new();
    for field in &contract.fields {
        let native_name = field.name.clone();
        let stripped_name = match builder_kind {
            BuilderKind::NotifyIconDataWide => field.name.clone(),
            _ => strip_builder_prefix(&field.name).to_string(),
        };
        match &field.contract {
            FieldContract::InlineUtf16 { .. } => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name,
                kind: NativeBuilderFieldKind::InlineUtf16,
                optional: true,
            }),
            FieldContract::GuidInput {} => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name,
                kind: NativeBuilderFieldKind::Guid,
                optional: true,
            }),
            FieldContract::U32UnionInput { member } => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name: member.clone(),
                kind: NativeBuilderFieldKind::U32 {
                    enum_name: None,
                    allowed_bits: None,
                },
                optional: true,
            }),
            FieldContract::RetainedPointer { nullable, optional } => {
                fields.push(LoweredNativeBuilderField {
                    native_name,
                    stripped_name,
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
            } => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name,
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
            } => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name,
                kind: NativeBuilderFieldKind::CountedBuffer {
                    length_field: length_field.clone(),
                    nullable: *nullable,
                },
                optional: *optional,
            }),
            FieldContract::BooleanInput { optional } => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name,
                kind: NativeBuilderFieldKind::Boolean,
                optional: *optional,
            }),
            FieldContract::U16Input { optional } => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name,
                kind: NativeBuilderFieldKind::U16 {
                    enum_name: scalar_enum(&field.name),
                },
                optional: *optional,
            }),
            FieldContract::I32Input { optional } => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name,
                kind: NativeBuilderFieldKind::I32 {
                    enum_name: scalar_enum(&field.name),
                },
                optional: *optional,
            }),
            FieldContract::U32Input {
                optional,
                allowed_bits,
            } => fields.push(LoweredNativeBuilderField {
                native_name,
                stripped_name,
                kind: NativeBuilderFieldKind::U32 {
                    enum_name: scalar_enum(&field.name),
                    allowed_bits: *allowed_bits,
                },
                optional: *optional,
            }),
            FieldContract::BorrowedHandle { required } => {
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
                fields.push(LoweredNativeBuilderField {
                    native_name,
                    stripped_name,
                    kind: NativeBuilderFieldKind::BorrowedHandle {
                        handle_name,
                        cleanup,
                        nullable: !required,
                    },
                    optional: !required,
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
                outputs.push(LoweredNativeOutputField {
                    native_name,
                    stripped_name,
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
                fields.push(LoweredNativeBuilderField {
                    native_name: native_name.clone(),
                    stripped_name: stripped_name.clone(),
                    kind: NativeBuilderFieldKind::CountedBuffer {
                        length_field: length_field.clone(),
                        nullable: *input_nullable,
                    },
                    optional: *input_optional,
                });
                outputs.push(LoweredNativeOutputField {
                    native_name,
                    stripped_name,
                    kind: NativeOutputFieldKind::OwnedBytes {
                        length_field: length_field.clone(),
                        cleanup: *cleanup,
                    },
                });
            }
            FieldContract::OutputU32 {} => outputs.push(LoweredNativeOutputField {
                native_name,
                stripped_name,
                kind: NativeOutputFieldKind::U32,
            }),
            FieldContract::NullPointer {}
            | FieldContract::ZeroedPointerUnion {}
            | FieldContract::NullHandle {} => {}
        }
    }
    Some(LoweredNativeBuilder {
        layout_namespace: layout.namespace.clone(),
        layout_name: layout.name.clone(),
        canonical_name,
        size_field: contract.size_field.clone(),
        fields,
        outputs,
    })
}

pub(crate) fn qualified_layout_symbol(namespace: &str, name: &str) -> Option<String> {
    if namespace.is_empty() || name.is_empty() {
        return None;
    }
    let sanitized_ns = namespace
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let candidate = format!("{sanitized_ns}_{name}");
    candidate
        .bytes()
        .enumerate()
        .all(|(index, byte)| {
            byte.is_ascii_alphabetic() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
        .then_some(candidate)
}

pub(crate) fn is_ascii_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

pub(crate) fn handle_input_family(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "HGDIOBJ" => Some(&[
            "HGDIOBJ", "HBITMAP", "HBRUSH", "HFONT", "HPEN", "HRGN", "HPALETTE",
        ]),
        "HMODULE" | "HINSTANCE" => Some(&["HMODULE", "HINSTANCE"]),
        "GpImage" => Some(&["GpImage", "GpBitmap", "GpMetafile"]),
        "GpBrush" => Some(&[
            "GpBrush",
            "GpSolidFill",
            "GpHatch",
            "GpTexture",
            "GpLineGradient",
            "GpPathGradient",
        ]),
        "GpCustomLineCap" => Some(&["GpCustomLineCap", "GpAdjustableArrowCap"]),
        "GpFontCollection" => Some(&[
            "GpFontCollection",
            "GpInstalledFontCollection",
            "GpPrivateFontCollection",
        ]),
        _ => None,
    }
}

pub(crate) fn native_layout_descriptor_json(layout: &NativeLayout) -> String {
    format!(
        "{{\"name\":\"{}.{}\",\"kind\":\"{}\",\"outputFields\":{},\"x86\":{},\"x64\":{},\"arm64\":{}}}",
        layout.namespace,
        layout.name,
        match layout.kind {
            NativeAggregateKind::Struct => "struct",
            NativeAggregateKind::Union => "union",
        },
        serde_json::to_string(&layout.output_fields).expect("validated native result field names"),
        native_architecture_json(&layout.x86),
        native_architecture_json(&layout.x64),
        native_architecture_json(&layout.arm64),
    )
}

pub(crate) fn native_architecture_json(layout: &NativeArchitectureLayout) -> String {
    let fields = layout
        .fields
        .iter()
        .map(|field| {
            format!(
                "{{\"name\":\"{}\",\"offset\":{},\"count\":{},\"type\":{}}}",
                field.name,
                field.offset,
                field.count,
                native_field_type_json(&field.typ)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"size\":{},\"alignment\":{},\"fields\":[{}]}}",
        layout.size, layout.alignment, fields
    )
}

fn native_field_type_json(typ: &NativeFieldType) -> String {
    match typ {
        NativeFieldType::Scalar(scalar) => {
            format!("{{\"kind\":\"{}\"}}", native_scalar_name(*scalar))
        }
        NativeFieldType::Guid => "{\"kind\":\"guid\"}".into(),
        NativeFieldType::Pointer { cleanup } if *cleanup == Cleanup::None => {
            "{\"kind\":\"pointer\"}".into()
        }
        NativeFieldType::Pointer { cleanup } => format!(
            "{{\"kind\":\"pointer\",\"cleanup\":\"{}\"}}",
            cleanup_name(*cleanup)
        ),
        NativeFieldType::Handle { cleanup } => format!(
            "{{\"kind\":\"handle\",\"cleanup\":\"{}\"}}",
            cleanup_name(*cleanup)
        ),
        NativeFieldType::Struct { name, layout, .. } => format!(
            "{{\"kind\":\"struct\",\"name\":\"{name}\",\"layout\":{}}}",
            native_architecture_json(layout)
        ),
        NativeFieldType::Union { name, layout, .. } => format!(
            "{{\"kind\":\"union\",\"name\":\"{name}\",\"layout\":{}}}",
            native_architecture_json(layout)
        ),
    }
}

pub(crate) fn native_scalar_name(scalar: NativeScalar) -> &'static str {
    match scalar {
        NativeScalar::I8 => "i8",
        NativeScalar::U8 => "u8",
        NativeScalar::I16 => "i16",
        NativeScalar::U16 => "u16",
        NativeScalar::I32 => "i32",
        NativeScalar::U32 => "u32",
        NativeScalar::I64 => "i64",
        NativeScalar::U64 => "u64",
        NativeScalar::F32 => "f32",
        NativeScalar::F64 => "f64",
        NativeScalar::NativeIsize => "isize",
        NativeScalar::NativeUsize => "usize",
    }
}

pub(crate) fn scalar_pointer_kind(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::Bool8 => "bool8",
        Scalar::Bool32 => "bool32",
        Scalar::I8 => "i8",
        Scalar::U8 => "u8",
        Scalar::I16 => "i16",
        Scalar::U16 => "u16",
        Scalar::I32 => "i32",
        Scalar::U32 => "u32",
        Scalar::I64 | Scalar::NativeIsize => "i64",
        Scalar::U64 | Scalar::NativeUsize => "u64",
        Scalar::F32 => "f32",
        Scalar::F64 => "f64",
    }
}

pub(crate) fn scalar_pointer_alignment(scalar: Scalar) -> usize {
    match scalar {
        Scalar::Bool32 | Scalar::I32 | Scalar::U32 | Scalar::F32 => 4,
        Scalar::Bool8 | Scalar::I8 | Scalar::U8 => 1,
        Scalar::I16 | Scalar::U16 => 2,
        Scalar::I64 | Scalar::U64 | Scalar::F64 | Scalar::NativeIsize | Scalar::NativeUsize => 8,
    }
}

pub(crate) fn subsystem_name(subsystem: Subsystem) -> &'static str {
    match subsystem {
        Subsystem::Winsock => "winsock",
        Subsystem::GdiPlus => "gdiplus",
        Subsystem::MediaFoundation => "mediaFoundation",
    }
}

pub(crate) fn abi_name(typ: AbiType) -> &'static str {
    match typ {
        AbiType::Bool32 => "bool32",
        AbiType::I8 => "i8",
        AbiType::U8 => "u8",
        AbiType::I16 => "i16",
        AbiType::U16 => "u16",
        AbiType::I32 => "i32",
        AbiType::U32 => "u32",
        AbiType::I64 => "i64",
        AbiType::U64 => "u64",
        AbiType::F32 => "f32",
        AbiType::F64 => "f64",
        AbiType::Pointer => "pointer",
        AbiType::FunctionPointer => "functionPointer",
        AbiType::Handle => "handle",
        AbiType::OwnedWideString => "ownedWideString",
        AbiType::OwnedAnsiString => "ownedAnsiString",
    }
}

pub(crate) fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::In => "in",
        Direction::Out => "out",
        Direction::InOut => "inout",
    }
}

pub(crate) fn cleanup_name(cleanup: Cleanup) -> &'static str {
    match cleanup {
        Cleanup::None => "none",
        Cleanup::CloseHandle => "closeHandle",
        Cleanup::RegCloseKey => "regCloseKey",
        Cleanup::LocalFree => "localFree",
        Cleanup::GlobalFree => "globalFree",
        Cleanup::FreeLibrary => "freeLibrary",
        Cleanup::CloseServiceHandle => "closeServiceHandle",
        Cleanup::CoTaskMemFree => "coTaskMemFree",
        Cleanup::CredFree => "credFree",
        Cleanup::CloseSocket => "closeSocket",
        Cleanup::FindClose => "findClose",
        Cleanup::DestroyWindow => "destroyWindow",
        Cleanup::DestroyIcon => "destroyIcon",
        Cleanup::DestroyMenu => "destroyMenu",
        Cleanup::DeleteObject => "deleteObject",
        Cleanup::DeleteDC => "deleteDC",
        Cleanup::CertCloseStore => "certCloseStore",
        Cleanup::UnmapViewOfFile => "unmapViewOfFile",
        Cleanup::NetApiBufferFree => "netApiBufferFree",
        Cleanup::GdipDeleteGraphics => "gdipDeleteGraphics",
        Cleanup::GdipDisposeImage => "gdipDisposeImage",
        Cleanup::GdipDeletePen => "gdipDeletePen",
        Cleanup::GdipDeleteBrush => "gdipDeleteBrush",
        Cleanup::GdipDeletePath => "gdipDeletePath",
        Cleanup::GdipDeletePathIter => "gdipDeletePathIter",
        Cleanup::GdipDeleteMatrix => "gdipDeleteMatrix",
        Cleanup::GdipDeleteRegion => "gdipDeleteRegion",
        Cleanup::GdipDeleteFont => "gdipDeleteFont",
        Cleanup::GdipDeleteFontFamily => "gdipDeleteFontFamily",
        Cleanup::GdipDeleteStringFormat => "gdipDeleteStringFormat",
        Cleanup::GdipDisposeImageAttributes => "gdipDisposeImageAttributes",
        Cleanup::GdipDeleteCustomLineCap => "gdipDeleteCustomLineCap",
        Cleanup::GdipDeleteCachedBitmap => "gdipDeleteCachedBitmap",
        Cleanup::GdipDeleteEffect => "gdipDeleteEffect",
    }
}

pub(crate) fn success_name(success: SuccessRule) -> &'static str {
    match success {
        SuccessRule::Always => "always",
        SuccessRule::ReturnZero => "zero",
        SuccessRule::ReturnNonZero => "nonzero",
        SuccessRule::ReturnNonNull => "nonnull",
        SuccessRule::HResultSucceeded => "hresult",
        SuccessRule::SignedNonNegative => "nonnegative",
        SuccessRule::ReturnValidHandle => "validHandle",
        SuccessRule::ReturnValidSocket => "validSocket",
    }
}

pub(crate) fn calling_convention_name(convention: CallingConvention) -> &'static str {
    match convention {
        CallingConvention::System => "system",
        CallingConvention::Cdecl => "cdecl",
    }
}
