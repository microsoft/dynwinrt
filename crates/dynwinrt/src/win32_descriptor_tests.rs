// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::{
    Arc, Barrier, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::json;

use super::*;

fn point_descriptor() -> String {
    let layout = json!({
        "size": 8,
        "alignment": 4,
        "fields": [
            { "name": "x", "offset": 0, "count": 1, "type": { "kind": "i32" } },
            { "name": "y", "offset": 4, "count": 1, "type": { "kind": "i32" } }
        ]
    });
    json!({
        "name": "Tests.POINT",
        "kind": "struct",
        "x86": layout,
        "x64": layout,
        "arm64": layout
    })
    .to_string()
}

fn process_info_descriptor() -> String {
    let make = |wide: bool| {
        let ptr = if wide { 8 } else { 4 };
        json!({
            "size": ptr * 2 + 8,
            "alignment": ptr,
            "fields": [
                { "name": "hProcess", "offset": 0, "count": 1, "type": { "kind": "handle", "cleanup": "closeHandle" } },
                { "name": "hThread", "offset": ptr, "count": 1, "type": { "kind": "handle", "cleanup": "closeHandle" } },
                { "name": "dwProcessId", "offset": ptr * 2, "count": 1, "type": { "kind": "u32" } },
                { "name": "dwThreadId", "offset": ptr * 2 + 4, "count": 1, "type": { "kind": "u32" } }
            ]
        })
    };
    json!({
        "name": "Windows.Win32.System.Threading.PROCESS_INFORMATION",
        "kind": "struct",
        "outputFields": ["hProcess", "hThread", "dwProcessId", "dwThreadId"],
        "x86": make(false),
        "x64": make(true),
        "arm64": make(true)
    })
    .to_string()
}

#[test]
fn descriptor_and_layout_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<NativeAggregateLayout>();
    assert_send_sync::<Arc<NativeAggregateLayout>>();
    assert_send_sync::<AggregateDescriptor>();
    assert_send_sync::<Arc<AggregateDescriptor>>();
    assert_send_sync::<FieldDescriptor>();
    assert_send_sync::<FunctionSpec>();
    assert_send_sync::<ParsedFunctionSpec>();
}

#[test]
fn cached_descriptor_reuses_parsed_arc_and_by_value_layout_across_threads() {
    let desc = point_descriptor();
    let first = AggregateDescriptor::cached(&desc).unwrap();
    let second = AggregateDescriptor::cached(&desc).unwrap();
    assert!(Arc::ptr_eq(&first, &second));

    // Weakly cached by-value NativeAggregateLayout is shared among active
    // callers, released immediately when all caller Arcs drop, and cleanly
    // recompiled on next use.
    let layout_a = first.by_value_layout().unwrap();
    let layout_b = second.by_value_layout().unwrap();
    assert!(Arc::ptr_eq(&layout_a, &layout_b));
    assert_eq!(layout_a.size(), 8);
    assert_eq!(layout_a.identity(), desc);

    let weak = Arc::downgrade(&layout_a);
    drop(layout_a);
    assert_eq!(weak.strong_count(), 1);
    drop(layout_b);
    assert_eq!(weak.strong_count(), 0);
    assert_eq!(first.call_layout.lock().unwrap().strong_count(), 0);

    let layout_c = first.by_value_layout().unwrap();
    assert_eq!(layout_c.size(), 8);
    assert_eq!(layout_c.identity(), desc);
    assert_eq!(first.call_layout.lock().unwrap().strong_count(), 1);
    drop(layout_c);
    assert_eq!(first.call_layout.lock().unwrap().strong_count(), 0);

    // Concurrent cache lookups resolve to the exact same Arc.
    let cache = Arc::new(Mutex::new(DescriptorCache::new(4, 4096)));
    let barrier = Arc::new(Barrier::new(8));
    let parses = Arc::new(AtomicUsize::new(0));
    let handles = (0..8)
        .map(|_| {
            let cache = Arc::clone(&cache);
            let barrier = Arc::clone(&barrier);
            let parses = Arc::clone(&parses);
            let desc = desc.clone();
            std::thread::spawn(move || {
                DescriptorCache::get_or_parse(&cache, &desc, |raw| {
                    parses.fetch_add(1, Ordering::SeqCst);
                    barrier.wait();
                    AggregateDescriptor::parse(raw)
                })
                .unwrap()
            })
        })
        .collect::<Vec<_>>();
    let results = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect::<Vec<_>>();
    assert!(results.iter().all(|item| Arc::ptr_eq(item, &results[0])));
}

