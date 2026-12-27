// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{ir::*, test_support::*, *};
use crate::win32_metadata::*;

fn field(name: &str, typ: RawType, count: Option<usize>) -> RawNativeField {
    RawNativeField {
        name: name.into(),
        typ,
        fixed_count: count,
        bitfield: false,
        flexible_array: false,
    }
}

fn layout(kind: RawLayoutKind, fields: Vec<RawNativeField>) -> RawNativeLayoutSet {
    RawNativeLayoutSet {
        recursive: false,
        evidence: None,
        variants: vec![RawNativeLayout {
            architectures: RawArchitectures {
                x86: true,
                x64: true,
                arm64: true,
            },
            kind,
            packing: RawPacking::Default,
            declared_size: None,
            forced_alignment: None,
            fields,
        }],
    }
}

fn record(name: &str, layout: RawNativeLayoutSet, depth: u8) -> RawType {
    RawType {
        base: RawBaseType::Named {
            namespace: "Tests.Layouts".into(),
            name: name.into(),
            kind: RawNamedKind::NativeStruct {
                layout: Box::new(layout),
            },
        },
        pointer_depth: depth,
        constness: RawConstness::Mutable,
    }
}

fn argument(
    name: &str,
    layout: RawNativeLayoutSet,
    depth: u8,
    direction: RawDirection,
) -> RawFunction {
    let mut function = synthetic_function(name);
    function.parameters.push(parameter(
        "record",
        record("RECORD", layout, depth),
        direction,
    ));
    function
}

fn projected_layout(function: &ProjectedFunction) -> &NativeLayout {
    let InputExpression::NativeAggregate { layout, .. } = &function.inputs[0] else {
        panic!("native aggregate input")
    };
    layout
}

#[test]
fn native_layout_padding_arrays_and_pointer_sized_scalars_match_each_architecture() {
    let fixed = layout(
        RawLayoutKind::Sequential,
        vec![
            field("tag", scalar(RawScalar::U8), None),
            field("wide", scalar(RawScalar::U64), None),
            field("samples", scalar(RawScalar::U16), Some(3)),
        ],
    );
    let projected = project_one(argument("FixedArrayRecord", fixed, 1, RawDirection::In));
    let native = projected_layout(&projected);
    for architecture in [&native.x86, &native.x64, &native.arm64] {
        assert_eq!((architecture.size, architecture.alignment), (24, 8));
        assert_eq!(
            architecture.fields,
            vec![
                NativeField {
                    name: "tag".into(),
                    offset: 0,
                    count: 1,
                    typ: NativeFieldType::Scalar(NativeScalar::U8)
                },
                NativeField {
                    name: "wide".into(),
                    offset: 8,
                    count: 1,
                    typ: NativeFieldType::Scalar(NativeScalar::U64)
                },
                NativeField {
                    name: "samples".into(),
                    offset: 16,
                    count: 3,
                    typ: NativeFieldType::Scalar(NativeScalar::U16)
                },
            ]
        );
    }
    let sized = layout(
        RawLayoutKind::Sequential,
        vec![
            field("tag", scalar(RawScalar::U8), None),
            field("word", scalar(RawScalar::NativeUsize), None),
            field("tail", scalar(RawScalar::U16), None),
        ],
    );
    let projected = project_one(argument("NativeWidthRecord", sized, 0, RawDirection::In));
    let native = projected_layout(&projected);
    assert!(native.by_value_compatible);
    for (architecture, size, alignment, offsets) in [
        (&native.x86, 12, 4, [0, 4, 8]),
        (&native.x64, 24, 8, [0, 8, 16]),
        (&native.arm64, 24, 8, [0, 8, 16]),
    ] {
        assert_eq!(
            (architecture.size, architecture.alignment),
            (size, alignment)
        );
        assert_eq!(
            architecture
                .fields
                .iter()
                .map(|f| f.offset)
                .collect::<Vec<_>>(),
            offsets
        );
    }
    assert_eq!(
        projected.runtime.parameters[0].aggregate.as_ref(),
        Some(native)
    );
    assert!(matches!(
        projected.inputs[0],
        InputExpression::NativeAggregate { by_value: true, .. }
    ));
}

