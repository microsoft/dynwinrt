// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript struct projection.

use super::*;
use crate::codegen::winrt::javascript::JavaScriptProjectionContext;

// ======================================================================
// Struct projection
// ======================================================================

/// Partition `used_structs` into standalone target-namespace struct imports and
/// inline helper projections. When a struct has its own canonical module (and
/// is not the module currently being projected), consumers import its type
/// (`dts_only`) and lazy `pack*`/`unpack*` helpers (`runtime_only`) instead of
/// redeclaring `export interface <Struct>` inline (which triggers TS2440).
pub(super) fn project_structs_or_imports(
    context: &JavaScriptProjectionContext,
    current_name: &str,
    used_structs: &[TypeMeta],
    known_types: &HashSet<String>,
    imports: &mut Vec<ProjectedImport>,
) -> Vec<ProjectedStruct> {
    let mut inline_structs = Vec::new();
    let mut imported_struct_names = HashSet::new();
    for s in used_structs {
        let TypeMeta::Struct { name, .. } = s else {
            continue;
        };
        if name == "HResult" {
            continue;
        }
        if name != current_name && context.has_standalone_struct(name) {
            if imported_struct_names.insert(name.as_str()) {
                imports.push(ProjectedImport {
                    symbols: vec![name.clone()],
                    from: format!("./{name}.js"),
                    runtime_only: false,
                    dts_only: true,
                    is_runtime_package: false,
                });
                imports.push(ProjectedImport {
                    symbols: vec![format!("pack{name}"), format!("unpack{name}")],
                    from: format!("./{name}.js"),
                    runtime_only: true,
                    dts_only: false,
                    is_runtime_package: false,
                });
            }
        } else {
            inline_structs.push(s.clone());
        }
    }
    project_struct_helpers(context, &inline_structs, known_types)
}

pub(super) fn project_struct_helpers(
    context: &JavaScriptProjectionContext,
    used_structs: &[TypeMeta],
    known_types: &HashSet<String>,
) -> Vec<ProjectedStruct> {
    used_structs
        .iter()
        .filter_map(|s| {
            let (namespace, name, fields) = match s {
                TypeMeta::Struct {
                    namespace,
                    name,
                    fields,
                } => (namespace, name, fields),
                _ => return None,
            };
            let metadata_name = context.metadata_type_name(namespace, name);
            let full_name = format!("{}.{}", namespace, metadata_name);
            let field_types: Vec<String> = fields
                .iter()
                .map(|f| ts_dynwinrt_type(context, &f.typ))
                .collect();
            let type_expr = format!(
                "DynWinRtType.structType('{}', [{}])",
                full_name,
                field_types.join(", ")
            );

            let ts_fields: Vec<(String, String)> = fields
                .iter()
                .map(|f| {
                    (
                        to_camel_case(&f.name),
                        ts_struct_field_type(context, &f.typ, known_types),
                    )
                })
                .collect();

            if let Some(array) = super::super::structs::field_array(context, s, "v") {
                let object = super::super::structs::field_object(s, "fields");
                return Some(ProjectedStruct {
                    name: name.clone(),
                    requires_struct_fields: true,
                    fields: ts_fields,
                    unpack_params: "v",
                    unpack_body: vec![format!("const fields = v.toStructFields({name}_Type); return {object};")],
                    pack_body: vec![format!("return DynWinRtStruct.fromFields({name}_Type, {array});")],
                    type_expr,
                    namespace: namespace.clone(),
                });
            }
            let (unpack_params, unpack_body) = {
                let field_exprs: Vec<String> = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        format!(
                            "{}: {}",
                            to_camel_case(&f.name),
                            struct_field_getter(context, &f.typ, i)
                        )
                    })
                    .collect();
                let read = format!(
                    "const s = v.asStruct(); try {{ return {{ {} }}; }} finally {{ s.release(); }}",
                    field_exprs.join(", ")
                );
                if super::super::signature::contains_com_storage(s) {
                    let helpers = super::super::signature::lifetime_marker("impl");
                    ("v, parent = undefined", vec![format!(
                        "return {helpers}.fields(_own => {{ {read} }}, parent);"
                    )])
                } else {
                    ("v", vec![read])
                }
            };

            let pack_body = {
                let mut stmts = Vec::with_capacity(fields.len() + 1);
                for (i, f) in fields.iter().enumerate() {
                    let stmt = struct_field_setter(
                        context,
                        &f.typ,
                        i,
                        &format!("v.{}", to_camel_case(&f.name)),
                    );
                    if stmt.starts_with('{') {
                        stmts.push(stmt);
                    } else {
                        stmts.push(format!("{stmt};"));
                    }
                }
                stmts.push("return s;".into());
                vec![format!(
                    "const s = DynWinRtStruct.create({name}_Type); try {{ {} }} catch (_e) {{ s.release(); throw _e; }}",
                    stmts.join(" ")
                )]
            };

            Some(ProjectedStruct {
                name: name.clone(),
                requires_struct_fields: false,
                fields: ts_fields,
                unpack_params,
                unpack_body,
                pack_body,
                type_expr,
                namespace: namespace.clone(),
            })
        })
        .collect()
}
