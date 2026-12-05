// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript struct projection.

use super::*;
use crate::codegen::winrt::javascript::JavaScriptProjectionContext;

// ======================================================================
// Struct projection
// ======================================================================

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
            let full_name = format!("{}.{}", namespace, name);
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

            let unpack_body = {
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
                vec![
                    "const s = v.asStruct();".into(),
                    "try {".into(),
                    format!("    return {{ {} }};", field_exprs.join(", ")),
                    "} finally {".into(),
                    "    s.release();".into(),
                    "}".into(),
                ]
            };

            let pack_body = {
                let mut lines = vec![
                    format!("const s = DynWinRtStruct.create({}_Type);", name),
                    "try {".into(),
                ];
                for (i, f) in fields.iter().enumerate() {
                    let stmt = struct_field_setter(
                        context,
                        &f.typ,
                        i,
                        &format!("v.{}", to_camel_case(&f.name)),
                    );
                    if stmt.starts_with('{') {
                        lines.push(format!("    {stmt}"));
                    } else {
                        lines.push(format!("    {stmt};"));
                    }
                }
                lines.push("    return s;".into());
                lines.push("} catch (_e) {".into());
                lines.push("    s.release();".into());
                lines.push("    throw _e;".into());
                lines.push("}".into());
                lines
            };

            Some(ProjectedStruct {
                name: name.clone(),
                fields: ts_fields,
                unpack_body,
                pack_body,
                type_expr,
                namespace: namespace.clone(),
            })
        })
        .collect()
}