#[test]
fn descriptor_cache_is_bounded_evicts_oldest_and_never_caches_errors() {
    let cache = Mutex::new(DescriptorCache::new(2, 512));
    assert!(
        DescriptorCache::get_or_parse(&cache, "{bad json", AggregateDescriptor::parse).is_err()
    );
    assert!(cache.lock().unwrap().entries.is_empty());

    let make_desc = |tag: usize| {
        let layout = json!({
            "size": 4,
            "alignment": 4,
            "fields": [{ "name": "v", "offset": 0, "count": 1, "type": { "kind": "u32" } }]
        });
        json!({
            "name": format!("Tests.Bounded{tag}"),
            "kind": "struct",
            "x86": layout,
            "x64": layout,
            "arm64": layout
        })
        .to_string()
    };
    let d1 = make_desc(1);
    let d2 = make_desc(2);
    let d3 = make_desc(3);
    let a1 = DescriptorCache::get_or_parse(&cache, &d1, AggregateDescriptor::parse).unwrap();
    let _a2 = DescriptorCache::get_or_parse(&cache, &d2, AggregateDescriptor::parse).unwrap();
    let _a3 = DescriptorCache::get_or_parse(&cache, &d3, AggregateDescriptor::parse).unwrap();
    assert_eq!(cache.lock().unwrap().entries.len(), 2);
    // d1 was evicted, so parsing d1 again produces a distinct Arc.
    let a1_re = DescriptorCache::get_or_parse(&cache, &d1, AggregateDescriptor::parse).unwrap();
    assert!(!Arc::ptr_eq(&a1, &a1_re));

    // Oversized valid descriptors bypass the cache cleanly.
    let padded = format!("{d1}{}", " ".repeat(600));
    let uncached =
        DescriptorCache::get_or_parse(&cache, &padded, AggregateDescriptor::parse).unwrap();
    assert_eq!(uncached.name(), "Tests.Bounded1");
    assert_eq!(cache.lock().unwrap().entries.len(), 2);
}

