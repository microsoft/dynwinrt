// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{ir::*, test_support::*, *};
use crate::win32_metadata::*;

fn counted(
    name: &str,
    size: RawBufferSize,
    count_direction: RawDirection,
    nullable: bool,
) -> RawFunction {
    let mut function = synthetic_function(name);
    let mut buffer = parameter(
        "data",
        pointer(scalar(RawScalar::U16), 1, RawConstness::Mutable),
        RawDirection::Out,
    );
    buffer.nullable = nullable;
    buffer.buffer = Some(RawBuffer {
        element: scalar(RawScalar::U16),
        size,
    });
    let count_type = if count_direction == RawDirection::In {
        scalar(RawScalar::U32)
    } else {
        pointer(scalar(RawScalar::U32), 1, RawConstness::Mutable)
    };
    function.parameters = vec![buffer, parameter("count", count_type, count_direction)];
    function
}

#[test]
fn byte_and_element_capacity_relations_preserve_inout_output_order_and_nullability() {
    for (size, divisor) in [
        (RawBufferSize::ElementCountParam(1), 2),
        (RawBufferSize::ByteCountParam(1), 1),
    ] {
        for count_direction in [RawDirection::In, RawDirection::InOut] {
            for nullable in [false, true] {
                let function = counted("ReadCapacity", size.clone(), count_direction, nullable);
                let native = semantic(&function);
                let buffer = native.parameters[0].buffer.as_ref().unwrap();
                assert_eq!(buffer.count_parameter, Some(1));
                assert_eq!(buffer.constant_count, None);
                assert_eq!(buffer.count_is_bytes, divisor == 1);
                assert_eq!(buffer.element_size, divisor);
                let projected = project_one(function);
                assert_eq!(
                    projected.parameters,
                    vec![SurfaceParameter {
                        name: "data".into(),
                        typ: SurfaceType::Buffer,
                        nullable,
                        minimum_bytes: None,
                        alignment: Some(2),
                    }]
                );
                assert_eq!(
                    projected.inputs,
                    vec![
                        InputExpression::Surface {
                            parameter_index: 0,
                            conversion: Conversion::DataPointer
                        },
                        InputExpression::BufferLength {
                            parameter_index: 0,
                            divisor,
                            abi: AbiType::U32
                        },
                    ]
                );
                assert_eq!(projected.runtime.parameters[0].abi, AbiType::Pointer);
                assert_eq!(projected.runtime.parameters[0].direction, Direction::In);
                assert_eq!(projected.runtime.parameters[0].nullable, nullable);
                if count_direction == RawDirection::InOut {
                    assert_eq!(projected.runtime.parameters[1].direction, Direction::InOut);
                    assert_eq!(
                        projected.return_shape,
                        ReturnShape::Object {
                            return_may_be_unavailable: false,
                            status: false,
                            return_value: Some((SurfaceType::Number, Conversion::Number)),
                            last_error: false,
                            outputs: vec![ProjectedOutput {
                                name: "count".into(),
                                output_index: 0,
                                typ: SurfaceType::Number,
                                conversion: Conversion::Number,
                                may_be_unavailable: false,
                            }],
                        }
                    );
                } else {
                    assert_eq!(projected.runtime.parameters[1].direction, Direction::In);
                    assert!(matches!(projected.return_shape, ReturnShape::Direct { .. }));
                }
            }
        }
    }
}

#[test]
fn incomplete_conflicting_or_nonintegral_counts_never_emit_a_callable_export() {
    let cases: &[(&str, fn(&mut RawFunction))] = &[
        ("missing count", |f| {
            f.parameters[0].buffer.as_mut().unwrap().size = RawBufferSize::ElementCountParam(9)
        }),
        ("counts itself", |f| {
            f.parameters[0].buffer.as_mut().unwrap().size = RawBufferSize::ElementCountParam(0)
        }),
        ("integer scalar", |f| {
            f.parameters[1].typ = scalar(RawScalar::F32)
        }),
        ("complete size", |f| {
            f.parameters[0].buffer.as_mut().unwrap().size = RawBufferSize::Unknown
        }),
        ("multiple buffers", |f| {
            let mut b = f.parameters[0].clone();
            b.name = "second".into();
            f.parameters.push(b);
        }),
        ("overflows", |f| {
            f.parameters[0].buffer.as_mut().unwrap().size = RawBufferSize::Constant(usize::MAX)
        }),
    ];
    for (reason, mutate) in cases {
        let mut function = counted(
            "InvalidCount",
            RawBufferSize::ElementCountParam(1),
            RawDirection::In,
            true,
        );
        mutate(&mut function);
        let raw = apis(vec![function]);
        let projection = project_apis(&raw);
        assert!(projection.projected.functions.is_empty(), "{reason}");
        assert_eq!(projection.omitted.len(), 1);
        assert_eq!(
            serde_json::to_value(projection.omitted[0].code).unwrap(),
            "buffer_contract"
        );
        assert!(
            projection.omitted[0].reason.contains(reason),
            "{reason}: {:?}",
            projection.omitted
        );
        let (generated, _) = generate_apis_files(&raw, "@test/runtime/win32");
        assert!(!generated.js.contains("exports.invalidCount"));
    }
}

