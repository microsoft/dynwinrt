// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! WinRT collection convenience projections.

use super::super::signature::temporary_array_value;
use super::*;
use crate::codegen::winrt::javascript::JavaScriptProjectionContext;

// ======================================================================
// Collection helpers
// ======================================================================

pub(super) fn should_skip_raw_collection_method(iface: &InterfaceMeta, method_name: &str) -> bool {
    match iface.generic_piid.as_deref() {
        Some(PIID_IVECTOR | PIID_IVECTOR_VIEW) => match method_name {
            "IndexOf" => true,
            "GetMany" => iface
                .generic_args
                .first()
                .is_some_and(|elem| ts_fill_array_create("count", elem).is_some()),
            "ReplaceAll" => {
                iface.generic_piid.as_deref() == Some(PIID_IVECTOR)
                    && iface
                        .generic_args
                        .first()
                        .is_some_and(|elem| ts_fill_array_create("count", elem).is_some())
            }
            _ => false,
        },
        Some(PIID_IMAP_VIEW) => method_name == "Split",
        _ => false,
    }
}

/// Create a fill-array expression for getMany: allocates a DynWinRtArray of
/// `count_var` elements, pre-filled with type-appropriate defaults.
/// Returns `None` for element types that have no typed batch constructor.
fn ts_fill_array_create(count_var: &str, elem: &TypeMeta) -> Option<String> {
    let (method, fill) = match elem.underlying_type() {
        TypeMeta::I8 => ("fromI8Values", "0"),
        TypeMeta::U8 => ("fromU8Values", "0"),
        TypeMeta::I16 => ("fromI16Values", "0"),
        TypeMeta::U16 | TypeMeta::Char16 => ("fromU16Values", "0"),
        TypeMeta::I32 => ("fromI32Values", "0"),
        TypeMeta::U32 => ("fromU32Values", "0"),
        TypeMeta::I64 => ("fromI64Values", "0"),
        TypeMeta::U64 => ("fromU64Values", "0"),
        TypeMeta::F32 => ("fromF32Values", "0"),
        TypeMeta::F64 => ("fromF64Values", "0"),
        TypeMeta::String => ("fromStringValues", "''"),
        _ => return None,
    };
    Some(format!(
        "DynWinRtArray.{}(new Array({}).fill({}))",
        method, count_var, fill
    ))
}