#[test]
fn field_lookup_and_checked_read_write_by_index_and_name() {
    let layout = json!({
        "size": 40,
        "alignment": 8,
        "fields": [
            { "name": "b", "offset": 0, "count": 1, "type": { "kind": "u8" } },
            { "name": "flag", "offset": 4, "count": 1, "type": { "kind": "i32" } },
            { "name": "count", "offset": 8, "count": 1, "type": { "kind": "u32" } },
            { "name": "ratio", "offset": 16, "count": 1, "type": { "kind": "f64" } },
            { "name": "id", "offset": 24, "count": 1, "type": { "kind": "guid" } }
        ]
    });
    let desc_json = json!({
        "name": "Tests.Scalars",
        "kind": "struct",
        "x86": layout,
        "x64": layout,
        "arm64": layout
    })
    .to_string();
    let desc = AggregateDescriptor::parse(&desc_json).unwrap();
    let buf = desc.create_buffer(None).unwrap();

    // O(1) index-based and name-based writes + reads.
    let count_idx = desc.field_index("count").unwrap();
    desc.write_u32_at(&buf, count_idx, 12345).unwrap();
    desc.write_bool32(&buf, "flag", true).unwrap();
    desc.write_scalar(&buf, "b", FieldValue::U8(0xAB)).unwrap();
    desc.write_scalar(&buf, "ratio", FieldValue::F64(3.5))
        .unwrap();
    let guid = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    desc.write_scalar(&buf, "id", FieldValue::Guid(guid))
        .unwrap();

    assert_eq!(desc.read_scalar(&buf, "b").unwrap(), FieldValue::U8(0xAB));
    assert_eq!(desc.read_scalar(&buf, "flag").unwrap(), FieldValue::I32(1));
    assert_eq!(
        desc.read_scalar_at(&buf, count_idx).unwrap(),
        FieldValue::U32(12345)
    );
    assert_eq!(
        desc.read_scalar(&buf, "ratio").unwrap(),
        FieldValue::F64(3.5)
    );
    assert_eq!(
        desc.read_scalar(&buf, "id").unwrap(),
        FieldValue::Guid(guid)
    );

    // Result-gated read rejects before successful native call, succeeds after.
    assert!(
        desc.read_result_u32(&buf, "count")
            .unwrap_err()
            .message()
            .contains("before a successful")
    );
    unsafe { buf.mark_legacy(true) }.unwrap();
    assert_eq!(desc.read_result_u32(&buf, "count").unwrap(), 12345);
    assert_eq!(desc.read_result_u32_at(&buf, count_idx).unwrap(), 12345);

    // Type mismatch and wrong buffer identity fail closed.
    assert!(
        desc.write_u32(&buf, "flag", 1)
            .unwrap_err()
            .message()
            .contains("not u32")
    );
    assert!(
        desc.write_bool32(&buf, "count", true)
            .unwrap_err()
            .message()
            .contains("not BOOL")
    );
    assert!(
        desc.write_u32(&buf, "missing", 1)
            .unwrap_err()
            .message()
            .contains("unknown native field")
    );
    let other_desc = AggregateDescriptor::parse(&point_descriptor()).unwrap();
    let other_buf = other_desc.create_buffer(None).unwrap();
    assert!(
        desc.write_u32(&other_buf, "count", 1)
            .unwrap_err()
            .message()
            .contains("type mismatch")
    );
}

#[test]
fn output_fields_precompute_result_indices_and_reject_incomplete_contracts() {
    let desc = AggregateDescriptor::parse(&process_info_descriptor()).unwrap();
    assert!(desc.contains_pointers());
    assert_eq!(desc.field("hProcess").unwrap().result_field_index, Some(0));
    assert_eq!(desc.field("hThread").unwrap().result_field_index, Some(1));
    assert_eq!(
        desc.field("dwProcessId").unwrap().result_field_index,
        Some(2)
    );
    assert_eq!(
        desc.field("dwThreadId").unwrap().result_field_index,
        Some(3)
    );
    assert!(
        desc.create_buffer(Some(&vec![0u8; desc.size()]))
            .unwrap_err()
            .message()
            .contains("raw bytes")
    );
    let buf = desc.create_buffer(None).unwrap();
    assert!(
        desc.read_bytes(&buf)
            .unwrap_err()
            .message()
            .contains("unavailable")
    );
    assert!(desc.by_value_layout().is_err());

    // Omitting an owned handle from outputFields fails closed.
    let mut bad: serde_json::Value = serde_json::from_str(&process_info_descriptor()).unwrap();
    bad["outputFields"] = json!(["hProcess", "dwProcessId"]);
    assert!(AggregateDescriptor::parse(&bad.to_string()).is_err());

    // Duplicate outputFields entry fails closed.
    bad["outputFields"] = json!(["hProcess", "hThread", "hProcess"]);
    assert!(AggregateDescriptor::parse(&bad.to_string()).is_err());
}