#[test]
fn generated_buffer_counts_use_backing_extent_check_divisibility_and_keep_input_positions() {
    let element = counted(
        "ReadElements",
        RawBufferSize::ElementCountParam(1),
        RawDirection::InOut,
        true,
    );
    let bytes = counted(
        "ReadBytes",
        RawBufferSize::ByteCountParam(1),
        RawDirection::InOut,
        true,
    );
    let mut fixed = synthetic_function("ReadFixed");
    let mut buffer = parameter(
        "data",
        pointer(scalar(RawScalar::U16), 1, RawConstness::Mutable),
        RawDirection::Out,
    );
    buffer.buffer = Some(RawBuffer {
        element: scalar(RawScalar::U16),
        size: RawBufferSize::Constant(3),
    });
    fixed.parameters.push(buffer);
    let (generated, omitted) =
        generate_apis_files(&apis(vec![element, bytes, fixed]), "@test/runtime/win32");
    assert!(omitted.is_empty());
    run_js(
        &generated,
        r#"
const assert=require('node:assert/strict')
const calls=[]
const byteLength=Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype),'byteLength').get
const native={
  byteLength(value) { return Reflect.apply(byteLength,value,[]) },
  alignedDataPointer(value,alignment,nullable) {
    if (value===null && !nullable) throw new TypeError('required pointer')
    return { value,alignment,nullable }
  },
  u32: value => ({scalar:value}),
  toNumber: value => value,
}
const runtime={DynWin32:native,DynWin32Function:{bind(spec) {
  return {invoke(args) {
    calls.push({spec,args})
    let reads=0
    return {returnValue:7,get outputs() { assert.equal(++reads,1); return [11] }}
  }}
}}}
"#,
        r#"
const storage=Buffer.alloc(6)
Object.defineProperty(storage,'byteLength',{get(){throw Error('JS length getter was read')}})
Object.defineProperty(storage,'length',{value:0xffffffff})
let result=projected.readElements(storage)
assert.equal(result.result,7)
assert.equal(result.count,11)
assert.equal(calls.at(-1).args[0].value,storage)
assert.equal(calls.at(-1).args[0].alignment,2)
assert.equal(calls.at(-1).args[1].scalar,3)
projected.readBytes(storage)
assert.equal(calls.at(-1).args[1].scalar,6)
projected.readElements(null)
assert.equal(calls.at(-1).args[0].value,null)
assert.equal(calls.at(-1).args[1].scalar,0)
const before=calls.length
assert.throws(()=>projected.readElements(Buffer.alloc(5)),/divisible/)
assert.throws(()=>projected.readFixed(Buffer.alloc(5)),/at least 6 bytes/)
assert.throws(()=>projected.readFixed(null),/required/)
assert.equal(calls.length,before)
projected.readFixed(Buffer.alloc(6))
assert.equal(calls.at(-1).args.length,1)
"#,
    );
}

#[test]
fn native_return_conventions_last_error_and_outputs_are_typed_independently() {
    for (kind, status, capture, success, return_shape) in [
        (
            RawScalar::U32,
            RawStatusSemantics::None,
            false,
            SuccessRule::Always,
            ReturnShape::Direct {
                typ: SurfaceType::Number,
                conversion: Conversion::Number,
                may_be_unavailable: false,
            },
        ),
        (
            RawScalar::U32,
            RawStatusSemantics::ZeroIsSuccess,
            false,
            SuccessRule::ReturnZero,
            ReturnShape::Object {
                status: true,
                return_may_be_unavailable: false,
                return_value: None,
                outputs: vec![],
                last_error: false,
            },
        ),
        (
            RawScalar::I32,
            RawStatusSemantics::SignedNonNegativeIsSuccess,
            false,
            SuccessRule::SignedNonNegative,
            ReturnShape::Object {
                status: true,
                return_may_be_unavailable: false,
                return_value: None,
                outputs: vec![],
                last_error: false,
            },
        ),
        (
            RawScalar::Bool32,
            RawStatusSemantics::None,
            true,
            SuccessRule::ReturnNonZero,
            ReturnShape::Object {
                status: false,
                return_may_be_unavailable: false,
                return_value: Some((SurfaceType::Boolean, Conversion::Boolean)),
                outputs: vec![],
                last_error: true,
            },
        ),
    ] {
        let mut function = synthetic_function("NativeReturn");
        function.return_type = scalar(kind);
        function.return_status = status;
        function.supports_last_error = capture;
        let projected = project_one(function);
        assert_eq!(projected.runtime.success_rule, success);
        assert_eq!(projected.runtime.capture_last_error, capture);
        assert_eq!(projected.runtime.return_cleanup, Cleanup::None);
        assert_eq!(projected.return_shape, return_shape);
    }
}