#[test]
fn union_members_overlap_but_union_values_cannot_be_passed_by_value() {
    let union = layout(
        RawLayoutKind::Union,
        vec![
            field("small", scalar(RawScalar::U32), None),
            field("large", scalar(RawScalar::U64), None),
        ],
    );
    let nested = layout(
        RawLayoutKind::Sequential,
        vec![
            field("tag", scalar(RawScalar::U8), None),
            field("payload", record("PAYLOAD", union.clone(), 0), Some(2)),
        ],
    );
    for direction in [RawDirection::In, RawDirection::Out, RawDirection::InOut] {
        let projected = project_one(argument("UnionPointer", union.clone(), 1, direction));
        let native = projected_layout(&projected);
        assert_eq!(native.kind, NativeAggregateKind::Union);
        assert_eq!((native.x64.size, native.x64.alignment), (8, 8));
        assert_eq!(
            native
                .x64
                .fields
                .iter()
                .map(|f| f.offset)
                .collect::<Vec<_>>(),
            [0, 0]
        );
        assert_eq!(
            projected.parameters[0].typ,
            SurfaceType::NativeUnion("RECORD".into())
        );
        assert_eq!(projected.runtime.parameters[0].direction, Direction::In);
        assert_eq!(
            projected.return_shape,
            ReturnShape::Direct {
                typ: SurfaceType::Number,
                conversion: Conversion::Number,
                may_be_unavailable: false,
            }
        );
    }
    let projected = project_one(argument(
        "NestedUnionPointer",
        nested.clone(),
        1,
        RawDirection::In,
    ));
    let native = projected_layout(&projected);
    assert_eq!((native.x64.size, native.x64.alignment), (24, 8));
    assert_eq!(native.x64.fields[1].offset, 8);
    assert_eq!(native.x64.fields[1].count, 2);
    assert!(
        matches!(&native.x64.fields[1].typ,NativeFieldType::Union { layout, .. }
        if layout.size == 8 && layout.fields.iter().all(|f|f.offset == 0))
    );
    for shape in [union, nested] {
        let function = argument("UnsupportedUnionValue", shape, 0, RawDirection::In);
        let (generated, omitted) =
            generate_apis_files(&apis(vec![function]), "@test/runtime/win32");
        assert_eq!(omitted.len(), 1);
        assert!(omitted[0].reason.contains("union"));
        assert!(!generated.js.contains("exports.unsupportedUnionValue"));
    }
}

#[test]
fn packing_forced_alignment_and_declared_tail_padding_are_not_guessed() {
    for (packing, forced, declared, size, alignment, second_offset, by_value) in [
        (RawPacking::Default, None, None, 8, 4, 4, true),
        (RawPacking::Explicit(1), None, None, 5, 1, 1, false),
        (RawPacking::Explicit(2), None, None, 6, 2, 2, false),
        (RawPacking::Default, Some(8), None, 8, 8, 4, false),
        (RawPacking::Default, None, Some(12), 12, 4, 4, true),
    ] {
        let mut shape = layout(
            RawLayoutKind::Sequential,
            vec![
                field("first", scalar(RawScalar::U8), None),
                field("second", scalar(RawScalar::U32), None),
            ],
        );
        shape.variants[0].packing = packing;
        shape.variants[0].forced_alignment = forced;
        shape.variants[0].declared_size = declared;
        let projected = project_one(argument(
            "PackedPointer",
            shape.clone(),
            1,
            RawDirection::In,
        ));
        let native = projected_layout(&projected);
        assert_eq!((native.x64.size, native.x64.alignment), (size, alignment));
        assert_eq!(native.x64.fields[1].offset, second_offset);
        let projection = project_apis(&apis(vec![argument(
            "PackedValue",
            shape,
            0,
            RawDirection::In,
        )]));
        assert_eq!(
            projection.omitted.is_empty(),
            by_value,
            "{packing:?} / {forced:?}"
        );
    }
}

