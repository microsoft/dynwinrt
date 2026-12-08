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
                vec![format!(
                    "const s = v.asStruct(); try {{ return {{ {} }}; }} finally {{ s.release(); }}",
                    field_exprs.join(", ")
                )]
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
                fields: ts_fields,
                unpack_body,
                pack_body,
                type_expr,
                namespace: namespace.clone(),
            })
        })
        .collect()
}