#[test]
fn allocator_owned_pointer_returns_use_exact_cleanup_and_nonnull_success() {
    for (native_cleanup, cleanup) in [
        ("LocalFree", Cleanup::LocalFree),
        ("GlobalFree", Cleanup::GlobalFree),
        ("CoTaskMemFree", Cleanup::CoTaskMemFree),
        ("CredFree", Cleanup::CredFree),
        ("closesocket", Cleanup::CloseSocket),
        ("FindClose", Cleanup::FindClose),
        ("DestroyWindow", Cleanup::DestroyWindow),
        ("DestroyIcon", Cleanup::DestroyIcon),
        ("DestroyMenu", Cleanup::DestroyMenu),
        ("DeleteObject", Cleanup::DeleteObject),
        ("DeleteDC", Cleanup::DeleteDC),
        ("CertCloseStore", Cleanup::CertCloseStore),
        ("UnmapViewOfFile", Cleanup::UnmapViewOfFile),
        ("NetApiBufferFree", Cleanup::NetApiBufferFree),
    ] {
        let mut function = synthetic_function("AllocateData");
        function.return_type = RawType {
            base: RawBaseType::Void,
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        function.return_free_with = Some(native_cleanup.into());
        let projected = project_one(function);
        assert_eq!(projected.runtime.return_abi, Some(AbiType::Pointer));
        assert_eq!(projected.runtime.return_cleanup, cleanup);
        assert_eq!(projected.runtime.success_rule, SuccessRule::ReturnNonNull);
        assert_eq!(
            projected.return_shape,
            ReturnShape::Direct {
                typ: SurfaceType::Resource(None),
                conversion: Conversion::Resource,
                may_be_unavailable: true,
            }
        );
    }
    for cleanup in ["UnknownFree", "LocalFreeExtra", "CoTaskMemFreeCallback"] {
        let mut function = synthetic_function("UnknownAllocator");
        function.return_type = RawType {
            base: RawBaseType::Void,
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        function.return_free_with = Some(cleanup.into());
        let (generated, omitted) =
            generate_apis_files(&apis(vec![function]), "@test/runtime/win32");
        assert!(omitted[0].reason.contains("unsupported native cleanup"));
        assert!(!generated.js.contains("exports.unknownAllocator"));
    }
}

#[test]
fn mixed_out_inout_and_input_slots_keep_native_and_projected_result_order() {
    let mut function = synthetic_function("MixedSlots");
    function.return_type = scalar(RawScalar::Bool32);
    function.supports_last_error = true;
    function.parameters = vec![
        parameter(
            "first",
            pointer(scalar(RawScalar::I16), 1, RawConstness::Mutable),
            RawDirection::Out,
        ),
        parameter("input", scalar(RawScalar::U32), RawDirection::In),
        parameter(
            "cursor",
            pointer(scalar(RawScalar::U64), 1, RawConstness::Mutable),
            RawDirection::InOut,
        ),
        parameter(
            "enabled",
            pointer(scalar(RawScalar::Bool32), 1, RawConstness::Mutable),
            RawDirection::Out,
        ),
    ];
    let projected = project_one(function.clone());
    assert_eq!(
        projected
            .runtime
            .parameters
            .iter()
            .map(|p| p.direction)
            .collect::<Vec<_>>(),
        [
            Direction::Out,
            Direction::In,
            Direction::InOut,
            Direction::Out
        ]
    );
    assert_eq!(
        projected
            .runtime
            .parameters
            .iter()
            .map(|p| p.abi)
            .collect::<Vec<_>>(),
        [AbiType::I16, AbiType::U32, AbiType::U64, AbiType::Bool32]
    );
    assert_eq!(
        projected.inputs,
        vec![
            InputExpression::Surface {
                parameter_index: 0,
                conversion: Conversion::U32
            },
            InputExpression::Surface {
                parameter_index: 1,
                conversion: Conversion::U64
            },
        ]
    );
    assert_eq!(
        projected.return_shape,
        ReturnShape::Object {
            return_may_be_unavailable: false,
            status: false,
            return_value: Some((SurfaceType::Boolean, Conversion::Boolean)),
            last_error: true,
            outputs: vec![
                ProjectedOutput {
                    name: "first".into(),
                    output_index: 0,
                    typ: SurfaceType::Number,
                    conversion: Conversion::Number,
                    may_be_unavailable: false,
                },
                ProjectedOutput {
                    name: "cursor".into(),
                    output_index: 1,
                    typ: SurfaceType::BigInt,
                    conversion: Conversion::BigInt,
                    may_be_unavailable: false,
                },
                ProjectedOutput {
                    name: "enabled".into(),
                    output_index: 2,
                    typ: SurfaceType::Boolean,
                    conversion: Conversion::Boolean,
                    may_be_unavailable: false,
                },
            ],
        }
    );
    let (generated, _) = generate_apis_files(&apis(vec![function]), "@test/runtime/win32");
    run_js(
        &generated,
        r#"
const assert=require('node:assert/strict')
const calls=[]
let result=1
const runtime={DynWin32:{
  u32:value=>({kind:'u32',value}),u64:value=>({kind:'u64',value}),
  toNumber:Number,toBigint:BigInt,toBoolean:Boolean
},DynWin32Function:{bind(spec) {return {invoke(args) {
  calls.push({spec,args})
  let reads=0
  return {returnValue:result,lastError:123,get outputs(){assert.equal(++reads,1);return [-7,99n,1]}}
}}}}}
"#,
        r#"
for (const returned of [1,0]) {
  result=returned
  const actual=projected.mixedSlots(4,5n)
  assert.deepEqual(Object.keys(actual),['result','first','cursor','enabled','lastError'])
  assert.equal(actual.result,!!returned)
  assert.equal(actual.first,-7)
  assert.equal(actual.cursor,99n)
  assert.equal(actual.enabled,true)
  assert.equal(actual.lastError,123)
  assert.equal(calls.at(-1).args[0].value,4)
  assert.equal(calls.at(-1).args[1].value,5n)
}
"#,
    );
}

fn native_string(encoding: RawStringEncoding) -> RawType {
    RawType {
        base: RawBaseType::Named {
            namespace: "Tests.Strings".into(),
            name: "Text".into(),
            kind: RawNamedKind::StringPointer { encoding },
        },
        pointer_depth: 0,
        constness: RawConstness::Const,
    }
}

#[test]
fn string_encodings_multistrings_and_reserved_values_keep_separate_contracts() {
    let mut functions = Vec::new();
    for (name, encoding, projected_encoding, single, multiple) in [
        (
            "WideText",
            RawStringEncoding::Utf16,
            StringEncoding::Wide,
            Conversion::WideString,
            Conversion::WideMultiString,
        ),
        (
            "AnsiText",
            RawStringEncoding::Ansi,
            StringEncoding::Ansi,
            Conversion::AnsiString,
            Conversion::AnsiMultiString,
        ),
    ] {
        let mut function = synthetic_function(name);
        let mut one = parameter("text", native_string(encoding), RawDirection::In);
        one.nullable = true;
        let mut many = one.clone();
        many.name = "list".into();
        many.null_null_terminated = true;
        function.parameters = vec![one, many];
        let native = semantic(&function);
        assert_eq!(native.parameters[0].constness, Constness::Const);
        assert!(native.parameters[1].null_null_terminated);
        let projected = project_one(function.clone());
        assert_eq!(
            projected.parameters[0].typ,
            SurfaceType::String(projected_encoding)
        );
        assert_eq!(
            projected.parameters[1].typ,
            SurfaceType::MultiString(projected_encoding)
        );
        assert_eq!(
            projected.inputs,
            vec![
                InputExpression::Surface {
                    parameter_index: 0,
                    conversion: single
                },
                InputExpression::Surface {
                    parameter_index: 1,
                    conversion: multiple
                },
            ]
        );
        functions.push(function);
    }
    let mut reserved = synthetic_function("ReservedSlots");
    let mut flag = parameter("reservedBool", scalar(RawScalar::Bool32), RawDirection::In);
    flag.reserved = true;
    let mut pointer_slot = parameter(
        "reservedAddress",
        RawType {
            base: RawBaseType::Named {
                namespace: "Tests".into(),
                name: "Callback".into(),
                kind: RawNamedKind::FunctionPointer,
            },
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        },
        RawDirection::In,
    );
    pointer_slot.reserved = true;
    let mut real = parameter("reservedDouble", scalar(RawScalar::F64), RawDirection::In);
    real.reserved = true;
    reserved.parameters = vec![
        flag,
        parameter("value", scalar(RawScalar::U32), RawDirection::In),
        pointer_slot,
        real,
    ];
    let projected = project_one(reserved.clone());
    assert_eq!(projected.parameters.len(), 1);
    assert_eq!(projected.parameters[0].name, "value");
    assert_eq!(
        projected.inputs,
        vec![
            InputExpression::Zero(AbiType::Bool32),
            InputExpression::Surface {
                parameter_index: 0,
                conversion: Conversion::U32
            },
            InputExpression::NullPointer,
            InputExpression::Zero(AbiType::F64),
        ]
    );
    functions.push(reserved);
    let (generated, omitted) = generate_apis_files(&apis(functions), "@test/runtime/win32");
    assert!(omitted.is_empty());
    run_js(
        &generated,
        r#"
const assert=require('node:assert/strict')
const calls=[]
const wrap=kind=>(value,nullable)=>({kind,value,nullable})
const runtime={DynWin32:{
  wideString:wrap('wide'),ansiString:wrap('ansi'),wideMultiString:wrap('wide-list'),ansiMultiString:wrap('ansi-list'),
  bool32:wrap('bool32'),u32:wrap('u32'),f64:wrap('f64'),nullPointer:()=>null,toNumber:Number
},DynWin32Function:{bind(spec){return {invoke(args){calls.push({spec,args});return {returnValue:0,outputs:[]}}}}}}
"#,
        r#"
for (const [name,kind] of [['wideText','wide'],['ansiText','ansi']]) {
  projected[name](null,['one','two'])
  const args=calls.at(-1).args
  assert.equal(args[0].kind,kind)
  assert.equal(args[0].value,null)
  assert.equal(args[0].nullable,true)
  assert.equal(args[1].kind,kind+'-list')
  assert.deepEqual(args[1].value,['one','two'])
}
projected.reservedSlots(9)
const args=calls.at(-1).args
assert.equal(args.length,4)
assert.equal(args[0].value,false)
assert.equal(args[1].value,9)
assert.equal(args[2],null)
assert.equal(args[3].value,0)
"#,
    );
}

#[test]
fn unsupported_strings_callbacks_com_outputs_and_architectures_fail_before_render() {
    let mut invalid = synthetic_function("Unsupported");
    let string = parameter(
        "text",
        native_string(RawStringEncoding::Utf16),
        RawDirection::Out,
    );
    let callback = parameter(
        "callback",
        RawType {
            base: RawBaseType::Named {
                namespace: "Tests".into(),
                name: "Callback".into(),
                kind: RawNamedKind::FunctionPointer,
            },
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        },
        RawDirection::In,
    );
    let com = parameter(
        "object",
        RawType {
            base: RawBaseType::Named {
                namespace: "Tests".into(),
                name: "IObject".into(),
                kind: RawNamedKind::ComInterface {
                    iid: "00000000-0000-0000-c000-000000000046".into(),
                },
            },
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        },
        RawDirection::Out,
    );
    for (parameter, reason, code) in [
        (string, "size relationship", "unbounded_writable_pointer"),
        (callback, "callback", "callback"),
        (com, "COM interface", "com_interface_param"),
    ] {
        invalid.parameters = vec![parameter];
        let (generated, omitted) =
            generate_apis_files(&apis(vec![invalid.clone()]), "@test/runtime/win32");
        assert_eq!(omitted.len(), 1);
        assert_eq!(serde_json::to_value(omitted[0].code).unwrap(), code);
        assert!(
            omitted[0]
                .reason
                .to_ascii_lowercase()
                .contains(&reason.to_ascii_lowercase()),
            "{omitted:?}"
        );
        assert!(!generated.js.contains("exports.unsupported"));
    }
    for convention in [RawCallingConvention::Unsupported] {
        invalid.parameters.clear();
        invalid.calling_convention = convention;
        assert!(
            validate_function(&invalid)
                .unwrap_err()
                .contains("calling convention")
        );
    }
    invalid.calling_convention = RawCallingConvention::System;
    invalid.architectures.arm64 = false;
    assert!(validate_function(&invalid).unwrap_err().contains("ARM64"));
}

#[test]
fn omission_code_tracks_the_first_rejection_not_diagnostic_text() {
    let mut f = synthetic_function("Test");
    f.parameters.push(parameter(
        "cleanup callback",
        RawType {
            base: RawBaseType::Void,
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        },
        RawDirection::Out,
    ));
    f.dll = "bad/path.dll".into();
    f.architectures.x64 = false;
    f.variadic = true;
    let check = |function: &RawFunction, expected: &str| {
        let raw = apis(vec![function.clone()]);
        let js = project_apis(&raw);
        let py = project_apis_py(&raw);
        verify_host_parity(&js, &py).unwrap();
        assert_eq!(js.omitted.len(), 1);
        assert_eq!(
            serde_json::to_value(&js.omitted[0]).unwrap()["code"],
            expected
        );
    };
    check(&f, "variadic");
    f.variadic = false;
    check(&f, "architecture_policy");
    f.architectures.x64 = true;
    check(&f, "module_policy");
    f.dll = "kernel32.dll".into();
    check(&f, "void_pointer");
    f.parameters[0].typ = scalar(RawScalar::U32);
    f.parameters[0].null_null_terminated = true;
    check(&f, "double_nul_string");
    f.parameters[0].null_null_terminated = false;
    f.parameters[0].typ = pointer(
        native_string(RawStringEncoding::Utf16),
        1,
        RawConstness::Mutable,
    );
    check(&f, "missing_string_out_ownership");
    f.return_type = native_string(RawStringEncoding::Utf16);
    check(&f, "pointer_return");
}

#[test]
fn pointer_sized_buffer_counts_lower_to_bigint_and_preserve_nullable_void_buffers() {
    let mut usize_in = synthetic_function("WriteSized");
    let mut buf = parameter(
        "data",
        pointer(
            RawType {
                base: RawBaseType::Void,
                pointer_depth: 0,
                constness: RawConstness::Const,
            },
            1,
            RawConstness::Const,
        ),
        RawDirection::In,
    );
    buf.nullable = true;
    buf.buffer = Some(RawBuffer {
        element: RawType {
            base: RawBaseType::Void,
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        },
        size: RawBufferSize::ByteCountParam(1),
    });
    usize_in.parameters = vec![
        buf,
        parameter("cbData", scalar(RawScalar::NativeUsize), RawDirection::In),
    ];

    let mut isize_inout = synthetic_function("ReadSignedCount");
    let mut elem_buf = parameter(
        "items",
        pointer(scalar(RawScalar::U32), 1, RawConstness::Mutable),
        RawDirection::Out,
    );
    elem_buf.nullable = true;
    elem_buf.buffer = Some(RawBuffer {
        element: scalar(RawScalar::U32),
        size: RawBufferSize::ElementCountParam(1),
    });
    isize_inout.parameters = vec![
        elem_buf,
        parameter(
            "count",
            pointer(scalar(RawScalar::NativeIsize), 1, RawConstness::Mutable),
            RawDirection::InOut,
        ),
    ];

    let (generated, omitted) =
        generate_apis_files(&apis(vec![usize_in, isize_inout]), "@test/runtime/win32");
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(
        generated
            .js
            .contains("DynWin32.u64(BigInt(_bufferCount(data, 1)))")
    );
    assert!(
        generated
            .js
            .contains("DynWin32.i64(BigInt(_bufferCount(items, 4)))")
    );
    assert!(
        generated.dts.contains(
            "export declare function writeSized(data: Buffer | Uint8Array | null): number"
        )
    );
    assert!(generated.dts.contains(
        "export declare function readSignedCount(items: Buffer | Uint8Array | null): { readonly result: number; readonly count: bigint }"
    ));

    run_js(
        &generated,
        r#"
const assert = require('node:assert/strict')
const calls = []
const byteLength = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), 'byteLength').get
const runtime = {
  DynWin32: {
    byteLength(value) { return Reflect.apply(byteLength, value, []) },
    alignedDataPointer(value, alignment, nullable) { return { value, alignment, nullable } },
    u64(value) {
      assert.equal(typeof value, 'bigint', 'DynWin32.u64 requires bigint')
      return { u64: value }
    },
    i64(value) {
      assert.equal(typeof value, 'bigint', 'DynWin32.i64 requires bigint')
      return { i64: value }
    },
    toNumber: Number,
    toBigint: BigInt,
  },
  DynWin32Function: {
    bind(spec) {
      return {
        invoke(args) {
          calls.push({ spec, args })
          return { returnValue: 1, outputs: [12n] }
        },
        invokeU32(args) {
          calls.push({ spec, args, direct: true })
          return 1
        },
        invokeI32: () => 0,
        invokeBool32: () => false,
        invokeVoid: () => {},
      }
    },
  },
}
"#,
        r#"
assert.equal(projected.writeSized(Buffer.alloc(24)), 1)
assert.equal(calls.at(-1).args[1].u64, 24n)
assert.equal(projected.writeSized(null), 1)
assert.equal(calls.at(-1).args[0].value, null)
assert.equal(calls.at(-1).args[1].u64, 0n)

const res = projected.readSignedCount(Buffer.alloc(16))
assert.equal(res.result, 1)
assert.equal(res.count, 12n)
assert.equal(calls.at(-1).args[1].i64, 4n)
assert.throws(() => projected.readSignedCount(Buffer.alloc(6)), /divisible/)
"#,
    );
}