#[test]
fn aggregate_omissions_preserve_the_first_unsupported_field() {
    let mut shape = layout(
        RawLayoutKind::Sequential,
        vec![field(
            "bitfield",
            pointer(scalar(RawScalar::U8), 1, RawConstness::Mutable),
            None,
        )],
    );
    for (bitfield, flexible, expected) in [
        (true, true, "bitfield"),
        (false, true, "flexible_array"),
        (false, false, "pointer_aggregate"),
    ] {
        let field = &mut shape.variants[0].fields[0];
        field.bitfield = bitfield;
        field.flexible_array = flexible;
        let raw = apis(vec![argument(
            "BadLayout",
            shape.clone(),
            1,
            RawDirection::In,
        )]);
        let projection = project_apis(&raw);
        assert_eq!(
            serde_json::to_value(projection.omitted[0].code).unwrap(),
            expected
        );
    }
}

#[test]
fn invalid_layout_facts_fail_before_emitting_a_native_wrapper() {
    let base = layout(
        RawLayoutKind::Sequential,
        vec![field("value", scalar(RawScalar::U64), None)],
    );
    let cases: &[(&str, fn(&mut RawNativeLayoutSet))] = &[
        ("recursive", |l| l.recursive = true),
        ("unknown", |l| l.variants[0].kind = RawLayoutKind::Unknown),
        ("empty", |l| l.variants[0].fields.clear()),
        ("packing", |l| {
            l.variants[0].packing = RawPacking::Explicit(3)
        }),
        ("alignment", |l| l.variants[0].forced_alignment = Some(16)),
        ("alignment", |l| l.variants[0].forced_alignment = Some(3)),
        ("declared", |l| l.variants[0].declared_size = Some(4)),
        ("declared", |l| l.variants[0].declared_size = Some(9)),
        ("zero", |l| l.variants[0].fields[0].fixed_count = Some(0)),
        ("exceeds u32", |l| {
            l.variants[0].fields[0].fixed_count = Some(usize::MAX)
        }),
        ("flexible", |l| {
            l.variants[0].fields[0].flexible_array = true
        }),
        ("ambiguous", |l| l.variants.push(l.variants[0].clone())),
        ("missing", |l| l.variants[0].architectures.arm64 = false),
    ];
    for (reason, mutate) in cases {
        let mut shape = base.clone();
        mutate(&mut shape);
        let (generated, omitted) = generate_apis_files(
            &apis(vec![argument("InvalidLayout", shape, 1, RawDirection::In)]),
            "@test/runtime/win32",
        );
        assert_eq!(omitted.len(), 1, "{reason}");
        assert!(
            omitted[0].reason.contains(reason),
            "{reason}: {:?}",
            omitted[0]
        );
        assert!(!generated.js.contains("exports.invalidLayout"));
    }
}