#[test]
fn strict_unknown_field_rejection_and_layout_bounds_fail_closed() {
    let base: serde_json::Value = serde_json::from_str(&point_descriptor()).unwrap();

    // Root unknown key & unsupported ABI marker.
    for extra_key in ["unknown", "packed", "pack", "bitfield"] {
        let mut mutated = base.clone();
        mutated[extra_key] = json!(true);
        let err = AggregateDescriptor::parse(&mutated.to_string()).unwrap_err();
        assert!(
            err.message().contains(extra_key),
            "expected key `{extra_key}` in error: {}",
            err.message()
        );
    }

    // Layout-level unknown key.
    let mut layout_extra = base.clone();
    layout_extra["x64"]["pack"] = json!(1);
    assert!(AggregateDescriptor::parse(&layout_extra.to_string()).is_err());

    // Field-level unknown key.
    let mut field_extra = base.clone();
    field_extra["x64"]["fields"][0]["bitWidth"] = json!(8);
    assert!(AggregateDescriptor::parse(&field_extra.to_string()).is_err());

    // Field-type unknown key.
    let mut type_extra = base.clone();
    type_extra["x64"]["fields"][0]["type"]["signed"] = json!(true);
    assert!(AggregateDescriptor::parse(&type_extra.to_string()).is_err());

    // Alignment, size, overlap, and overflow rejections.
    let mut bad_align = base.clone();
    bad_align["x64"]["alignment"] = json!(3);
    assert!(AggregateDescriptor::parse(&bad_align.to_string()).is_err());

    let mut bad_size = base.clone();
    bad_size["x64"]["size"] = json!(MAX_NATIVE_AGGREGATE_SIZE + 8);
    assert!(AggregateDescriptor::parse(&bad_size.to_string()).is_err());

    let mut overlapping = base.clone();
    overlapping["x64"]["fields"][1]["offset"] = json!(2);
    assert!(
        AggregateDescriptor::parse(&overlapping.to_string())
            .unwrap_err()
            .message()
            .contains("overlap")
    );

    let mut overflow = base.clone();
    overflow["x64"]["fields"][0]["count"] = json!(u64::MAX / 2);
    assert!(AggregateDescriptor::parse(&overflow.to_string()).is_err());

    // Deep nesting fails closed before stack overflow.
    let mut nested = json!({
        "size": 4,
        "alignment": 4,
        "fields": [{ "name": "leaf", "offset": 0, "count": 1, "type": { "kind": "u32" } }]
    });
    for depth in 0..=MAX_NATIVE_AGGREGATE_NESTING_DEPTH {
        nested = json!({
            "size": 4,
            "alignment": 4,
            "fields": [{
                "name": "inner",
                "offset": 0,
                "count": 1,
                "type": { "kind": "struct", "name": format!("Tests.D{depth}"), "layout": nested }
            }]
        });
    }
    let deep = json!({
        "name": "Tests.TooDeep",
        "kind": "struct",
        "x86": nested,
        "x64": nested,
        "arm64": nested
    })
    .to_string();
    assert!(
        AggregateDescriptor::parse(&deep)
            .unwrap_err()
            .message()
            .contains("nesting depth")
    );
}