#[test]
fn handle_and_enum_buffer_elements_preserve_abi_and_reject_writable_handle_arrays() {
    let handle_type = |cleanup: Option<&str>| RawType {
        base: RawBaseType::Named {
            namespace: "Windows.Win32.Foundation".into(),
            name: "HANDLE".into(),
            kind: RawNamedKind::Handle {
                cleanup: cleanup.map(str::to_owned),
            },
        },
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    };
    let enum_type = |name: &str, underlying: RawScalar| RawType {
        base: RawBaseType::Named {
            namespace: "Tests.Enums".into(),
            name: name.into(),
            kind: RawNamedKind::Enum {
                underlying,
                members: vec![RawEnumMember {
                    name: "FIRST".into(),
                    value: 1,
                }],
                is_flags: false,
            },
        },
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    };

    // Borrowed In HANDLE[] array succeeds with element size 8 and alignment 8.
    let mut wait_handles = synthetic_function("WaitHandles");
    let mut handles_param = parameter(
        "lpHandles",
        pointer(handle_type(Some("CloseHandle")), 1, RawConstness::Const),
        RawDirection::In,
    );
    handles_param.buffer = Some(RawBuffer {
        element: handle_type(Some("CloseHandle")),
        size: RawBufferSize::ElementCountParam(0),
    });
    wait_handles.parameters = vec![
        parameter("nCount", scalar(RawScalar::U32), RawDirection::In),
        handles_param,
    ];
    let projected = project_one(wait_handles);
    assert_eq!(projected.parameters[0].alignment, Some(8));
    assert_eq!(
        projected.inputs[0],
        InputExpression::BufferLength {
            parameter_index: 0,
            divisor: 8,
            abi: AbiType::U32,
        }
    );

    // Enum[] arrays (both In and Out, across I8/U16/I32/U32) compute exact element width and alignment.
    for (name, underlying, expected_size) in [
        ("E8", RawScalar::I8, 1usize),
        ("E16", RawScalar::U16, 2),
        ("E32", RawScalar::I32, 4),
        ("EU32", RawScalar::U32, 4),
    ] {
        for direction in [RawDirection::In, RawDirection::Out] {
            let et = enum_type(name, underlying);
            let mut fn_enum = synthetic_function("UseEnumArray");
            let mut ep = parameter(
                "values",
                pointer(et.clone(), 1, RawConstness::Mutable),
                direction,
            );
            ep.buffer = Some(RawBuffer {
                element: et,
                size: RawBufferSize::ElementCountParam(1),
            });
            fn_enum.parameters = vec![
                ep,
                parameter("count", scalar(RawScalar::U32), RawDirection::In),
            ];
            let projected = project_one(fn_enum);
            assert_eq!(projected.parameters[0].alignment, Some(expected_size));
            assert_eq!(
                projected.inputs[1],
                InputExpression::BufferLength {
                    parameter_index: 0,
                    divisor: expected_size,
                    abi: AbiType::U32,
                }
            );
        }
    }

    // Fail-closed negative cases: writable Handle[] outputs (Out/InOut, with or without RAIIFree,
    // element-counted or byte-counted), 64-bit Enum[], and pointer-to-handle elements.
    for (label, direction, cleanup, size) in [
        (
            "owned out element-counted",
            RawDirection::Out,
            Some("CloseHandle"),
            RawBufferSize::ElementCountParam(1),
        ),
        (
            "owned inout element-counted",
            RawDirection::InOut,
            Some("CloseHandle"),
            RawBufferSize::ElementCountParam(1),
        ),
        (
            "owned out byte-counted",
            RawDirection::Out,
            Some("CloseHandle"),
            RawBufferSize::ByteCountParam(1),
        ),
        (
            "unowned out handle array",
            RawDirection::Out,
            None,
            RawBufferSize::ElementCountParam(1),
        ),
    ] {
        let ht = handle_type(cleanup);
        let mut bad = synthetic_function("WritableHandleArray");
        let mut p = parameter(
            "outHandles",
            pointer(ht.clone(), 1, RawConstness::Mutable),
            direction,
        );
        p.buffer = Some(RawBuffer { element: ht, size });
        bad.parameters = vec![
            p,
            parameter("count", scalar(RawScalar::U32), RawDirection::In),
        ];
        let result = project_apis(&apis(vec![bad]));
        assert!(result.projected.functions.is_empty(), "{label}");
        assert!(
            result.omitted[0].reason.contains("writable handle array"),
            "{label}: {:?}",
            result.omitted[0]
        );
    }

    let wide_enum = enum_type("E64", RawScalar::I64);
    let mut bad_enum = synthetic_function("WideEnumArray");
    let mut ep = parameter(
        "values",
        pointer(wide_enum.clone(), 1, RawConstness::Const),
        RawDirection::In,
    );
    ep.buffer = Some(RawBuffer {
        element: wide_enum,
        size: RawBufferSize::ElementCountParam(1),
    });
    bad_enum.parameters = vec![
        ep,
        parameter("count", scalar(RawScalar::U32), RawDirection::In),
    ];
    assert!(
        project_apis(&apis(vec![bad_enum]))
            .projected
            .functions
            .is_empty()
    );

    let mut bad_ptr_handle = synthetic_function("HandlePtrArray");
    let mut pp = parameter(
        "handles",
        pointer(handle_type(Some("CloseHandle")), 2, RawConstness::Const),
        RawDirection::In,
    );
    pp.buffer = Some(RawBuffer {
        element: pointer(handle_type(Some("CloseHandle")), 1, RawConstness::Const),
        size: RawBufferSize::ElementCountParam(1),
    });
    bad_ptr_handle.parameters = vec![
        pp,
        parameter("count", scalar(RawScalar::U32), RawDirection::In),
    ];
    assert!(
        project_apis(&apis(vec![bad_ptr_handle]))
            .projected
            .functions
            .is_empty()
    );
}