#[test]
fn scalar_and_guid_pointer_contracts_preserve_constness_width_and_storage_direction() {
    for (kind, expected_abi, expected_surface) in [
        (RawScalar::I16, AbiType::I16, SurfaceType::Number),
        (RawScalar::U64, AbiType::U64, SurfaceType::BigInt),
        (RawScalar::Bool32, AbiType::Bool32, SurfaceType::Boolean),
    ] {
        for direction in [RawDirection::In, RawDirection::Out, RawDirection::InOut] {
            let mut function = synthetic_function("PointerValue");
            let constness = if direction == RawDirection::In {
                RawConstness::Const
            } else {
                RawConstness::Mutable
            };
            function.parameters.push(parameter(
                "value",
                pointer(scalar(kind), 1, constness),
                direction,
            ));
            let native = semantic(&function);
            assert_eq!(native.parameters[0].pointer_depth, 1);
            assert_eq!(
                native.parameters[0].constness,
                if direction == RawDirection::In {
                    Constness::Const
                } else {
                    Constness::Mutable
                }
            );
            let projected = project_one(function);
            if direction == RawDirection::In {
                assert_eq!(projected.parameters[0].typ, expected_surface);
                assert!(matches!(
                    projected.inputs[0],
                    InputExpression::ScalarPointer {
                        parameter_index: 0,
                        nullable: false,
                        ..
                    }
                ));
                assert_eq!(projected.runtime.parameters[0].abi, AbiType::Pointer);
                assert_eq!(projected.runtime.parameters[0].direction, Direction::In);
            } else {
                assert_eq!(projected.runtime.parameters[0].abi, expected_abi);
                assert_eq!(
                    projected.runtime.parameters[0].direction,
                    if direction == RawDirection::Out {
                        Direction::Out
                    } else {
                        Direction::InOut
                    }
                );
                let ReturnShape::Object { outputs, .. } = &projected.return_shape else {
                    panic!("output cell")
                };
                assert_eq!(outputs[0].output_index, 0);
                assert_eq!(outputs[0].typ, expected_surface);
            }
        }
    }
    for direction in [RawDirection::In, RawDirection::Out, RawDirection::InOut] {
        let guid = RawType {
            base: RawBaseType::Named {
                namespace: "System".into(),
                name: "Guid".into(),
                kind: RawNamedKind::Guid,
            },
            pointer_depth: 1,
            constness: RawConstness::Const,
        };
        let mut function = synthetic_function("GuidPointer");
        let mut guid = parameter("guid", guid, direction);
        guid.nullable = true;
        function.parameters.push(guid);
        let projected = project_one(function);
        assert_eq!(
            projected.parameters[0],
            SurfaceParameter {
                name: "guid".into(),
                typ: SurfaceType::Buffer,
                nullable: true,
                minimum_bytes: Some(16),
                alignment: Some(4),
            }
        );
        assert_eq!(projected.runtime.parameters[0].direction, Direction::In);
        assert_eq!(projected.runtime.parameters[0].abi, AbiType::Pointer);
        assert_eq!(
            projected.inputs,
            vec![InputExpression::Surface {
                parameter_index: 0,
                conversion: Conversion::DataPointer
            }]
        );
    }
}

fn namespaced_record(
    namespace: &str,
    name: &str,
    layout: RawNativeLayoutSet,
    depth: u8,
) -> RawType {
    RawType {
        base: RawBaseType::Named {
            namespace: namespace.into(),
            name: name.into(),
            kind: RawNamedKind::NativeStruct {
                layout: Box::new(layout),
            },
        },
        pointer_depth: depth,
        constness: RawConstness::Mutable,
    }
}