/// Create a DynWinRtArray from a JS array variable for replaceAll.
/// Returns `None` for element types that have no typed batch constructor.
fn ts_array_from_items(
    context: &JavaScriptProjectionContext,
    items_var: &str,
    elem: &TypeMeta,
) -> Option<String> {
    let method = match elem.underlying_type() {
        TypeMeta::I8 => "fromI8Values",
        TypeMeta::U8 => "fromU8Values",
        TypeMeta::I16 => "fromI16Values",
        TypeMeta::U16 | TypeMeta::Char16 => "fromU16Values",
        TypeMeta::I32 => "fromI32Values",
        TypeMeta::U32 => "fromU32Values",
        TypeMeta::I64 => "fromI64Values",
        TypeMeta::U64 => "fromU64Values",
        TypeMeta::F32 => "fromF32Values",
        TypeMeta::F64 => "fromF64Values",
        TypeMeta::String => "fromStringValues",
        _ => return None,
    };
    Some(format!(
        "DynWinRtArray.{}({})",
        method,
        normalize_unsigned_flags_array(context, items_var, elem)
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_collection_helpers(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    members: &mut Vec<ProjectedMember>,
    imports: &mut Vec<ProjectedImport>,
    registrations: &mut Vec<ProjectedRegistration>,
    target: InvokeTarget<'_>,
) {
    let object_expr = target.obj_expr();
    let target_cast_iid = target.cast_iid();
    let Some(piid) = iface.generic_piid.as_deref() else {
        return;
    };

    // If the generic arg is a known parameterized type, it needs to be imported
    // for the IterableIterator<T> / T[] type annotations in DTS
    if !iface.generic_args.is_empty() {
        for arg in &iface.generic_args {
            if matches!(arg, TypeMeta::Struct { .. }) {
                continue;
            }
            let type_name = ts_param_type_safe(context, arg, known_types);
            // Primitive types (string, number, boolean, DynWinRtValue, any) don't need import
            if ![
                "string",
                "number",
                "boolean",
                "DynWinRtValue",
                "DynWinRtArray",
                "any",
                "void",
            ]
            .contains(&type_name.as_str())
                && known_types.contains(&type_name)
                && !delegate_names.contains(&type_name)
            {
                let already_imported = imports.iter().any(|i| i.symbols.contains(&type_name));
                if !already_imported {
                    imports.push(ProjectedImport {
                        symbols: vec![type_name],
                        from: format!("./{}.js", ts_param_type_safe(context, arg, known_types)),
                        runtime_only: false,
                        dts_only: false,
                        is_runtime_package: false,
                    });
                }
            }
        }
    }

    match piid {
        PIID_IVECTOR | PIID_IVECTOR_VIEW if iface.generic_args.len() == 1 => {
            let elem_ts = methods::projected_ts_return_type(
                context,
                Some(&iface.generic_args[0]),
                false,
                known_types,
                delegate_names,
                delegate_sigs,
            );
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::CollectionLength,
                doc: Some(
                    "Alias for {@link size}; matches Array.length / TypedArray.length.".into(),
                ),
            }));
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::CollectionAt { element_type: elem_ts.clone() },
                doc: Some("Element at `index`. Negative indices count from the end (Array.prototype.at semantics).".into()),
            }));
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::CollectionToArray {
                    element_type: elem_ts.clone(),
                },
                doc: Some("Materialize as a plain JS array.".into()),
            }));
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::Iterator {
                    element_type: elem_ts.clone(),
                    body_lines: vec![
                        "const n = this.size;".into(),
                        "for (let i = 0; i < n; i++) yield this.getAt(i);".into(),
                    ],
                },
                doc: None,
            }));

            // indexOf: delegate to WinRT's native IndexOf (returns [u32 index, bool found] via invokeAll)
            let index_of_vtable = iface
                .methods
                .iter()
                .find(|m| m.name == "IndexOf")
                .map(|m| m.vtable_index);
            let iface_var_ref = format!("_{}", iface.name);
            if let Some(idx) = index_of_vtable {
                let m_index_of = interface_method_call(&iface_var_ref, idx);
                // IVector::IndexOf compares COM objects by IUnknown* identity,
                // so never auto-wrap Uint8Array into a transient IBuffer here.
                let needs_owned = type_needs_owned_identity_inputs(&iface.generic_args[0]);
                let sync_expr = if needs_owned {
                    let wrap_value =
                        wrap_owned_identity_arg(context, "value", &iface.generic_args[0], "_own");
                    format!(
                        "{}((_own) => {{ const _r = {m_index_of}.invokeAll({object_expr}, [{wrap_value}]); return _r[1].toBool() ? _r[0].toNumber() : -1; }})",
                        lifetime_marker("withOwnedInputs")
                    )
                } else {
                    let wrap_value = wrap_identity_arg(context, "value", &iface.generic_args[0]);
                    format!(
                        "(() => {{ const _r = {m_index_of}.invokeAll({object_expr}, [{wrap_value}]); return _r[1].toBool() ? _r[0].toNumber() : -1; }})()"
                    )
                };
                members.push(ProjectedMember::Method(ProjectedMethod {
                    name: "indexOf".into(),
                    doc: Some(DocInfo {
                        summary: Some("Return the index of `value`, or -1 if not found.".into()),
                        deprecated: None,
                        returns: None,
                        params: vec![],
                    }),
                    params: vec![ProjectedParam {
                        name: "value".into(),
                        ts_type: collection_identity_input_ts(
                            context,
                            &iface.generic_args[0],
                            known_types,
                            delegate_names,
                            delegate_sigs,
                        ),
                        optional: false,
                        delegate_wrap: None,
                    }],
                    argument_kinds: vec![],
                    return_type: "number".into(),
                    async_kind: AsyncKind::None,
                    is_static: false,
                    invoke_expr: String::new(),
                    sync_return_expr: Some(sync_expr),
                    async_convert_v: None,
                    is_void: false,
                    array_return_expr: None,
                    delegate_wraps: vec![],
                    progress_convert: None,
                    js_only: false,
                    overload_of: None,
                    target_cast_iid: target_cast_iid.clone(),
                }));
            }

            // High-level getMany: T[] wrapper over the raw FillArray-based method
            let iface_var = format!("_{}", iface.name);
            let elem = &iface.generic_args[0];
            if let Some(get_many) = iface.methods.iter().find(|m| m.name == "GetMany") {
                if let Some(fill_expr) = ts_fill_array_create("count", elem) {
                    let fill_index =
                        fill_array_output_index(get_many).expect("GetMany FillArray output");
                    let count_index = method_abi_output_count(get_many) - 1;
                    let fill_value = temporary_array_value(&fill_expr);
                    let invoke = format!(
                        "{}.invokeAll({object_expr}, \
                         [DynWinRtValue.u32(startIndex), {fill_value}])",
                        interface_method_call(&iface_var, get_many.vtable_index)
                    );
                    let arr_convert = convert_array_return(
                        context,
                        "take()",
                        elem,
                        known_types,
                        &NO_DEFERRED,
                        Some("count"),
                    );
                    debug_assert_eq!(fill_index, 0);
                    let return_expr = format!(
                        "{}({invoke}, [(v, take, count) => {arr_convert}], {count_index})",
                        lifetime_marker("projectOwnedOutputs")
                    );
                    members.push(ProjectedMember::Method(ProjectedMethod {
                        name: "getMany".into(),
                        doc: Some(DocInfo {
                            summary: Some(
                                "Copy elements starting at `startIndex` into a new array \
                                 of length `count`."
                                    .into(),
                            ),
                            params: vec![],
                            returns: None,
                            deprecated: None,
                        }),
                        params: vec![
                            ProjectedParam {
                                name: "startIndex".into(),
                                ts_type: "number".into(),
                                optional: false,
                                delegate_wrap: None,
                            },
                            ProjectedParam {
                                name: "count".into(),
                                ts_type: "number".into(),
                                optional: false,
                                delegate_wrap: None,
                            },
                        ],
                        argument_kinds: vec![],
                        return_type: ts_array_type(&elem_ts),
                        async_kind: AsyncKind::None,
                        is_static: false,
                        invoke_expr: String::new(),
                        sync_return_expr: Some(return_expr),
                        async_convert_v: None,
                        is_void: false,
                        array_return_expr: None,
                        delegate_wraps: vec![],
                        progress_convert: None,
                        js_only: false,
                        overload_of: None,
                        target_cast_iid: target_cast_iid.clone(),
                    }));
                }
            }

            // High-level replaceAll (IVector only): accepts T[] instead of DynWinRtArray
            if piid == PIID_IVECTOR {
                if let Some(replace_all_idx) = iface
                    .methods
                    .iter()
                    .find(|m| m.name == "ReplaceAll")
                    .map(|m| m.vtable_index)
                {
                    if let Some(items_expr) = ts_array_from_items(context, "items", elem) {
                        let items_value = temporary_array_value(&items_expr);
                        let invoke = format!(
                            "{}.invoke({object_expr}, \
                             [{items_value}])",
                            interface_method_call(&iface_var, replace_all_idx)
                        );
                        members.push(ProjectedMember::Method(ProjectedMethod {
                            name: "replaceAll".into(),
                            doc: Some(DocInfo {
                                summary: Some(
                                    "Replace all elements in the vector with the provided items."
                                        .into(),
                                ),
                                params: vec![],
                                returns: None,
                                deprecated: None,
                            }),
                            params: vec![ProjectedParam {
                                name: "items".into(),
                                ts_type: ts_array_type(&elem_ts),
                                optional: false,
                                delegate_wrap: None,
                            }],
                            argument_kinds: vec![],
                            return_type: "void".into(),
                            async_kind: AsyncKind::None,
                            is_static: false,
                            invoke_expr: invoke,
                            sync_return_expr: None,
                            async_convert_v: None,
                            is_void: true,
                            array_return_expr: None,
                            delegate_wraps: vec![],
                            progress_convert: None,
                            js_only: false,
                            overload_of: None,
                            target_cast_iid: target_cast_iid.clone(),
                        }));
                    }
                }
            }
        }
        PIID_IITERATOR if iface.generic_args.len() == 1 => {
            let elem_ts = methods::projected_ts_return_type(
                context,
                Some(&iface.generic_args[0]),
                false,
                known_types,
                delegate_names,
                delegate_sigs,
            );
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::IteratorNext {
                    element_type: elem_ts.clone(),
                },
                doc: Some("JS iterator protocol: returns the current element and advances.".into()),
            }));
            // IIterator is already the iterator — [Symbol.iterator]() returns this
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::Iterator {
                    element_type: elem_ts,
                    body_lines: vec!["return this;".into()],
                },
                doc: None,
            }));
        }
        PIID_IITERABLE if iface.generic_args.len() == 1 => {
            let elem_ts = methods::projected_ts_return_type(
                context,
                Some(&iface.generic_args[0]),
                false,
                known_types,
                delegate_names,
                delegate_sigs,
            );
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::Iterator {
                    element_type: elem_ts,
                    body_lines: vec![],
                },
                doc: None,
            }));
        }
        PIID_IMAP | PIID_IMAP_VIEW if iface.generic_args.len() == 2 => {
            // Map keys compare by COM IUnknown* identity: keep IBuffer keys strict.
            let key_ts = collection_identity_input_ts(
                context,
                &iface.generic_args[0],
                known_types,
                delegate_names,
                delegate_sigs,
            );
            let key_read_ts = methods::projected_ts_return_type(
                context,
                Some(&iface.generic_args[0]),
                false,
                known_types,
                delegate_names,
                delegate_sigs,
            );
            let val_ts = methods::projected_ts_return_type(
                context,
                Some(&iface.generic_args[1]),
                false,
                known_types,
                delegate_names,
                delegate_sigs,
            );
            let val_input_ts = collection_input_ts(
                context,
                &iface.generic_args[1],
                known_types,
                delegate_names,
                delegate_sigs,
            );
            // JS Map-like aliases
            let iface_var = format!("_{}", iface.name);
            // get(key) — alias for lookup
            let key_needs_owned = type_needs_owned_identity_inputs(&iface.generic_args[0]);
            if let (Some(lookup_idx), Some(has_idx)) = (
                iface
                    .methods
                    .iter()
                    .find(|m| m.name == "Lookup")
                    .map(|m| m.vtable_index),
                iface
                    .methods
                    .iter()
                    .find(|m| m.name == "HasKey")
                    .map(|m| m.vtable_index),
            ) {
                // Conversion failures must not be mistaken for missing entries.
                let m_lookup = interface_method_call(&iface_var, lookup_idx);
                let m_has = interface_method_call(&iface_var, has_idx);
                let invoke = format!("{m_lookup}.invoke({object_expr}, [_key])");
                let return_convert = methods::convert_projected_return(
                    context,
                    &invoke,
                    Some(&iface.generic_args[1]),
                    known_types,
                    delegate_names,
                    delegate_sigs,
                );
                let get_expr = if key_needs_owned {
                    let key_wrap =
                        wrap_owned_identity_arg(context, "key", &iface.generic_args[0], "_own");
                    format!(
                        "{}((_own) => {{ const _key = {key_wrap}; if (!{m_has}.invoke({object_expr}, [_key]).toBool()) return undefined; return {return_convert}; }})",
                        lifetime_marker("withOwnedInputs")
                    )
                } else {
                    let key_wrap = wrap_identity_arg(context, "key", &iface.generic_args[0]);
                    format!(
                        "(() => {{ const _key = {key_wrap}; if (!{m_has}.invoke({object_expr}, [_key]).toBool()) return undefined; return {return_convert}; }})()"
                    )
                };
                members.push(ProjectedMember::Method(ProjectedMethod {
                    name: "get".into(),
                    doc: Some(DocInfo {
                        summary: Some("Get the value for `key`. Alias for `lookup()`.".into()),
                        deprecated: None,
                        returns: None,
                        params: vec![],
                    }),
                    params: vec![ProjectedParam {
                        name: "key".into(),
                        ts_type: key_ts.clone(),
                        optional: false,
                        delegate_wrap: None,
                    }],
                    argument_kinds: vec![],
                    return_type: format!("{} | undefined", val_ts),
                    async_kind: AsyncKind::None,
                    is_static: false,
                    invoke_expr: String::new(),
                    sync_return_expr: Some(get_expr),
                    async_convert_v: None,
                    is_void: false,
                    array_return_expr: None,
                    delegate_wraps: vec![],
                    progress_convert: None,
                    js_only: false,
                    overload_of: None,
                    target_cast_iid: target_cast_iid.clone(),
                }));
            }
            // has(key) — alias for hasKey
            if let Some(has_idx) = iface
                .methods
                .iter()
                .find(|m| m.name == "HasKey")
                .map(|m| m.vtable_index)
            {
                let m_has = interface_method_call(&iface_var, has_idx);
                let (has_invoke, has_sync) = if key_needs_owned {
                    let key_wrap =
                        wrap_owned_identity_arg(context, "key", &iface.generic_args[0], "_own");
                    let expr = format!(
                        "{}((_own) => {m_has}.invoke({object_expr}, [{key_wrap}]).toBool())",
                        lifetime_marker("withOwnedInputs")
                    );
                    (String::new(), expr)
                } else {
                    let key_wrap = wrap_identity_arg(context, "key", &iface.generic_args[0]);
                    let inv = format!("{m_has}.invoke({object_expr}, [{key_wrap}])");
                    (inv.clone(), format!("{inv}.toBool()"))
                };
                members.push(ProjectedMember::Method(ProjectedMethod {
                    name: "has".into(),
                    doc: Some(DocInfo {
                        summary: Some(
                            "Check if the map contains `key`. Alias for `hasKey()`.".into(),
                        ),
                        deprecated: None,
                        returns: None,
                        params: vec![],
                    }),
                    params: vec![ProjectedParam {
                        name: "key".into(),
                        ts_type: key_ts.clone(),
                        optional: false,
                        delegate_wrap: None,
                    }],
                    argument_kinds: vec![],
                    return_type: "boolean".into(),
                    async_kind: AsyncKind::None,
                    is_static: false,
                    invoke_expr: has_invoke,
                    sync_return_expr: Some(has_sync),
                    async_convert_v: None,
                    is_void: false,
                    array_return_expr: None,
                    delegate_wraps: vec![],
                    progress_convert: None,
                    js_only: false,
                    overload_of: None,
                    target_cast_iid: target_cast_iid.clone(),
                }));
            }
            // set(key, value) — alias for insert (IMap only), returning `this` like JS Map.prototype.set
            if piid == PIID_IMAP {
                if let Some(insert_idx) = iface
                    .methods
                    .iter()
                    .find(|m| m.name == "Insert")
                    .map(|m| m.vtable_index)
                {
                    let m_insert = interface_method_call(&iface_var, insert_idx);
                    let set_needs_owned =
                        key_needs_owned || type_needs_owned_inputs(&iface.generic_args[1]);
                    let set_expr = if set_needs_owned {
                        let key_wrap = super::super::signature::invoke_arg(
                            context,
                            "key",
                            &iface.generic_args[0],
                            Some("_own"),
                            true,
                        );
                        let val_wrap = super::super::signature::invoke_arg(
                            context,
                            "value",
                            &iface.generic_args[1],
                            Some("_own"),
                            false,
                        );
                        format!(
                            "({}((_own) => {m_insert}.invoke({object_expr}, [{key_wrap}, {val_wrap}])), this)",
                            lifetime_marker("withOwnedInputs")
                        )
                    } else {
                        let key_wrap = wrap_identity_arg(context, "key", &iface.generic_args[0]);
                        let val_wrap = wrap_arg(context, "value", &iface.generic_args[1]);
                        format!(
                            "({m_insert}.invoke({object_expr}, [{key_wrap}, {val_wrap}]), this)"
                        )
                    };
                    members.push(ProjectedMember::Method(ProjectedMethod {
                        name: "set".into(),
                        doc: Some(DocInfo {
                            summary: Some(
                                "Set a key-value pair and return `this`. Alias for `insert()`."
                                    .into(),
                            ),
                            deprecated: None,
                            returns: None,
                            params: vec![],
                        }),
                        params: vec![
                            ProjectedParam {
                                name: "key".into(),
                                ts_type: key_ts.clone(),
                                optional: false,
                                delegate_wrap: None,
                            },
                            ProjectedParam {
                                name: "value".into(),
                                ts_type: val_input_ts.clone(),
                                optional: false,
                                delegate_wrap: None,
                            },
                        ],
                        argument_kinds: vec![],
                        return_type: "this".into(),
                        async_kind: AsyncKind::None,
                        is_static: false,
                        invoke_expr: String::new(),
                        sync_return_expr: Some(set_expr),
                        async_convert_v: None,
                        is_void: false,
                        array_return_expr: None,
                        delegate_wraps: vec![],
                        progress_convert: None,
                        js_only: false,
                        overload_of: None,
                        target_cast_iid: target_cast_iid.clone(),
                    }));
                }
                // delete(key) — JS Map.prototype.delete contract: returns false if absent instead of throwing E_BOUNDS
                if let (Some(remove_idx), Some(has_idx)) = (
                    iface
                        .methods
                        .iter()
                        .find(|m| m.name == "Remove")
                        .map(|m| m.vtable_index),
                    iface
                        .methods
                        .iter()
                        .find(|m| m.name == "HasKey")
                        .map(|m| m.vtable_index),
                ) {
                    let m_has = interface_method_call(&iface_var, has_idx);
                    let m_remove = interface_method_call(&iface_var, remove_idx);
                    let del_expr = if key_needs_owned {
                        let key_wrap =
                            wrap_owned_identity_arg(context, "key", &iface.generic_args[0], "_own");
                        format!(
                            "{}((_own) => {{ const _key = {key_wrap}; if (!{m_has}.invoke({object_expr}, [_key]).toBool()) return false; {m_remove}.invoke({object_expr}, [_key]); return true; }})",
                            lifetime_marker("withOwnedInputs")
                        )
                    } else {
                        let key_wrap = wrap_identity_arg(context, "key", &iface.generic_args[0]);
                        format!(
                            "(() => {{ const _key = {key_wrap}; if (!{m_has}.invoke({object_expr}, [_key]).toBool()) return false; {m_remove}.invoke({object_expr}, [_key]); return true; }})()"
                        )
                    };
                    members.push(ProjectedMember::Method(ProjectedMethod {
                        name: "delete".into(),
                        doc: Some(DocInfo {
                            summary: Some("Remove entry by key. Returns `true` if the entry existed and was removed, or `false` if not found.".into()),
                            deprecated: None,
                            returns: None,
                            params: vec![],
                        }),
                        params: vec![ProjectedParam {
                            name: "key".into(),
                            ts_type: key_ts.clone(),
                            optional: false,
                            delegate_wrap: None,
                        }],
                        argument_kinds: vec![],
                        return_type: "boolean".into(),
                        async_kind: AsyncKind::None,
                        is_static: false,
                        invoke_expr: String::new(),
                        sync_return_expr: Some(del_expr),
                        async_convert_v: None,
                        is_void: false,
                        array_return_expr: None,
                        delegate_wraps: vec![],
                        progress_convert: None,
                        js_only: false,
                        overload_of: None,
                        target_cast_iid: target_cast_iid.clone(),
                    }));
                }
            }

            // JS Map iteration protocol: [Symbol.iterator], entries, keys, values, forEach
            let iter_helper = format!("_getIter_{}", iface.name);
            if !registrations.iter().any(|r| r.accessor_name == iter_helper) {
                let key_abi = ts_dynwinrt_type(context, &iface.generic_args[0]);
                let val_abi = ts_dynwinrt_type(context, &iface.generic_args[1]);
                let cache_var = format!("_{}_iterCache", iface.name);
                let meta_fn = lifetime_marker("createWinRtMapIterMeta");
                registrations.push(ProjectedRegistration {
                    accessor_name: iter_helper.clone(),
                    shared_from_module: None,
                    exported: false,
                    inline_code: format!(
                        "let {cache_var};\n\
                         const {iter_helper} = () => ({cache_var} ??= {meta_fn}(DynWinRtType, DynWinRtMethodSig, WinGuid, {key_abi}, {val_abi}));\n"
                    ),
                });
            }
            let key_convert = methods::convert_projected_return(
                context,
                "_kvp.method(6).invoke(_pair, [])",
                Some(&iface.generic_args[0]),
                known_types,
                delegate_names,
                delegate_sigs,
            );
            let value_convert = methods::convert_projected_return(
                context,
                "_kvp.method(7).invoke(_pair, [])",
                Some(&iface.generic_args[1]),
                known_types,
                delegate_names,
                delegate_sigs,
            );
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::MapEntries {
                    key_type: key_read_ts.clone(),
                    value_type: val_ts.clone(),
                    iter_helper: iter_helper.clone(),
                    key_convert: key_convert.clone(),
                    value_convert: value_convert.clone(),
                },
                doc: Some(
                    "Return an iterator of `[key, value]` pairs for each entry in the map.".into(),
                ),
            }));
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::MapKeys {
                    key_type: key_read_ts.clone(),
                    iter_helper: iter_helper.clone(),
                    key_convert,
                },
                doc: Some("Return an iterator of keys for each entry in the map.".into()),
            }));
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::MapValues {
                    value_type: val_ts.clone(),
                    iter_helper,
                    value_convert,
                },
                doc: Some("Return an iterator of values for each entry in the map.".into()),
            }));
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::MapForEach {
                    key_type: key_read_ts.clone(),
                    value_type: val_ts.clone(),
                },
                doc: Some("Execute `callbackfn` once for each key/value pair in the map.".into()),
            }));
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::MapIterator {
                    key_type: key_read_ts,
                    value_type: val_ts,
                    object_values: matches!(iface.generic_args[1], TypeMeta::Object),
                },
                doc: None,
            }));
            members.push(ProjectedMember::Symbol(ProjectedSymbol {
                kind: SymbolKind::CollectionLength,
                doc: Some("Number of entries. Alias for `size`.".into()),
            }));
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_collection_create(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    members: &mut Vec<ProjectedMember>,
    imports: &mut Vec<ProjectedImport>,
    has_flattened_vector: bool,
) {
    let Some(ref piid) = iface.generic_piid else {
        return;
    };
    if piid == PIID_IVECTOR && iface.generic_args.len() == 1 {
        let elem_type = ts_dynwinrt_type(context, &iface.generic_args[0]);
        let elem_ts = collection_input_ts(
            context,
            &iface.generic_args[0],
            known_types,
            delegate_names,
            delegate_sigs,
        );
        let item_wrap = wrap_owned_arg(context, "i", &iface.generic_args[0], "_own");
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "create".into(),
            doc: Some(DocInfo {
                summary: Some("Create a new IVector from an array of items.".into()),
                deprecated: None,
                returns: None,
                params: vec![],
            }),
            params: vec![ProjectedParam {
                name: "items".into(),
                ts_type: ts_array_type(&elem_ts),
                optional: false,
                delegate_wrap: None,
            }],
            argument_kinds: vec![],
            return_type: iface.name.clone(),
            async_kind: AsyncKind::None,
            is_static: true,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "(() => {{ const _items = []; const _owned = []; const _own = (w) => (_owned.push(w), w); try {{ for (let _i = 0; _i < items.length; _i++) {{ const i = items[_i]; _items.push({item_wrap}); }} return {name}._fromOwned(DynWinRtValue.createVector(_items, {elem_type})); }} finally {{ for (let _j = 0; _j < _owned.length; _j++) _owned[_j].release(); }} }})()",
                name = iface.name,
            )),
            async_convert_v: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            progress_convert: None,
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
    } else if piid == PIID_IOBSERVABLE_VECTOR && iface.generic_args.len() == 1 {
        let elem_type = ts_dynwinrt_type(context, &iface.generic_args[0]);
        let elem_ts = collection_input_ts(
            context,
            &iface.generic_args[0],
            known_types,
            delegate_names,
            delegate_sigs,
        );
        let item_wrap = wrap_owned_arg(context, "i", &iface.generic_args[0], "_own");
        let vector_name = context.projected_parameterized_name(
            crate::meta::WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
            "IVector",
            PIID_IVECTOR,
            &iface.generic_args,
        );
        imports.push(ProjectedImport {
            symbols: vec![vector_name.clone()],
            from: format!("./{}.js", vector_name),
            runtime_only: false,
            dts_only: false,
            is_runtime_package: false,
        });
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "asVector".into(),
            doc: Some(DocInfo {
                summary: Some(
                    "Cast this observable collection to its mutable vector interface (vector members are also available directly on this interface)."
                        .into(),
                ),
                deprecated: None,
                returns: None,
                params: vec![],
            }),
            params: vec![],
            argument_kinds: vec![],
            return_type: vector_name.clone(),
            async_kind: AsyncKind::None,
            is_static: false,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "{vector}.from(this._obj)",
                vector = ref_marker(&vector_name),
            )),
            async_convert_v: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            progress_convert: None,
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
        let release = lifetime_marker("releaseProjected");
        let (create_return_type, create_body) = if has_flattened_vector {
            (
                iface.name.clone(),
                format!(
                    "(() => {{ const _items = []; const _owned = []; const _own = (w) => (_owned.push(w), w); try {{ for (let _i = 0; _i < items.length; _i++) {{ const i = items[_i]; _items.push({item_wrap}); }} return {name}._fromOwned(DynWinRtValue.createVector(_items, {elem_type})); }} finally {{ for (let _j = 0; _j < _owned.length; _j++) _owned[_j].release(); }} }})()",
                    name = iface.name,
                ),
            )
        } else {
            (
                format!("{} & {}", iface.name, vector_name),
                format!(
                    "(() => {{ const _items = []; const _owned = []; const _own = (w) => (_owned.push(w), w); let value, observable; try {{ for (let _i = 0; _i < items.length; _i++) {{ const i = items[_i]; _items.push({item_wrap}); }} value = DynWinRtValue.createVector(_items, {elem_type}); observable = {observable}.from(value); const vector = {vector}.from(value); Object.defineProperties(vector, {{ asVector: {{ value: observable.asVector.bind(observable) }}, onVectorChanged: {{ value: observable.onVectorChanged.bind(observable) }}, onceVectorChanged: {{ value: observable.onceVectorChanged.bind(observable) }}, offVectorChanged: {{ value: observable.offVectorChanged.bind(observable) }} }}); return vector; }} catch (_e) {{ if (observable) {release}(observable); throw _e; }} finally {{ value?.release(); for (let _j = 0; _j < _owned.length; _j++) _owned[_j].release(); }} }})()",
                    observable = iface.name,
                    vector = ref_marker(&vector_name),
                ),
            )
        };
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "create".into(),
            doc: Some(DocInfo {
                summary: Some("Create an observable mutable vector from an array of items.".into()),
                deprecated: None,
                returns: None,
                params: vec![],
            }),
            params: vec![ProjectedParam {
                name: "items".into(),
                ts_type: ts_array_type(&elem_ts),
                optional: false,
                delegate_wrap: None,
            }],
            argument_kinds: vec![],
            return_type: create_return_type,
            async_kind: AsyncKind::None,
            is_static: true,
            invoke_expr: String::new(),
            sync_return_expr: Some(create_body),
            async_convert_v: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            progress_convert: None,
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
    } else if piid == PIID_IOBSERVABLE_MAP && iface.generic_args.len() == 2 {
        let map_name = context.projected_parameterized_name(
            crate::meta::WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
            "IMap",
            PIID_IMAP,
            &iface.generic_args,
        );
        imports.push(ProjectedImport {
            symbols: vec![map_name.clone()],
            from: format!("./{}.js", map_name),
            runtime_only: false,
            dts_only: false,
            is_runtime_package: false,
        });
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "asMap".into(),
            doc: Some(DocInfo {
                summary: Some(
                    "Cast this observable map to its mutable map interface (map members are also available directly on this interface)."
                        .into(),
                ),
                deprecated: None,
                returns: None,
                params: vec![],
            }),
            params: vec![],
            argument_kinds: vec![],
            return_type: map_name.clone(),
            async_kind: AsyncKind::None,
            is_static: false,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "{map}.from(this._obj)",
                map = ref_marker(&map_name),
            )),
            async_convert_v: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            progress_convert: None,
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
    } else if piid == PIID_IMAP && iface.generic_args.len() == 2 {
        let key_type = ts_dynwinrt_type(context, &iface.generic_args[0]);
        let val_type = ts_dynwinrt_type(context, &iface.generic_args[1]);
        // Map keys compare by COM IUnknown* identity: keep IBuffer keys strict.
        let key_wrap = wrap_owned_identity_arg(context, "k", &iface.generic_args[0], "_own");
        let val_wrap = wrap_owned_arg(context, "v", &iface.generic_args[1], "_own");
        let key_ts = collection_identity_input_ts(
            context,
            &iface.generic_args[0],
            known_types,
            delegate_names,
            delegate_sigs,
        );
        let val_ts = collection_input_ts(
            context,
            &iface.generic_args[1],
            known_types,
            delegate_names,
            delegate_sigs,
        );
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "create".into(),
            doc: Some(DocInfo {
                summary: Some("Create a new IMap from a JavaScript Map.".into()),
                deprecated: None,
                returns: None,
                params: vec![],
            }),
            params: vec![ProjectedParam {
                name: "entries".into(),
                ts_type: format!("Map<{}, {}>", key_ts, val_ts),
                optional: false,
                delegate_wrap: None,
            }],
            argument_kinds: vec![Some(JsArgumentKind::Map {
                wrapper: None,
                iid_expr: None,
            })],
            return_type: iface.name.clone(),
            async_kind: AsyncKind::None,
            is_static: true,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "(() => {{ if (!(entries instanceof Map)) throw new TypeError('{name}.create(entries) requires a Map'); const _keys = []; const _values = []; const _owned = []; const _own = (w) => (_owned.push(w), w); try {{ for (const [k, v] of entries) {{ _keys.push({key_wrap}); _values.push({val_wrap}); }} return {name}._fromOwned(DynWinRtValue.createMap(_keys, _values, {key_type}, {val_type})); }} finally {{ for (let _j = 0; _j < _owned.length; _j++) _owned[_j].release(); }} }})()",
                name = iface.name,
            )),
            async_convert_v: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            progress_convert: None,
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "create".into(),
            doc: Some(DocInfo {
                summary: Some("Create a new IMap from parallel arrays of keys and values.".into()),
                deprecated: None, returns: None, params: vec![],
            }),
            params: vec![
                ProjectedParam { name: "keys".into(), ts_type: ts_array_type(&key_ts), optional: false, delegate_wrap: None },
                ProjectedParam { name: "values".into(), ts_type: ts_array_type(&val_ts), optional: false, delegate_wrap: None },
            ],
            argument_kinds: vec![
                Some(JsArgumentKind::Array(array_element_kind(
                    &iface.generic_args[0],
                ))),
                Some(JsArgumentKind::Array(array_element_kind(
                    &iface.generic_args[1],
                ))),
            ],
            return_type: iface.name.clone(),
            async_kind: AsyncKind::None,
            is_static: true,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "(() => {{ const _keys = []; const _values = []; const _owned = []; const _own = (w) => (_owned.push(w), w); try {{ for (let _i = 0; _i < keys.length; _i++) {{ const k = keys[_i]; _keys.push({key_wrap}); }} for (let _i = 0; _i < values.length; _i++) {{ const v = values[_i]; _values.push({val_wrap}); }} return {name}._fromOwned(DynWinRtValue.createMap(_keys, _values, {key_type}, {val_type})); }} finally {{ for (let _j = 0; _j < _owned.length; _j++) _owned[_j].release(); }} }})()",
                name = iface.name,
            )),
            async_convert_v: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            progress_convert: None,
            js_only: false, overload_of: None,
            target_cast_iid: None,
        }));
    }
}