#[test]
fn win64_irregular_by_value_sizes_and_arm64_union_gates_fail_closed() {
    // Pure cross-architecture layout parsing handles foreign pointer widths
    // (e.g. 4-byte x86 handles inside PROCESS_INFORMATION on an x64 host)
    // without constructing a host-width NativeAggregatePointerLayout.
    let x86_proc = parse_descriptor_for_arch_internal(&process_info_descriptor(), "x86").unwrap();
    assert_eq!(x86_proc.size, 16);
    assert_eq!(x86_proc.alignment, 4);
    assert_eq!(x86_proc.result_fields.len(), 4);

    // Win64 top-level 3, 5, 6, 7-byte structs are valid for pointer storage
    // and valid on x86/arm64, but rejected for x64 by-value passage.
    for size in [3usize, 5, 6, 7] {
        let layout = json!({
            "size": size,
            "alignment": 1,
            "fields": [{ "name": "bytes", "offset": 0, "count": size, "type": { "kind": "u8" } }]
        });
        let raw = json!({
            "name": format!("Tests.Bytes{size}"),
            "kind": "struct",
            "x86": layout,
            "x64": layout,
            "arm64": layout
        })
        .to_string();
        let host = AggregateDescriptor::parse(&raw).unwrap();
        // Pointer buffer allocation on the host architecture still succeeds.
        assert_eq!(host.create_buffer(None).unwrap().layout().size(), size);
        // Win64 by-value gate rejects 3/5/6/7-byte structs.
        let err = validate_by_value_descriptor_for_arch(&raw, "x64").unwrap_err();
        assert!(err.message().contains("Win64"), "{}", err.message());
        // x86 and arm64 by-value validation accepts them.
        assert!(validate_by_value_descriptor_for_arch(&raw, "x86").is_ok());
        assert!(validate_by_value_descriptor_for_arch(&raw, "arm64").is_ok());
    }

    // Standard Win64 sizes (1, 2, 4, 8, 12, 16) pass by-value validation.
    for size in [1usize, 2, 4, 8, 12, 16] {
        let layout = json!({
            "size": size,
            "alignment": 1,
            "fields": [{ "name": "bytes", "offset": 0, "count": size, "type": { "kind": "u8" } }]
        });
        let raw = json!({
            "name": format!("Tests.Ok{size}"),
            "kind": "struct",
            "x86": layout,
            "x64": layout,
            "arm64": layout
        })
        .to_string();
        assert!(validate_by_value_descriptor_for_arch(&raw, "x64").is_ok());
    }

    // Unions and structs containing nested unions are allowed as pointer
    // aggregates, but rejected for by-value passage (with explicit ARM64 gate).
    let union_layout = json!({
        "size": 8,
        "alignment": 8,
        "fields": [
            { "name": "asU64", "offset": 0, "count": 1, "type": { "kind": "u64" } },
            { "name": "asF64", "offset": 0, "count": 1, "type": { "kind": "f64" } }
        ]
    });
    let top_union = json!({
        "name": "Tests.Union",
        "kind": "union",
        "x86": union_layout,
        "x64": union_layout,
        "arm64": union_layout
    })
    .to_string();
    assert!(
        validate_by_value_descriptor_for_arch(&top_union, "arm64")
            .unwrap_err()
            .message()
            .contains("ARM64")
    );
    assert!(validate_by_value_descriptor_for_arch(&top_union, "x64").is_err());

    let struct_with_union_layout = json!({
        "size": 16,
        "alignment": 8,
        "fields": [
            { "name": "tag", "offset": 0, "count": 1, "type": { "kind": "u32" } },
            {
                "name": "payload",
                "offset": 8,
                "count": 1,
                "type": { "kind": "union", "name": "Tests.InnerUnion", "layout": union_layout }
            }
        ]
    });
    let struct_with_union = json!({
        "name": "Tests.Tagged",
        "kind": "struct",
        "x86": struct_with_union_layout,
        "x64": struct_with_union_layout,
        "arm64": struct_with_union_layout
    })
    .to_string();
    let parsed_host = AggregateDescriptor::parse(&struct_with_union).unwrap();
    assert!(parsed_host.contains_union());
    // Pointer buffer succeeds on host architecture (e.g., INPUT / SYSTEM_INFO style structs).
    assert!(parsed_host.create_buffer(None).is_ok());
    // Host by-value validation rejects nested unions.
    assert!(parsed_host.validate_by_value().is_err());
    // ARM64 by-value gate rejects it explicitly.
    assert!(
        validate_by_value_descriptor_for_arch(&struct_with_union, "arm64")
            .unwrap_err()
            .message()
            .contains("ARM64")
    );
}