#[test]
fn nested_pod_structs_propagate_by_value_compatibility_and_enforce_abi_gates() {
    let leaf = layout(
        RawLayoutKind::Sequential,
        vec![
            field("a", scalar(RawScalar::U8), None),
            field("b", scalar(RawScalar::U32), None),
        ],
    );
    let mid = layout(
        RawLayoutKind::Sequential,
        vec![
            field("inner", record("LEAF", leaf.clone(), 0), None),
            field("tag", scalar(RawScalar::U32), None),
        ],
    );
    let outer = layout(
        RawLayoutKind::Sequential,
        vec![
            field("mid", record("MID", mid.clone(), 0), None),
            field("tail", scalar(RawScalar::U32), None),
        ],
    );

    // 3-level nested POD struct is by-value compatible for both parameters and returns.
    let mut fn_by_val = argument("PassNestedPod", outer.clone(), 0, RawDirection::In);
    fn_by_val.return_type = record("RECORD", outer.clone(), 0);
    let projected = project_one(fn_by_val);
    let native = projected_layout(&projected);
    assert!(native.by_value_compatible);
    assert_eq!((native.x64.size, native.x64.alignment), (16, 4));
    assert!(matches!(
        &native.x64.fields[0].typ,
        NativeFieldType::Struct {
            by_value_compatible: true,
            layout,
            ..
        } if layout.size == 12
            && matches!(
                &layout.fields[0].typ,
                NativeFieldType::Struct {
                    by_value_compatible: true,
                    ..
                }
            )
    ));
    assert!(projected.runtime.return_aggregate.is_some());

    // A nested 3-byte POD struct inside a 4-byte outer struct is valid on Win64.
    let rgb = layout(
        RawLayoutKind::Sequential,
        vec![
            field("r", scalar(RawScalar::U8), None),
            field("g", scalar(RawScalar::U8), None),
            field("b", scalar(RawScalar::U8), None),
        ],
    );
    let rgba = layout(
        RawLayoutKind::Sequential,
        vec![
            field("rgb", record("RGB", rgb.clone(), 0), None),
            field("a", scalar(RawScalar::U8), None),
        ],
    );
    let rgba_projected = project_one(argument("PassRgba", rgba, 0, RawDirection::In));
    assert!(projected_layout(&rgba_projected).by_value_compatible);
    assert_eq!(projected_layout(&rgba_projected).x64.size, 4);

    // Top-level Win64 3/5/6/7-byte aggregates fail closed for by-value passage,
    // including an outer 6-byte struct built from two 3-byte nested POD structs.
    let pair_rgb = layout(
        RawLayoutKind::Sequential,
        vec![
            field("first", record("RGB", rgb.clone(), 0), None),
            field("second", record("RGB", rgb.clone(), 0), None),
        ],
    );
    for (label, shape, expected_size) in [
        ("3B", rgb, 3usize),
        (
            "5B",
            layout(
                RawLayoutKind::Sequential,
                vec![field("bytes", scalar(RawScalar::U8), Some(5))],
            ),
            5,
        ),
        ("6B nested", pair_rgb, 6),
        (
            "7B",
            layout(
                RawLayoutKind::Sequential,
                vec![field("bytes", scalar(RawScalar::U8), Some(7))],
            ),
            7,
        ),
    ] {
        // Still valid behind a pointer.
        let ptr_projected =
            project_one(argument("IrregularPtr", shape.clone(), 1, RawDirection::In));
        assert_eq!(projected_layout(&ptr_projected).x64.size, expected_size);
        assert!(
            !projected_layout(&ptr_projected).by_value_compatible,
            "{label}"
        );
        // Rejected by value.
        let by_val = project_apis(&apis(vec![argument(
            "IrregularVal",
            shape,
            0,
            RawDirection::In,
        )]));
        assert!(by_val.projected.functions.is_empty(), "{label}");
        assert_eq!(by_val.omitted.len(), 1, "{label}");
        assert_eq!(
            serde_json::to_value(by_val.omitted[0].code).unwrap(),
            "by_value_aggregate"
        );
        assert!(
            by_val.omitted[0].reason.contains(&format!(
                "Win64 by-value native aggregate size {expected_size}"
            )),
            "{label}: {:?}",
            by_val.omitted[0]
        );
    }

    // Nested packed or forced-alignment struct propagates by_value_compatible=false to outer.
    let mut packed_inner = leaf.clone();
    packed_inner.variants[0].packing = RawPacking::Explicit(1);
    let outer_packed = layout(
        RawLayoutKind::Sequential,
        vec![
            field("inner", record("PACKED", packed_inner, 0), None),
            field("tail", scalar(RawScalar::U32), None),
        ],
    );
    let packed_ptr = project_one(argument(
        "OuterPackedPtr",
        outer_packed.clone(),
        1,
        RawDirection::In,
    ));
    assert!(!projected_layout(&packed_ptr).by_value_compatible);
    assert!(matches!(
        &projected_layout(&packed_ptr).x64.fields[0].typ,
        NativeFieldType::Struct {
            by_value_compatible: false,
            ..
        }
    ));
    let packed_val = project_apis(&apis(vec![argument(
        "OuterPackedVal",
        outer_packed,
        0,
        RawDirection::In,
    )]));
    assert!(packed_val.projected.functions.is_empty());
    assert_eq!(packed_val.omitted.len(), 1);

    let mut overaligned_inner = leaf;
    overaligned_inner.variants[0].forced_alignment = Some(8);
    let outer_overaligned = layout(
        RawLayoutKind::Sequential,
        vec![
            field("inner", record("ALIGNED", overaligned_inner, 0), None),
            field("tail", scalar(RawScalar::U32), None),
        ],
    );
    let aligned_val = project_apis(&apis(vec![argument(
        "OuterAlignedVal",
        outer_overaligned,
        0,
        RawDirection::In,
    )]));
    assert!(aligned_val.projected.functions.is_empty());
    assert_eq!(aligned_val.omitted.len(), 1);
}