#[test]
fn apis_constants_preserve_scalar_bigint_string_and_branded_handle_types_without_collisions() {
    let mut raw = apis(vec![synthetic_function("GetMaxPath")]);
    raw.constants = vec![
        RawConstant {
            name: "MAX_PATH".into(),
            value: RawConstantValue::U32(260),
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "PI_F64".into(),
            value: RawConstantValue::F64Bits(3.5_f64.to_bits()),
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "BIG_SIGNED".into(),
            value: RawConstantValue::I64(-9_000_000_000_000),
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "BIG_UNSIGNED".into(),
            value: RawConstantValue::U64(18_000_000_000_000_000_000),
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "GREETING".into(),
            value: RawConstantValue::String("hello \"win32\"".into()),
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "HKEY_LOCAL_MACHINE".into(),
            value: RawConstantValue::Handle {
                namespace: "Windows.Win32.System.Registry".into(),
                name: "HKEY".into(),
                value: RawHandleConstant::Signed(-2_147_483_646),
            },
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "HWND_TOP".into(),
            value: RawConstantValue::Handle {
                namespace: "Windows.Win32.Foundation".into(),
                name: "HWND".into(),
                value: RawHandleConstant::Unsigned(0),
            },
            architectures: RawArchitectures::all(),
        },
        // Collisions with function, Apis, JS reserved word, and global must be skipped fail-closed.
        RawConstant {
            name: "getMaxPath".into(),
            value: RawConstantValue::U32(999),
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "Apis".into(),
            value: RawConstantValue::U32(1),
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "default".into(),
            value: RawConstantValue::U32(1),
            architectures: RawArchitectures::all(),
        },
        RawConstant {
            name: "Buffer".into(),
            value: RawConstantValue::U32(1),
            architectures: RawArchitectures::all(),
        },
        // x86-only constant must be skipped.
        RawConstant {
            name: "X86_ONLY".into(),
            value: RawConstantValue::U32(32),
            architectures: RawArchitectures {
                x86: true,
                x64: false,
                arm64: false,
            },
        },
    ];

    let (generated, omitted) = generate_apis_files(&raw, "@test/runtime/win32");
    assert!(omitted.is_empty(), "{omitted:?}");

    assert!(generated.js.contains("exports.MAX_PATH = 260\n"));
    assert!(
        generated
            .js
            .contains("exports.BIG_SIGNED = -9000000000000n\n")
    );
    assert!(
        generated
            .js
            .contains("exports.BIG_UNSIGNED = 18000000000000000000n\n")
    );
    assert!(
        generated
            .js
            .contains("exports.HKEY_LOCAL_MACHINE = -2147483646n\n")
    );
    assert!(generated.js.contains("exports.HWND_TOP = 0n\n"));
    assert!(
        generated
            .js
            .contains(r#"exports.GREETING = "hello \"win32\"""#)
    );
    assert!(!generated.js.contains("exports.getMaxPath = 999"));
    assert!(!generated.js.contains("exports.default ="));
    assert!(!generated.js.contains("exports.Buffer ="));
    assert!(!generated.js.contains("X86_ONLY"));

    assert!(
        generated
            .dts
            .contains("export type HKEY = DynWin32Handle<'HKEY'>")
    );
    assert!(
        generated
            .dts
            .contains("export type HWND = DynWin32Handle<'HWND'>")
    );
    assert!(generated.dts.contains("export declare const MAX_PATH: 260"));
    assert!(
        generated
            .dts
            .contains("export declare const PI_F64: number")
    );
    assert!(
        generated
            .dts
            .contains("export declare const BIG_SIGNED: -9000000000000n")
    );
    assert!(
        generated
            .dts
            .contains("export declare const BIG_UNSIGNED: 18000000000000000000n")
    );
    assert!(
        generated
            .dts
            .contains("export declare const GREETING: string")
    );
    assert!(
        generated
            .dts
            .contains("export declare const HKEY_LOCAL_MACHINE: HKEY")
    );
    assert!(
        generated
            .dts
            .contains("export declare const HWND_TOP: HWND")
    );
}

#[test]
fn pod_struct_wrapper_emits_size_alignment_live_nested_view_and_utf16_text_accessors() {
    let point_type = RawType {
        base: RawBaseType::Named {
            namespace: "Tests.Geom".into(),
            name: "POINT".into(),
            kind: RawNamedKind::NativeStruct {
                layout: Box::new(RawNativeLayoutSet {
                    recursive: false,
                    evidence: None,
                    variants: vec![RawNativeLayout {
                        architectures: RawArchitectures::all(),
                        kind: RawLayoutKind::Sequential,
                        packing: RawPacking::Default,
                        declared_size: None,
                        forced_alignment: None,
                        fields: vec![
                            RawNativeField {
                                name: "x".into(),
                                typ: scalar(RawScalar::I32),
                                fixed_count: None,
                                bitfield: false,
                                flexible_array: false,
                            },
                            RawNativeField {
                                name: "y".into(),
                                typ: scalar(RawScalar::I32),
                                fixed_count: None,
                                bitfield: false,
                                flexible_array: false,
                            },
                        ],
                    }],
                }),
            },
        },
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    };
    let outer_type = RawType {
        base: RawBaseType::Named {
            namespace: "Tests.Geom".into(),
            name: "LABELLED_POINT".into(),
            kind: RawNamedKind::NativeStruct {
                layout: Box::new(RawNativeLayoutSet {
                    recursive: false,
                    evidence: None,
                    variants: vec![RawNativeLayout {
                        architectures: RawArchitectures::all(),
                        kind: RawLayoutKind::Sequential,
                        packing: RawPacking::Default,
                        declared_size: None,
                        forced_alignment: None,
                        fields: vec![
                            RawNativeField {
                                name: "origin".into(),
                                typ: point_type,
                                fixed_count: None,
                                bitfield: false,
                                flexible_array: false,
                            },
                            RawNativeField {
                                name: "cLabel".into(),
                                typ: scalar(RawScalar::Char16),
                                fixed_count: Some(16),
                                bitfield: false,
                                flexible_array: false,
                            },
                        ],
                    }],
                }),
            },
        },
        pointer_depth: 1,
        constness: RawConstness::Mutable,
    };

    let mut function = synthetic_function("ReadLabelled");
    function.parameters = vec![parameter("item", outer_type, RawDirection::InOut)];
    let (generated, omitted) = generate_apis_files(&apis(vec![function]), "@test/runtime/win32");
    assert!(omitted.is_empty(), "{omitted:?}");

    // Transitive nested POINT is emitted as its own POD class alongside LABELLED_POINT.
    assert!(generated.js.contains("class POINT {"));
    assert!(generated.js.contains("class LABELLED_POINT {"));
    assert!(generated.js.contains("exports.POINT_SIZE = 8"));
    assert!(generated.js.contains("exports.LABELLED_POINT_SIZE = 40"));
    assert!(
        generated
            .js
            .contains("POINT._fromNative(DynWin32.getNativeStructNestedView(")
    );
    assert!(
        generated
            .js
            .contains("get cLabelText() { return DynWin32.readNativeStructUtf16Field(")
    );
    assert!(
        generated
            .js
            .contains("set cLabelText(value) { DynWin32.writeNativeStructUtf16Field(")
    );
    assert!(
        generated
            .js
            .contains("DynWin32.assertNativeStructLayout(native, _nativeLayout_POINT)")
    );

    assert!(
        generated
            .dts
            .contains("private readonly __dynWin32NativeStructLayout: 'Tests.Geom.POINT'")
    );
    assert!(
        generated
            .dts
            .contains("private readonly __dynWin32NativeStructLayout: 'Tests.Geom.LABELLED_POINT'")
    );
    assert!(generated.dts.contains("origin: POINT"));
    assert!(generated.dts.contains("cLabelText: string"));
    assert!(generated.dts.contains("static readonly byteSize: 40"));
    assert!(generated.dts.contains("static readonly alignment: 4"));
}

#[test]
fn apis_constant_named_like_internal_native_layout_local_produces_valid_loadable_js() {
    let point_type = RawType {
        base: RawBaseType::Named {
            namespace: "Tests.Geom".into(),
            name: "POINT".into(),
            kind: RawNamedKind::NativeStruct {
                layout: Box::new(RawNativeLayoutSet {
                    recursive: false,
                    evidence: None,
                    variants: vec![RawNativeLayout {
                        architectures: RawArchitectures::all(),
                        kind: RawLayoutKind::Sequential,
                        packing: RawPacking::Default,
                        declared_size: None,
                        forced_alignment: None,
                        fields: vec![
                            RawNativeField {
                                name: "x".into(),
                                typ: scalar(RawScalar::I32),
                                fixed_count: None,
                                bitfield: false,
                                flexible_array: false,
                            },
                            RawNativeField {
                                name: "y".into(),
                                typ: scalar(RawScalar::I32),
                                fixed_count: None,
                                bitfield: false,
                                flexible_array: false,
                            },
                        ],
                    }],
                }),
            },
        },
        pointer_depth: 1,
        constness: RawConstness::Const,
    };
    let mut function = synthetic_function("UsePoint");
    function.parameters = vec![parameter("pt", point_type, RawDirection::In)];
    let mut raw = apis(vec![function]);
    raw.constants = vec![RawConstant {
        name: "_nativeLayout_POINT".into(),
        value: RawConstantValue::U32(77),
        architectures: RawArchitectures::all(),
    }];

    let (generated, omitted) = generate_apis_files(&raw, "@test/runtime/win32");
    assert!(omitted.is_empty(), "{omitted:?}");
    assert!(generated.js.contains("const _nativeLayout_POINT = '"));
    assert!(generated.js.contains("exports._nativeLayout_POINT = 77\n"));
    assert!(!generated.js.contains("const _nativeLayout_POINT = 77"));

    run_js(
        &generated,
        r#"
const assert = require('node:assert/strict')
const runtime = {
  DynWin32: {
    createNativeStruct(descriptor) { return { descriptor: JSON.parse(descriptor) } },
    assertNativeStructLayout() {},
  },
  DynWin32Function: { bind() { return { invoke() { return { returnValue: 0, outputs: [] } } } } },
}
"#,
        r#"
assert.equal(projected._nativeLayout_POINT, 77)
assert.equal(projected.Apis._nativeLayout_POINT, 77)
const pt = new projected.POINT()
assert.equal(pt.nativeStruct.descriptor.name, 'Tests.Geom.POINT')
"#,
    );
}