#[test]
fn function_spec_parser_lowers_aggregates_pointees_and_scalar_delivery_flag() {
    let point = point_descriptor();
    let proc_info = process_info_descriptor();
    let parsed = parse_function_spec(FunctionSpec {
        dll: "user32.dll".into(),
        entry_point: "PtInRect".into(),
        parameters: vec![
            ParameterSpec {
                typ: "pointer".into(),
                direction: "in".into(),
                nullable: Some(false),
                cleanup: None,
                consumes_resource: None,
                resource_cleanup: None,
                aggregate_descriptor: None,
                pointee_descriptor: Some(proc_info),
            },
            ParameterSpec {
                typ: "pointer".into(),
                direction: "in".into(),
                nullable: Some(false),
                cleanup: None,
                consumes_resource: None,
                resource_cleanup: None,
                aggregate_descriptor: Some(point),
                pointee_descriptor: None,
            },
        ],
        return_type: Some("bool32".into()),
        return_cleanup: None,
        success_rule: Some("nonzero".into()),
        capture_last_error: Some(false),
        calling_convention: Some("system".into()),
        return_aggregate_descriptor: None,
        call_contract_descriptor: None,
    })
    .unwrap();

    assert_eq!(parsed.plan_spec.parameters.len(), 2);
    assert!(parsed.parameter_pointees[0].is_some());
    assert!(parsed.plan_spec.parameter_aggregates[1].is_some());
    assert_eq!(parsed.plan_spec.return_type, Some(Type::Bool32));
    assert!(parsed.return_delivery_guaranteed);

    // Non-guaranteed v3 contract turns off direct scalar delivery.
    let v3_non_guaranteed = json!({
        "version": 3,
        "results": [{
            "target": { "kind": "return" },
            "onSuccess": { "kind": "defined", "ownership": { "kind": "value" }, "delivery": "deliver" },
            "onFailure": { "kind": "undefined" }
        }]
    })
    .to_string();
    assert!(
        !direct_scalar_return_delivery_guaranteed(
            Some(Type::I32),
            false,
            Cleanup::None,
            Some(&v3_non_guaranteed),
        )
        .unwrap()
    );
}

#[test]
fn direct_handle_requires_borrowed_delivery_for_every_outcome() {
    let borrowed =
        json!({"kind": "defined", "ownership": {"kind": "borrowed"}, "delivery": "deliver"});
    let mut contract = json!({
        "version": 3,
        "results": [{
            "target": {"kind": "return"},
            "onSuccess": borrowed,
            "onFailure": borrowed,
        }]
    });
    let allowed = |typ, cleanup, contract: &serde_json::Value| {
        direct_scalar_return_delivery_guaranteed(
            Some(typ),
            false,
            cleanup,
            Some(&contract.to_string()),
        )
        .unwrap()
    };
    assert!(allowed(Type::Handle, Cleanup::None, &contract));
    assert!(!allowed(Type::Pointer, Cleanup::None, &contract));
    assert!(!allowed(Type::FunctionPointer, Cleanup::None, &contract));
    assert!(!allowed(Type::Handle, Cleanup::CloseHandle, &contract));
    contract["results"][0]["overrides"] = json!([{
        "when": {"succeeded": false}, "policy": {"kind": "undefined"},
    }]);
    assert!(!allowed(Type::Handle, Cleanup::None, &contract));
}

#[test]
fn descriptor_parser_recognizes_all_expanded_cleanup_kinds() {
    for (name, expected) in [
        ("closeSocket", Cleanup::CloseSocket),
        ("findClose", Cleanup::FindClose),
        ("destroyWindow", Cleanup::DestroyWindow),
        ("destroyIcon", Cleanup::DestroyIcon),
        ("destroyMenu", Cleanup::DestroyMenu),
        ("deleteObject", Cleanup::DeleteObject),
        ("deleteDC", Cleanup::DeleteDC),
        ("certCloseStore", Cleanup::CertCloseStore),
        ("unmapViewOfFile", Cleanup::UnmapViewOfFile),
        ("netApiBufferFree", Cleanup::NetApiBufferFree),
    ] {
        assert_eq!(parse_cleanup(name).unwrap(), expected);
        assert_eq!(parse_cleanup(&name.to_ascii_lowercase()).unwrap(), expected);
    }
    assert!(parse_cleanup("unknownCleanup").is_err());
    assert_eq!(
        parse_success_rule("validSocket").unwrap(),
        SuccessRule::ReturnValidSocket
    );
    assert_eq!(
        parse_success_rule("returnValidSocket").unwrap(),
        SuccessRule::ReturnValidSocket
    );
}