#[test]
fn cross_namespace_same_named_structs_disambiguate_deterministically_and_fail_closed_on_conflict() {
    let alpha_layout = layout(
        RawLayoutKind::Sequential,
        vec![field("a", scalar(RawScalar::U64), None)],
    );
    let beta_layout = layout(
        RawLayoutKind::Sequential,
        vec![
            field("x", scalar(RawScalar::U64), None),
            field("y", scalar(RawScalar::U64), None),
        ],
    );

    let mut use_alpha = synthetic_function("UseAlpha");
    use_alpha.parameters.push(parameter(
        "record",
        namespaced_record("Tests.Alpha", "RECORD", alpha_layout.clone(), 0),
        RawDirection::In,
    ));
    use_alpha.return_type = namespaced_record("Tests.Alpha", "RECORD", alpha_layout.clone(), 0);

    let mut use_beta = synthetic_function("UseBeta");
    use_beta.parameters.push(parameter(
        "record",
        namespaced_record("Tests.Beta", "RECORD", beta_layout.clone(), 1),
        RawDirection::InOut,
    ));
    use_beta.return_type = namespaced_record("Tests.Beta", "RECORD", beta_layout.clone(), 0);

    let (generated, omitted) =
        generate_apis_files(&apis(vec![use_alpha, use_beta]), "@test/runtime/win32");
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(
        generated
            .js
            .contains("const _nativeLayout_Tests_Alpha_RECORD = ")
    );
    assert!(
        generated
            .js
            .contains("const _nativeLayout_Tests_Beta_RECORD = ")
    );
    assert!(
        generated
            .js
            .contains("exports.createTests_Alpha_RECORD = createTests_Alpha_RECORD")
    );
    assert!(
        generated
            .js
            .contains("exports.createTests_Beta_RECORD = createTests_Beta_RECORD")
    );
    assert!(
        generated
            .dts
            .contains("export declare class Tests_Alpha_RECORD")
    );
    assert!(
        generated
            .dts
            .contains("export declare class Tests_Beta_RECORD")
    );
    assert!(generated.dts.contains(
        "export declare function useAlpha(record: Tests_Alpha_RECORD | DynWin32NativeStruct): Tests_Alpha_RECORD"
    ));
    assert!(generated.dts.contains(
        "export declare function useBeta(record: Tests_Beta_RECORD | DynWin32NativeStruct): Tests_Beta_RECORD"
    ));

    run_js(
        &generated,
        r#"
const assert = require('node:assert/strict')
const seen = []
const runtime = {
  DynWin32: {
    createNativeStruct(descriptor) { return { descriptor: JSON.parse(descriptor) } },
    assertNativeStructLayout(value, descriptor) { assert.equal(value.descriptor.name, JSON.parse(descriptor).name) },
    nativeStructValue(value, descriptor) { return { kind: 'val', value, descriptor: JSON.parse(descriptor) } },
    nativeStruct(value, descriptor, nullable) { return { kind: 'ptr', value, descriptor: JSON.parse(descriptor), nullable } },
    toNativeStruct(value, descriptor) { return { returned: value, descriptor: JSON.parse(descriptor) } },
  },
  DynWin32Function: {
    bind(spec) {
      return {
        invoke(args) {
          seen.push({ entry: spec.entryPoint, args })
          return { returnValue: spec.entryPoint, outputs: [] }
        },
      }
    },
  },
}
"#,
        r#"
const a = projected.createTests_Alpha_RECORD()
const b = projected.createTests_Beta_RECORD()
assert.equal(a.nativeStruct.descriptor.name, 'Tests.Alpha.RECORD')
assert.equal(a.nativeStruct.descriptor.x64.size, 8)
assert.equal(b.nativeStruct.descriptor.name, 'Tests.Beta.RECORD')
assert.equal(b.nativeStruct.descriptor.x64.size, 16)

const ra = projected.useAlpha(a)
assert.equal(seen.at(-1).args[0].descriptor.name, 'Tests.Alpha.RECORD')
assert.equal(seen.at(-1).args[0].descriptor.x64.size, 8)
assert.equal(ra.nativeStruct.descriptor.name, 'Tests.Alpha.RECORD')
assert.equal(ra.nativeStruct.descriptor.x64.size, 8)

const rb = projected.useBeta(b)
assert.equal(seen.at(-1).args[0].descriptor.name, 'Tests.Beta.RECORD')
assert.equal(seen.at(-1).args[0].descriptor.x64.size, 16)
assert.equal(rb.nativeStruct.descriptor.name, 'Tests.Beta.RECORD')
assert.equal(rb.nativeStruct.descriptor.x64.size, 16)
"#,
    );

    // Two namespaces whose sanitized qualified symbols still collide must fail closed.
    let mut amb_a = synthetic_function("AmbA");
    amb_a.parameters.push(parameter(
        "record",
        namespaced_record("Tests.A_B", "RECORD", alpha_layout.clone(), 1),
        RawDirection::In,
    ));
    let mut amb_b = synthetic_function("AmbB");
    amb_b.parameters.push(parameter(
        "record",
        namespaced_record("Tests_A.B", "RECORD", beta_layout.clone(), 1),
        RawDirection::In,
    ));
    let projection = project_apis(&apis(vec![amb_a, amb_b]));
    assert!(projection.projected.functions.is_empty());
    assert_eq!(projection.omitted.len(), 2);
    assert!(
        projection
            .omitted
            .iter()
            .all(|o| o.reason.contains("ambiguous across namespaces"))
    );

    // Direct collect_native_layouts must reject two unequal layouts sharing the same (namespace, name).
    let mut fn_one = synthetic_function("SameNameOne");
    fn_one.parameters.push(parameter(
        "record",
        namespaced_record("Tests.Same", "RECORD", alpha_layout, 1),
        RawDirection::In,
    ));
    let mut fn_two = synthetic_function("SameNameTwo");
    fn_two.parameters.push(parameter(
        "record",
        namespaced_record("Tests.Same", "RECORD", beta_layout, 1),
        RawDirection::In,
    ));
    let p1 = project_one(fn_one);
    let p2 = project_one(fn_two);
    let conflicting = ProjectedApis {
        namespace: "Tests".into(),
        class_name: "Apis".into(),
        functions: vec![p1, p2],
        enums: Vec::new(),
        constants: Vec::new(),
        native_layouts: std::collections::BTreeMap::new(),
        pod_structs: std::collections::BTreeMap::new(),
        native_builders: Vec::new(),
        async_functions: Vec::new(),
        enumerations: Vec::new(),
    };
    let err = super::render::collect_native_layouts(&conflicting)
        .err()
        .expect("conflicting identical-key layouts must fail closed");
    assert!(
        err.contains("conflicting native aggregate layouts"),
        "{err}"
    );
}

#[test]
fn post_filter_layout_name_recollision_converges_without_panicking() {
    let layout_8 = layout(
        RawLayoutKind::Sequential,
        vec![field("a", scalar(RawScalar::U64), None)],
    );
    let layout_16 = layout(
        RawLayoutKind::Sequential,
        vec![
            field("a", scalar(RawScalar::U64), None),
            field("b", scalar(RawScalar::U64), None),
        ],
    );
    let layout_24 = layout(
        RawLayoutKind::Sequential,
        vec![
            field("a", scalar(RawScalar::U64), None),
            field("b", scalar(RawScalar::U64), None),
            field("c", scalar(RawScalar::U64), None),
        ],
    );
    let layout_32 = layout(
        RawLayoutKind::Sequential,
        vec![
            field("a", scalar(RawScalar::U64), None),
            field("b", scalar(RawScalar::U64), None),
            field("c", scalar(RawScalar::U64), None),
            field("d", scalar(RawScalar::U64), None),
        ],
    );

    let make_fn = |fn_name: &str, ns: &str, struct_name: &str, shape: RawNativeLayoutSet| {
        let mut f = synthetic_function(fn_name);
        f.parameters.push(parameter(
            "record",
            namespaced_record(ns, struct_name, shape, 1),
            RawDirection::In,
        ));
        f
    };

    // Scenario A: Dropping colliding `A.B_C.Ns_BAR` and `A_B.C.Ns_BAR` leaves
    // `Z.Ns_BAR` as the sole surviving `Ns_BAR`. Collapsing it back to simple
    // name `Ns_BAR` would collide with `Ns.BAR`'s qualified symbol `Ns_BAR`.
    // Fixpoint resolution promotes `Z.Ns_BAR` to `Z_Ns_BAR` and never panics.
    let raw_a = apis(vec![
        make_fn("UseNsBar", "Ns", "BAR", layout_8.clone()),
        make_fn("UseOtherBar", "Other", "BAR", layout_16.clone()),
        make_fn("DropOne", "A.B_C", "Ns_BAR", layout_8.clone()),
        make_fn("DropTwo", "A_B.C", "Ns_BAR", layout_16.clone()),
        make_fn("UseZNsBar", "Z", "Ns_BAR", layout_24.clone()),
    ]);
    let (generated_a, omitted_a) = generate_apis_files(&raw_a, "@test/runtime/win32");
    assert_eq!(omitted_a.len(), 2, "{omitted_a:?}");
    assert!(generated_a.js.contains("const _nativeLayout_Ns_BAR = "));
    assert!(generated_a.js.contains("const _nativeLayout_Other_BAR = "));
    assert!(generated_a.js.contains("const _nativeLayout_Z_Ns_BAR = "));
    assert!(generated_a.dts.contains("export declare class Ns_BAR"));
    assert!(generated_a.dts.contains("export declare class Other_BAR"));
    assert!(generated_a.dts.contains("export declare class Z_Ns_BAR"));
    run_js(
        &generated_a,
        r#"
const assert = require('node:assert/strict')
const runtime = {
  DynWin32: {
    createNativeStruct(descriptor) { return JSON.parse(descriptor) },
  },
  DynWin32Function: { bind() { return { invoke() { return { returnValue: 0, outputs: [] } } } } },
}
"#,
        r#"
assert.equal(projected.createNs_BAR().nativeStruct.name, 'Ns.BAR')
assert.equal(projected.createNs_BAR().nativeStruct.x64.size, 8)
assert.equal(projected.createOther_BAR().nativeStruct.name, 'Other.BAR')
assert.equal(projected.createOther_BAR().nativeStruct.x64.size, 16)
assert.equal(projected.createZ_Ns_BAR().nativeStruct.name, 'Z.Ns_BAR')
assert.equal(projected.createZ_Ns_BAR().nativeStruct.x64.size, 24)
"#,
    );

    // Scenario B: Cascading unresolvable collision — promoting `Z.Ns_BAR` to
    // `Z_Ns_BAR` collides with `Z_Ns.BAR`'s qualified `Z_Ns_BAR`. Both are
    // omitted cleanly in the next fixpoint iteration while `Ns.BAR` and
    // `Other.BAR` still render without panicking.
    let raw_b = apis(vec![
        make_fn("UseNsBar", "Ns", "BAR", layout_8.clone()),
        make_fn("UseOtherBar", "Other", "BAR", layout_16.clone()),
        make_fn("DropOne", "A.B_C", "Ns_BAR", layout_8),
        make_fn("DropTwo", "A_B.C", "Ns_BAR", layout_16),
        make_fn("CollideZ", "Z", "Ns_BAR", layout_24),
        make_fn("CollideZNs", "Z_Ns", "BAR", layout_32),
    ]);
    let (generated_b, omitted_b) = generate_apis_files(&raw_b, "@test/runtime/win32");
    assert_eq!(omitted_b.len(), 4, "{omitted_b:?}");
    assert!(generated_b.js.contains("const _nativeLayout_Ns_BAR = "));
    assert!(generated_b.js.contains("const _nativeLayout_Other_BAR = "));
    assert!(!generated_b.js.contains("Z_Ns_BAR"));
}
