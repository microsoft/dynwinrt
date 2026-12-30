// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python method signatures, argument wrapping, and return conversion.

use crate::meta::{CollectionInputRole, InterfaceMeta, MethodMeta, ParamDirection};
use crate::types::{TypeIdentity, TypeIdentityKind, TypeMeta};

use super::naming::{PythonProjectionContext, PythonSupportSymbol, PythonSymbol};
use crate::codegen::winrt::python::collections::{CollectionKind, is_mapping_input, type_kind};
use crate::codegen::winrt::python::native_types::{FoundationType, foundation_type};
use crate::codegen::winrt::shared::imports::{get_in_params, ireference_inner_type};

pub(crate) fn py_runtime_symbol(
    context: &PythonProjectionContext,
    identity: &TypeIdentity,
    symbol_name: &str,
) -> String {
    format!(
        "_dynwinrt_symbol('{}', '{}')",
        context.implementation_module(identity),
        symbol_name
    )
}

pub(crate) fn py_runtime_type_symbol(
    context: &PythonProjectionContext,
    typ: &TypeMeta,
    symbol_name: &str,
) -> String {
    py_runtime_symbol(context, &context.identity_for_type(typ), symbol_name)
}

pub(crate) fn py_runtime_named_symbol(
    context: &PythonProjectionContext,
    kind: TypeIdentityKind,
    namespace: &str,
    type_name: &str,
    symbol_name: &str,
) -> String {
    py_runtime_symbol(
        context,
        &TypeIdentity::named(kind, namespace, type_name),
        symbol_name,
    )
}

fn py_enum_instance_guard(name: &str) -> String {
    format!("isinstance({name}, __import__('enum').Enum)")
}

fn py_exact_int_guard(name: &str) -> String {
    format!(
        "isinstance({name}, int) and not isinstance({name}, bool) and not {}",
        py_enum_instance_guard(name)
    )
}

fn py_real_number_guard(name: &str) -> String {
    format!(
        "isinstance({name}, (int, float)) and not isinstance({name}, bool) and not {}",
        py_enum_instance_guard(name)
    )
}

pub(crate) fn py_integer_bounds(typ: &TypeMeta) -> Option<(i128, i128)> {
    match typ {
        TypeMeta::I8 => Some((i8::MIN as i128, i8::MAX as i128)),
        TypeMeta::U8 => Some((u8::MIN as i128, u8::MAX as i128)),
        TypeMeta::I16 => Some((i16::MIN as i128, i16::MAX as i128)),
        TypeMeta::U16 => Some((u16::MIN as i128, u16::MAX as i128)),
        TypeMeta::I32 => Some((i32::MIN as i128, i32::MAX as i128)),
        TypeMeta::U32 => Some((u32::MIN as i128, u32::MAX as i128)),
        TypeMeta::I64 => Some((i64::MIN as i128, i64::MAX as i128)),
        TypeMeta::U64 => Some((u64::MIN as i128, u64::MAX as i128)),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LegacyPreservationPredicate {
    /// The candidate accepts builtin ints over a wider range. Exact ints must
    /// fit the old converter; subclasses stay on the old path without probing
    /// potentially visible conversion methods.
    IntBaseRange {
        index: usize,
        minimum: i128,
        maximum: i128,
    },
    /// The candidate accepts builtin ints and floats. Only exact builtin
    /// values are preflighted; subclasses conservatively stay on the old path.
    RealToIntRange {
        index: usize,
        minimum: i128,
        maximum: i128,
    },
    /// The old enum converter calls `int()`. Parse only exact builtin strings
    /// or numeric values; subclasses conservatively stay on the old path.
    ExactIntConversionRangeOrSubclass {
        index: usize,
        exact_types: &'static str,
        minimum: i128,
        maximum: i128,
    },
    BuiltinSubclass {
        index: usize,
        exact_types: &'static str,
    },
    Char16OrStringSubclass {
        index: usize,
    },
    CanCast {
        index: usize,
        iid: String,
    },
    DynWinRTValue {
        index: usize,
    },
    CallableOrDynWinRTValue {
        index: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LegacyGuardOverlap {
    Disjoint,
    Preserve(Vec<LegacyPreservationPredicate>),
    /// The overlap cannot be checked without invoking user conversion code or
    /// consuming an input. The planner must retain the old ABI grouping.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LegacyConversionDomain {
    Bool,
    Integer { minimum: i128, maximum: i128 },
    Real,
    EnumInteger { minimum: i128, maximum: i128 },
    Char16,
    String,
    Guid,
    DateTime,
    TimeSpan,
    Struct(TypeIdentity),
    QueryInterface(String),
    DynWinRTValue,
    Delegate,
    Collection,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CandidateGuardDomain {
    Bool,
    Integer { minimum: i128, maximum: i128 },
    Real,
    KnownEnum { minimum: i128, maximum: i128 },
    Char16,
    String,
    Guid,
    DateTime,
    TimeSpan,
    Struct(TypeIdentity),
    QueryInterface(String),
    DynWinRTValue,
    Object,
    Delegate,
    Collection,
    Unknown,
}

fn enum_bounds(typ: &TypeMeta) -> Option<(i128, i128)> {
    let TypeMeta::Enum { underlying, .. } = typ else {
        return None;
    };
    py_integer_bounds(underlying)
}

fn hresult(typ: &TypeMeta) -> bool {
    matches!(typ, TypeMeta::Struct { name, .. } if name == "HResult")
}

fn legacy_conversion_domain(
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> LegacyConversionDomain {
    if ireference_inner_type(typ).is_some() {
        return LegacyConversionDomain::Unknown;
    }
    if type_kind(typ).is_some() {
        return LegacyConversionDomain::Collection;
    }
    if let Some((minimum, maximum)) = py_integer_bounds(typ) {
        return LegacyConversionDomain::Integer { minimum, maximum };
    }
    if hresult(typ) {
        return LegacyConversionDomain::Integer {
            minimum: i32::MIN as i128,
            maximum: i32::MAX as i128,
        };
    }
    match typ {
        TypeMeta::Bool => LegacyConversionDomain::Bool,
        TypeMeta::F32 | TypeMeta::F64 => LegacyConversionDomain::Real,
        TypeMeta::Enum { .. } => enum_bounds(typ)
            .map_or(LegacyConversionDomain::Unknown, |(minimum, maximum)| {
                LegacyConversionDomain::EnumInteger { minimum, maximum }
            }),
        TypeMeta::Char16 => LegacyConversionDomain::Char16,
        TypeMeta::String => LegacyConversionDomain::String,
        TypeMeta::Guid => LegacyConversionDomain::Guid,
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => {
            LegacyConversionDomain::DateTime
        }
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => {
            LegacyConversionDomain::TimeSpan
        }
        TypeMeta::Struct { .. } => LegacyConversionDomain::Struct(typ.type_identity()),
        typ @ TypeMeta::RuntimeClass { .. } => py_runtime_class_iid_const(typ)
            .map(|(iid, _)| LegacyConversionDomain::QueryInterface(iid))
            .unwrap_or(LegacyConversionDomain::Unknown),
        typ @ TypeMeta::Interface { .. } => py_interface_iid_const(typ)
            .map(|(iid, _)| LegacyConversionDomain::QueryInterface(iid))
            .unwrap_or(LegacyConversionDomain::Unknown),
        TypeMeta::Delegate { .. } if context.is_delegate_type(typ) => {
            LegacyConversionDomain::Delegate
        }
        TypeMeta::Object | TypeMeta::Delegate { .. } | TypeMeta::Parameterized { .. } => {
            LegacyConversionDomain::DynWinRTValue
        }
        _ => LegacyConversionDomain::Unknown,
    }
}

fn candidate_guard_domain(
    typ: &TypeMeta,
    permissive: bool,
    context: &PythonProjectionContext,
) -> CandidateGuardDomain {
    if ireference_inner_type(typ).is_some() {
        return CandidateGuardDomain::Unknown;
    }
    if type_kind(typ).is_some() {
        return CandidateGuardDomain::Collection;
    }
    if context.is_delegate_type(typ) {
        return CandidateGuardDomain::Delegate;
    }
    if let Some((minimum, maximum)) = py_integer_bounds(typ) {
        return CandidateGuardDomain::Integer { minimum, maximum };
    }
    if hresult(typ) {
        return CandidateGuardDomain::Integer {
            minimum: i32::MIN as i128,
            maximum: i32::MAX as i128,
        };
    }
    match typ {
        TypeMeta::Bool => CandidateGuardDomain::Bool,
        TypeMeta::F32 | TypeMeta::F64 => CandidateGuardDomain::Real,
        TypeMeta::Enum { .. } if context.is_known_type(typ) => enum_bounds(typ)
            .map_or(CandidateGuardDomain::Unknown, |(minimum, maximum)| {
                CandidateGuardDomain::KnownEnum { minimum, maximum }
            }),
        TypeMeta::Enum { .. } => CandidateGuardDomain::Integer {
            minimum: i128::MIN,
            maximum: i128::MAX,
        },
        TypeMeta::Char16 => CandidateGuardDomain::Char16,
        TypeMeta::String => CandidateGuardDomain::String,
        TypeMeta::Guid => CandidateGuardDomain::Guid,
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => {
            CandidateGuardDomain::DateTime
        }
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => {
            CandidateGuardDomain::TimeSpan
        }
        TypeMeta::Struct { .. } => CandidateGuardDomain::Struct(typ.type_identity()),
        typ @ TypeMeta::RuntimeClass { .. } => py_runtime_class_iid_const(typ)
            .map(|(iid, _)| CandidateGuardDomain::QueryInterface(iid))
            .unwrap_or(CandidateGuardDomain::DynWinRTValue),
        typ @ TypeMeta::Interface { .. } if permissive => py_interface_iid_const(typ)
            .map(|(iid, _)| CandidateGuardDomain::QueryInterface(iid))
            .unwrap_or(CandidateGuardDomain::DynWinRTValue),
        TypeMeta::Interface { .. } => CandidateGuardDomain::DynWinRTValue,
        TypeMeta::Object => CandidateGuardDomain::Object,
        TypeMeta::Delegate { .. } | TypeMeta::Parameterized { .. } => {
            CandidateGuardDomain::DynWinRTValue
        }
        _ => CandidateGuardDomain::Unknown,
    }
}

fn overlap_parameter(
    legacy: &LegacyConversionDomain,
    candidate: &CandidateGuardDomain,
    index: usize,
) -> LegacyGuardOverlap {
    use CandidateGuardDomain as Guard;
    use LegacyConversionDomain as Legacy;
    use LegacyGuardOverlap::{Disjoint, Preserve, Unknown};
    use LegacyPreservationPredicate as Predicate;

    match (legacy, candidate) {
        (Legacy::Bool, Guard::Bool) => Preserve(Vec::new()),
        (Legacy::Bool, Guard::Integer { .. } | Guard::Real | Guard::KnownEnum { .. }) => Disjoint,
        (Legacy::Integer { .. }, Guard::Bool) => Preserve(Vec::new()),
        (
            Legacy::Integer { minimum, maximum },
            Guard::Integer {
                minimum: candidate_minimum,
                maximum: candidate_maximum,
            },
        ) if candidate_minimum >= minimum && candidate_maximum <= maximum => Preserve(Vec::new()),
        (Legacy::Integer { minimum, maximum }, Guard::Integer { .. }) => {
            Preserve(vec![Predicate::IntBaseRange {
                index,
                minimum: *minimum,
                maximum: *maximum,
            }])
        }
        (Legacy::Integer { minimum, maximum }, Guard::Real) => {
            Preserve(vec![Predicate::RealToIntRange {
                index,
                minimum: *minimum,
                maximum: *maximum,
            }])
        }
        (
            Legacy::Integer { minimum, maximum },
            Guard::KnownEnum {
                minimum: candidate_minimum,
                maximum: candidate_maximum,
            },
        ) if candidate_minimum >= minimum && candidate_maximum <= maximum => Preserve(Vec::new()),
        (Legacy::Integer { minimum, maximum }, Guard::KnownEnum { .. }) => {
            Preserve(vec![Predicate::IntBaseRange {
                index,
                minimum: *minimum,
                maximum: *maximum,
            }])
        }
        (Legacy::Integer { .. }, Guard::Char16 | Guard::String) => {
            Preserve(vec![Predicate::BuiltinSubclass {
                index,
                exact_types: "(str,)",
            }])
        }
        (Legacy::Integer { .. }, Guard::Guid) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(UUID,)",
        }]),
        (Legacy::Integer { .. }, Guard::DateTime) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(datetime,)",
        }]),
        (Legacy::Integer { .. }, Guard::TimeSpan) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(timedelta,)",
        }]),
        (Legacy::Integer { .. }, Guard::Struct(_)) => Unknown,
        (Legacy::Real, Guard::Bool | Guard::Integer { .. } | Guard::KnownEnum { .. }) => {
            Preserve(Vec::new())
        }
        (Legacy::Real, Guard::Real) => Unknown,
        (Legacy::Real, Guard::Char16 | Guard::String) => {
            Preserve(vec![Predicate::BuiltinSubclass {
                index,
                exact_types: "(str,)",
            }])
        }
        (Legacy::Real, Guard::Guid) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(UUID,)",
        }]),
        (Legacy::Real, Guard::DateTime) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(datetime,)",
        }]),
        (Legacy::Real, Guard::TimeSpan) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(timedelta,)",
        }]),
        (Legacy::Real, Guard::Struct(_)) => Unknown,
        (Legacy::EnumInteger { minimum, maximum }, Guard::Bool) => {
            if *minimum <= 0 && *maximum >= 1 {
                Preserve(Vec::new())
            } else {
                Preserve(vec![Predicate::IntBaseRange {
                    index,
                    minimum: *minimum,
                    maximum: *maximum,
                }])
            }
        }
        (
            Legacy::EnumInteger { minimum, maximum },
            Guard::Integer {
                minimum: candidate_minimum,
                maximum: candidate_maximum,
            },
        ) if candidate_minimum >= minimum && candidate_maximum <= maximum => Preserve(Vec::new()),
        (Legacy::EnumInteger { minimum, maximum }, Guard::Integer { .. }) => {
            Preserve(vec![Predicate::IntBaseRange {
                index,
                minimum: *minimum,
                maximum: *maximum,
            }])
        }
        (Legacy::EnumInteger { minimum, maximum }, Guard::Real) => {
            Preserve(vec![Predicate::ExactIntConversionRangeOrSubclass {
                index,
                exact_types: "(int, float)",
                minimum: *minimum,
                maximum: *maximum,
            }])
        }
        (Legacy::EnumInteger { minimum, maximum }, Guard::String | Guard::Char16) => {
            Preserve(vec![Predicate::ExactIntConversionRangeOrSubclass {
                index,
                exact_types: "(str,)",
                minimum: *minimum,
                maximum: *maximum,
            }])
        }
        (
            Legacy::EnumInteger { minimum, maximum },
            Guard::KnownEnum {
                minimum: candidate_minimum,
                maximum: candidate_maximum,
            },
        ) if candidate_minimum >= minimum && candidate_maximum <= maximum => Preserve(Vec::new()),
        (Legacy::EnumInteger { minimum, maximum }, Guard::KnownEnum { .. }) => {
            Preserve(vec![Predicate::IntBaseRange {
                index,
                minimum: *minimum,
                maximum: *maximum,
            }])
        }
        (Legacy::EnumInteger { .. }, Guard::Guid) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(UUID,)",
        }]),
        (Legacy::EnumInteger { .. }, Guard::DateTime) => {
            Preserve(vec![Predicate::BuiltinSubclass {
                index,
                exact_types: "(datetime,)",
            }])
        }
        (Legacy::EnumInteger { .. }, Guard::TimeSpan) => {
            Preserve(vec![Predicate::BuiltinSubclass {
                index,
                exact_types: "(timedelta,)",
            }])
        }
        (Legacy::EnumInteger { .. }, Guard::Struct(_)) => Unknown,
        (Legacy::Char16, Guard::Char16) => Preserve(Vec::new()),
        (Legacy::Char16, Guard::String) => {
            Preserve(vec![Predicate::Char16OrStringSubclass { index }])
        }
        (
            Legacy::Char16,
            Guard::Bool
            | Guard::Integer { .. }
            | Guard::Real
            | Guard::KnownEnum { .. }
            | Guard::Guid
            | Guard::DateTime
            | Guard::TimeSpan,
        ) => Disjoint,
        (Legacy::Char16, Guard::Struct(_)) => Unknown,
        (Legacy::String, Guard::String | Guard::Char16) => Preserve(Vec::new()),
        (
            Legacy::String,
            Guard::Bool
            | Guard::Integer { .. }
            | Guard::Real
            | Guard::KnownEnum { .. }
            | Guard::Guid
            | Guard::DateTime
            | Guard::TimeSpan,
        ) => Disjoint,
        (Legacy::String, Guard::Struct(_)) => Unknown,
        (Legacy::Guid, Guard::Guid) => Preserve(Vec::new()),
        (Legacy::DateTime, Guard::DateTime) => Preserve(Vec::new()),
        (Legacy::TimeSpan, Guard::TimeSpan) => Preserve(Vec::new()),
        (Legacy::Struct(left), Guard::Struct(right)) if left == right => Preserve(Vec::new()),
        (Legacy::Struct(_), Guard::Bool) => Disjoint,
        (Legacy::Struct(_), Guard::Integer { .. }) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(int,)",
        }]),
        (Legacy::Struct(_), Guard::Real) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(int, float)",
        }]),
        (Legacy::Struct(_), Guard::Char16 | Guard::String) => {
            Preserve(vec![Predicate::BuiltinSubclass {
                index,
                exact_types: "(str,)",
            }])
        }
        (Legacy::Struct(_), Guard::Guid) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(UUID,)",
        }]),
        (Legacy::Struct(_), Guard::DateTime) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(datetime,)",
        }]),
        (Legacy::Struct(_), Guard::TimeSpan) => Preserve(vec![Predicate::BuiltinSubclass {
            index,
            exact_types: "(timedelta,)",
        }]),
        (Legacy::Struct(_), _) | (_, Guard::Struct(_)) => Unknown,
        (
            Legacy::Guid | Legacy::DateTime | Legacy::TimeSpan,
            Guard::Bool
            | Guard::Integer { .. }
            | Guard::Real
            | Guard::KnownEnum { .. }
            | Guard::Char16
            | Guard::String
            | Guard::Guid
            | Guard::DateTime
            | Guard::TimeSpan,
        ) => Disjoint,
        (Legacy::QueryInterface(left), Guard::QueryInterface(right)) if left == right => {
            Preserve(Vec::new())
        }
        (
            Legacy::QueryInterface(iid),
            Guard::QueryInterface(_)
            | Guard::DynWinRTValue
            | Guard::Object
            | Guard::KnownEnum { .. },
        ) => Preserve(vec![Predicate::CanCast {
            index,
            iid: iid.clone(),
        }]),
        (Legacy::QueryInterface(_), Guard::Bool) => Disjoint,
        (Legacy::QueryInterface(_), _) => Unknown,
        (
            Legacy::DynWinRTValue,
            Guard::DynWinRTValue | Guard::Object | Guard::QueryInterface(_),
        ) => Preserve(vec![Predicate::DynWinRTValue { index }]),
        (Legacy::DynWinRTValue, Guard::Bool) => Disjoint,
        (Legacy::DynWinRTValue, _) => Unknown,
        (Legacy::Delegate, Guard::Delegate) => Preserve(Vec::new()),
        (Legacy::Delegate, Guard::DynWinRTValue | Guard::Object | Guard::QueryInterface(_)) => {
            Preserve(vec![Predicate::CallableOrDynWinRTValue { index }])
        }
        (Legacy::Delegate | Legacy::Collection, Guard::Bool) => Disjoint,
        (Legacy::Delegate, _) => Unknown,
        (
            Legacy::Bool
            | Legacy::Integer { .. }
            | Legacy::Real
            | Legacy::EnumInteger { .. }
            | Legacy::Char16
            | Legacy::String
            | Legacy::Guid
            | Legacy::DateTime
            | Legacy::TimeSpan,
            Guard::QueryInterface(_) | Guard::DynWinRTValue | Guard::Delegate | Guard::Collection,
        ) => Unknown,
        (
            Legacy::Collection,
            Guard::Integer { .. }
            | Guard::Real
            | Guard::KnownEnum { .. }
            | Guard::Char16
            | Guard::String
            | Guard::Guid
            | Guard::DateTime
            | Guard::TimeSpan,
        ) => Unknown,
        _ => Unknown,
    }
}

pub(crate) fn legacy_guard_overlap(
    legacy: &MethodMeta,
    candidate: &MethodMeta,
    permissive: bool,
    context: &PythonProjectionContext,
) -> LegacyGuardOverlap {
    let legacy_params = get_in_params(legacy);
    let candidate_params = get_in_params(candidate);
    if legacy_params.len() != candidate_params.len() {
        return LegacyGuardOverlap::Disjoint;
    }
    let mut predicates = Vec::new();
    for (index, (legacy, candidate)) in legacy_params.iter().zip(candidate_params).enumerate() {
        if legacy.typ == candidate.typ {
            continue;
        }
        match overlap_parameter(
            &legacy_conversion_domain(&legacy.typ, context),
            &candidate_guard_domain(&candidate.typ, permissive, context),
            index,
        ) {
            LegacyGuardOverlap::Disjoint => return LegacyGuardOverlap::Disjoint,
            LegacyGuardOverlap::Unknown => return LegacyGuardOverlap::Unknown,
            LegacyGuardOverlap::Preserve(mut parameter) => predicates.append(&mut parameter),
        }
    }
    LegacyGuardOverlap::Preserve(predicates)
}

/// Return a stable overload-dispatch sort key for a projected Python argument type.
///
/// Python overload dispatch is branch-ordered, so same-arity branches need a
/// canonical specificity order that does not depend on WinMD declaration order.
/// We prefer exact bool/char/string shapes first, then narrower integer ranges
/// (signed before unsigned when widths overlap), and finally float fallbacks.
/// Enums sort after numeric branches because numeric guards reject `Enum`
/// instances, so plain ints still prefer numeric overloads while generated
/// `IntEnum`/`IntFlag` values reach their exact enum branch.
/// `IReference<T>` sorts just after `T` so concrete values prefer the
/// non-nullable overload while `None` still resolves to the nullable branch.
pub(crate) fn py_dispatch_type_sort_key(typ: &TypeMeta) -> (u8, u16, u8, u8, String) {
    if let Some(inner) = ireference_inner_type(typ) {
        let (category, width, detail, _, label) = py_dispatch_type_sort_key(inner);
        let label = if label.is_empty() {
            "IReference".to_string()
        } else {
            format!("IReference<{label}>")
        };
        return (category, width, detail, 1, label);
    }

    match typ {
        TypeMeta::Bool => (0, 0, 0, 0, String::new()),
        TypeMeta::Char16 => (1, 0, 0, 0, String::new()),
        TypeMeta::String => (2, 0, 0, 0, String::new()),
        TypeMeta::I8 => (3, 8, 0, 0, String::new()),
        TypeMeta::U8 => (3, 8, 1, 0, String::new()),
        TypeMeta::I16 => (3, 16, 0, 0, String::new()),
        TypeMeta::U16 => (3, 16, 1, 0, String::new()),
        TypeMeta::I32 => (3, 32, 0, 0, String::new()),
        TypeMeta::U32 => (3, 32, 1, 0, String::new()),
        TypeMeta::I64 => (3, 64, 0, 0, String::new()),
        TypeMeta::U64 => (3, 64, 1, 0, String::new()),
        // Python's native float is a C double, so prefer F64 when both float
        // widths would otherwise accept the same runtime value.
        TypeMeta::F64 => (4, 0, 0, 0, String::new()),
        TypeMeta::F32 => (4, 1, 0, 0, String::new()),
        TypeMeta::Enum { name, .. } => (5, 0, 0, 0, name.clone()),
        TypeMeta::Guid => (6, 0, 0, 0, "Guid".to_string()),
        TypeMeta::Array(_) => (7, 0, 0, 0, format!("{typ:?}")),
        TypeMeta::Object => (9, 0, 0, 0, "Object".to_string()),
        _ => (8, 0, 0, 0, format!("{typ:?}")),
    }
}

// ======================================================================
// Python type expression
// ======================================================================

fn py_argument_iid_const_name(namespace: &str, name: &str) -> String {
    let qualified = format!("{}_{}", namespace, name)
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("IID_ARG_{}", qualified)
}

pub(crate) fn py_runtime_class_iid_const(typ: &TypeMeta) -> Option<(String, String)> {
    let TypeMeta::RuntimeClass {
        namespace,
        name,
        default_interface,
    } = typ
    else {
        return None;
    };
    let TypeMeta::Interface { iid, .. } = default_interface.as_deref()? else {
        return None;
    };
    if iid.is_empty() {
        return None;
    }
    Some((py_argument_iid_const_name(namespace, name), iid.clone()))
}

/// Module-level IID constant used to QueryInterface-check an interface-typed argument.
pub(crate) fn py_interface_iid_const(typ: &TypeMeta) -> Option<(String, String)> {
    let TypeMeta::Interface {
        namespace,
        name,
        iid,
    } = typ
    else {
        return None;
    };
    if iid.is_empty() {
        return None;
    }
    Some((py_argument_iid_const_name(namespace, name), iid.clone()))
}

/// Collect the module-level IID constants needed by an input parameter: runtime-class
/// casts (including collection elements) and interface-parameter dispatch guards.
pub(crate) fn py_collect_argument_iid_consts(typ: &TypeMeta, output: &mut Vec<(String, String)>) {
    if let Some(value) = py_interface_iid_const(typ) {
        output.push(value);
    }
    py_collect_runtime_class_iid_consts(typ, output);
}

pub(crate) fn py_collect_runtime_class_iid_consts(
    typ: &TypeMeta,
    output: &mut Vec<(String, String)>,
) {
    if let Some(value) = py_runtime_class_iid_const(typ) {
        output.push(value);
    }
    match typ {
        TypeMeta::Parameterized { args, .. } => {
            for argument in args {
                py_collect_runtime_class_iid_consts(argument, output);
            }
        }
        TypeMeta::Array(inner)
        | TypeMeta::AsyncActionWithProgress(inner)
        | TypeMeta::AsyncOperation(inner) => {
            py_collect_runtime_class_iid_consts(inner, output);
        }
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            py_collect_runtime_class_iid_consts(result, output);
            py_collect_runtime_class_iid_consts(progress, output);
        }
        _ => {}
    }
}

fn py_runtime_class_wrap(
    name: &str,
    _typ: &TypeMeta,
    _context: &PythonProjectionContext,
) -> String {
    format!("getattr({}, '_obj', {})", name, name)
}

/// Whether wrapping an input of `typ` may allocate temporary boxed `Object`
/// handles that must be released in a call-scoped `try ... finally` block.
pub(crate) fn type_needs_object_temps(typ: &TypeMeta) -> bool {
    if let Some(inner) = ireference_inner_type(typ) {
        return type_needs_object_temps(inner);
    }
    match typ {
        TypeMeta::Object => true,
        TypeMeta::Array(inner) => type_needs_object_temps(inner),
        TypeMeta::Parameterized { args, .. } if type_kind(typ).is_some() => {
            args.iter().any(type_needs_object_temps)
        }
        _ => false,
    }
}

pub(crate) fn py_interface_iid_expr(iface: &InterfaceMeta) -> Option<String> {
    if let Some(ref piid) = iface.generic_piid {
        let args = iface
            .generic_args
            .iter()
            .map(py_dynwinrt_type)
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "DynWinRTType.parameterized(WinGUID.parse('{}'), [{}]).iid()",
            piid, args
        ))
    } else if !iface.iid.is_empty() {
        Some(format!("WinGUID.parse('{}')", iface.iid))
    } else {
        None
    }
}

/// Map a TypeMeta to a `DynWinRTType.*()` Python expression.
pub(crate) fn py_dynwinrt_type(typ: &TypeMeta) -> String {
    match typ {
        TypeMeta::Bool => "DynWinRTType.bool_type()".to_string(),
        TypeMeta::I8 => "DynWinRTType.i8_type()".to_string(),
        TypeMeta::I16 => "DynWinRTType.i16_type()".to_string(),
        TypeMeta::Char16 => "DynWinRTType.char16()".to_string(),
        TypeMeta::I32 => "DynWinRTType.i32_type()".to_string(),
        TypeMeta::U8 => "DynWinRTType.u8_type()".to_string(),
        TypeMeta::U16 => "DynWinRTType.u16_type()".to_string(),
        TypeMeta::U32 => "DynWinRTType.u32_type()".to_string(),
        TypeMeta::I64 => "DynWinRTType.i64_type()".to_string(),
        TypeMeta::U64 => "DynWinRTType.u64_type()".to_string(),
        TypeMeta::F32 => "DynWinRTType.f32_type()".to_string(),
        TypeMeta::F64 => "DynWinRTType.f64_type()".to_string(),
        TypeMeta::String => "DynWinRTType.hstring()".to_string(),
        TypeMeta::Guid => "DynWinRTType.guid_type()".to_string(),
        TypeMeta::Object => "DynWinRTType.object()".to_string(),
        TypeMeta::Interface { iid, .. } if !iid.is_empty() => {
            format!("DynWinRTType.interface(WinGUID.parse('{}'))", iid)
        }
        TypeMeta::Interface { .. } => "DynWinRTType.object()".to_string(),
        TypeMeta::RuntimeClass {
            namespace,
            name,
            default_interface,
        } => {
            let full_name = format!("{}.{}", namespace, name);
            match default_interface.as_deref() {
                Some(default) => format!(
                    "DynWinRTType.runtime_class('{}', {})",
                    full_name,
                    py_dynwinrt_type(default)
                ),
                None => "DynWinRTType.object()".to_string(),
            }
        }

        TypeMeta::Delegate { iid, .. } if !iid.is_empty() => {
            format!("DynWinRTType.delegate(WinGUID.parse('{iid}'))")
        }
        TypeMeta::Delegate { .. } => "DynWinRTType.object()".to_string(),
        TypeMeta::AsyncOperation(inner) => {
            format!(
                "DynWinRTType.i_async_operation({})",
                py_dynwinrt_type(inner)
            )
        }
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            format!(
                "DynWinRTType.i_async_operation_with_progress({}, {})",
                py_dynwinrt_type(result),
                py_dynwinrt_type(progress)
            )
        }
        TypeMeta::AsyncAction => "DynWinRTType.i_async_action()".to_string(),
        TypeMeta::AsyncActionWithProgress(progress) => {
            format!(
                "DynWinRTType.i_async_action_with_progress({})",
                py_dynwinrt_type(progress)
            )
        }
        TypeMeta::Struct { name, .. } if name == "HResult" => "DynWinRTType.hresult()".to_string(),
        TypeMeta::Struct {
            namespace,
            name,
            fields,
        } => {
            let full_name = format!("{}.{}", namespace, name);
            let field_types: Vec<String> =
                fields.iter().map(|f| py_dynwinrt_type(&f.typ)).collect();
            format!(
                "DynWinRTType.struct_type('{}', [{}])",
                full_name,
                field_types.join(", ")
            )
        }
        TypeMeta::Array(inner) => {
            format!("DynWinRTType.array_type({})", py_dynwinrt_type(inner))
        }
        TypeMeta::Enum {
            namespace,
            name,
            members,
            underlying,
            ..
        } => {
            let full_name = format!("{}.{}", namespace, name);
            let backing = match underlying.as_ref() {
                TypeMeta::I32 => "",
                TypeMeta::U32 => ", DynWinRTType.u32_type()",
                _ => panic!("WinRT enum backing type must be I32 or U32"),
            };
            if members.is_empty() && backing.is_empty() {
                format!("DynWinRTType.enum_type('{}')", full_name)
            } else {
                let names: Vec<String> = members.iter().map(|m| format!("'{}'", m.name)).collect();
                let values: Vec<String> = members
                    .iter()
                    .map(|m| m.numeric_value(underlying).to_string())
                    .collect();
                format!(
                    "DynWinRTType.enum_type('{}', [{}], [{}]{})",
                    full_name,
                    names.join(", "),
                    values.join(", "),
                    backing
                )
            }
        }
        TypeMeta::Parameterized { piid, args, .. } => {
            if piid.is_empty() {
                "DynWinRTType.object()".to_string()
            } else {
                let arg_types: Vec<String> = args.iter().map(|a| py_dynwinrt_type(a)).collect();
                format!(
                    "DynWinRTType.parameterized(WinGUID.parse('{}'), [{}])",
                    piid,
                    arg_types.join(", ")
                )
            }
        }
    }
}

/// Build a `DynWinRTMethodSig().add_in(...)...` Python expression.
pub(crate) fn py_build_method_sig(method: &MethodMeta) -> String {
    let mut parts = Vec::new();

    // Registration describes ABI slots, not the filtered list of caller arguments.
    for param in &method.params {
        let add = match param.direction {
            ParamDirection::In => "add_in",
            ParamDirection::Out => "add_out",
            ParamDirection::OutFill => "add_out_fill",
        };
        parts.push(format!(".{add}({})", py_dynwinrt_type(&param.typ)));
    }
    if let Some(ref return_type) = method.return_type {
        parts.push(format!(".add_out({})", py_dynwinrt_type(return_type)));
    }
    if crate::codegen::winrt::shared::imports::needs_uncounted_fill(method) {
        parts.push(".without_fill_count()".into());
    }

    if parts.is_empty() {
        "DynWinRTMethodSig()".to_string()
    } else {
        format!("DynWinRTMethodSig(){}", parts.join(""))
    }
}

/// Wrap a Python variable name into a DynWinRTValue expression.
pub(crate) fn py_wrap_arg(name: &str, typ: &TypeMeta, context: &PythonProjectionContext) -> String {
    if let Some(inner) = ireference_inner_type(typ) {
        let value_type = py_dynwinrt_type(inner);
        let wrapped = py_wrap_native_value("value", inner, context);
        return format!(
            "{}({}, {}, lambda value: {})",
            context.support_symbol_reference(PythonSupportSymbol::BoxReference),
            name,
            value_type,
            wrapped
        );
    }

    if let Some(wrapped) = py_wrap_collection(name, typ, context) {
        return wrapped;
    }

    match typ {
        TypeMeta::String => format!("DynWinRTValue.from_hstring({})", name),
        TypeMeta::Bool => format!("DynWinRTValue.from_bool({})", name),
        TypeMeta::I8 => format!("DynWinRTValue.from_i8({})", name),
        TypeMeta::U8 => format!("DynWinRTValue.from_u8({})", name),
        TypeMeta::I16 => format!("DynWinRTValue.from_i16({})", name),
        TypeMeta::U16 => format!("DynWinRTValue.from_u16({})", name),
        TypeMeta::Char16 => format!("DynWinRTValue.from_u16(ord({}))", name),
        TypeMeta::I32 => format!("DynWinRTValue.from_i32({})", name),
        TypeMeta::U32 => format!("DynWinRTValue.from_u32({})", name),
        TypeMeta::I64 => format!("DynWinRTValue.from_i64({})", name),
        TypeMeta::U64 => format!("DynWinRTValue.from_u64({})", name),
        TypeMeta::Enum { .. } => format!(
            "DynWinRTValue.enum_value({}, int({}))",
            py_dynwinrt_type(typ),
            name
        ),
        TypeMeta::F32 => format!("DynWinRTValue.from_f32({})", name),
        TypeMeta::F64 => format!("DynWinRTValue.from_f64({})", name),
        TypeMeta::Guid => format!("DynWinRTValue.from_guid(_dynwinrt_guid({}))", name),
        TypeMeta::RuntimeClass { .. } => py_runtime_class_wrap(name, typ, context),
        TypeMeta::Object => format!(
            "{}({}, _temps)",
            context.support_symbol_reference(PythonSupportSymbol::BoxObjectInput),
            name
        ),
        TypeMeta::Interface { .. } | TypeMeta::Delegate { .. } => {
            format!("getattr({}, '_obj', {})", name, name)
        }
        TypeMeta::Parameterized { .. } => format!("getattr({}, '_obj', {})", name, name),
        TypeMeta::Array(inner) => format!(
            "_dynwinrt_array({}, lambda item: {}, {}, {})",
            name,
            py_wrap_array_item("item", inner, context),
            py_dynwinrt_type(inner),
            if matches!(inner.as_ref(), TypeMeta::U8) {
                "True"
            } else {
                "False"
            }
        ),
        TypeMeta::Struct {
            name: struct_name, ..
        } if struct_name == "HResult" => {
            format!("DynWinRTValue.from_hresult({})", name)
        }
        TypeMeta::Struct { .. } => {
            format!(
                "{}({}).to_value()",
                context.struct_symbol(typ, PythonSymbol::PrivatePack),
                name
            )
        }
        _ => name.to_string(),
    }
}

pub(crate) fn py_wrap_native_value(
    name: &str,
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    match typ {
        TypeMeta::Bool => format!("DynWinRTValue.from_bool({})", name),
        TypeMeta::I8 => format!("DynWinRTValue.from_i8({})", name),
        TypeMeta::U8 => format!("DynWinRTValue.from_u8({})", name),
        TypeMeta::I16 => format!("DynWinRTValue.from_i16({})", name),
        TypeMeta::U16 => format!("DynWinRTValue.from_u16({})", name),
        TypeMeta::Char16 => format!("DynWinRTValue.from_u16(ord({}))", name),
        TypeMeta::I32 => format!("DynWinRTValue.from_i32({})", name),
        TypeMeta::U32 => format!("DynWinRTValue.from_u32({})", name),
        TypeMeta::I64 => format!("DynWinRTValue.from_i64({})", name),
        TypeMeta::U64 => format!("DynWinRTValue.from_u64({})", name),
        TypeMeta::F32 => format!("DynWinRTValue.from_f32({})", name),
        TypeMeta::F64 => format!("DynWinRTValue.from_f64({})", name),
        TypeMeta::String => format!("DynWinRTValue.from_hstring({})", name),
        TypeMeta::Guid => format!("DynWinRTValue.from_guid(_dynwinrt_guid({}))", name),
        TypeMeta::Enum { .. } => format!(
            "DynWinRTValue.enum_value({}, {})",
            py_dynwinrt_type(typ),
            format!("int({name})")
        ),
        TypeMeta::Struct {
            name: struct_name, ..
        } if struct_name == "HResult" => {
            format!("DynWinRTValue.from_hresult({})", name)
        }
        TypeMeta::Struct { .. } => format!(
            "{}({}).to_value()",
            context.struct_symbol(typ, PythonSymbol::PrivatePack),
            name
        ),
        TypeMeta::RuntimeClass { .. } => py_runtime_class_wrap(name, typ, context),
        TypeMeta::Object => format!(
            "{}({}, _temps)",
            context.support_symbol_reference(PythonSupportSymbol::BoxObjectInput),
            name
        ),
        TypeMeta::Interface { .. } | TypeMeta::Parameterized { .. } | TypeMeta::Delegate { .. } => {
            format!("getattr({}, '_obj', {})", name, name)
        }
        TypeMeta::Array(inner) => format!(
            "_dynwinrt_array({}, lambda item: {}, {}, {})",
            name,
            py_wrap_array_item("item", inner, context),
            py_dynwinrt_type(inner),
            if matches!(inner.as_ref(), TypeMeta::U8) {
                "True"
            } else {
                "False"
            }
        ),
        _ => panic!("unsupported Python value type: {:?}", typ),
    }
}

fn py_wrap_array_item(name: &str, inner: &TypeMeta, context: &PythonProjectionContext) -> String {
    if ireference_inner_type(inner).is_some() {
        return py_wrap_arg(name, inner, context);
    }
    if let Some(delegate) = super::delegates::py_delegate_input_arg("item", inner, context) {
        return format!(
            "{}({name}, lambda item: {}, True, 'array element')",
            context.support_symbol_reference(PythonSupportSymbol::CollectionItem),
            delegate
        );
    }
    if super::nullability::may_project_none(inner) {
        return format!(
            "{}({name}, lambda item: {}, True, 'array element')",
            context.support_symbol_reference(PythonSupportSymbol::CollectionItem),
            py_wrap_arg("item", inner, context)
        );
    }
    py_wrap_native_value(name, inner, context)
}

/// Wrap one Python collection item through the shared runtime validator.
///
/// Reference elements and map values accept `None` and encode a real null
/// `DynWinRTValue`. Map keys and value-type positions reject `None` with a
/// stable `TypeError` before type-specific conversion (and before `.cast()`).
pub(crate) fn py_wrap_collection_item(
    name: &str,
    typ: &TypeMeta,
    role: CollectionInputRole,
    context: &PythonProjectionContext,
) -> String {
    // The native collection plan accepts null for the Python projection's
    // supported COM-pointer shapes in every role, including map keys. String,
    // Guid, scalar, enum and struct keys still fail closed here.
    let allow_none = super::nullability::may_project_none(typ);
    let label = match role {
        CollectionInputRole::Element => "collection element",
        CollectionInputRole::Key => "map key",
        CollectionInputRole::Value => "map value",
    };
    format!(
        "{}({name}, lambda item: {}, {}, '{label}')",
        context.support_symbol_reference(PythonSupportSymbol::CollectionItem),
        py_wrap_arg("item", typ, context),
        if allow_none { "True" } else { "False" }
    )
}

/// Wrap a parameter that is itself a collection element/value contract. The
/// `ReplaceAll` array is the only array-shaped case; its individual elements
/// use the same validator as append/insert/set operations.
pub(crate) fn py_wrap_collection_input(
    name: &str,
    typ: &TypeMeta,
    role: CollectionInputRole,
    context: &PythonProjectionContext,
) -> String {
    if let TypeMeta::Array(inner) = typ {
        return format!(
            "_dynwinrt_array({}, lambda item: {}, {}, {})",
            name,
            py_wrap_collection_item("item", inner, role, context),
            py_dynwinrt_type(inner),
            if matches!(inner.as_ref(), TypeMeta::U8) {
                "True"
            } else {
                "False"
            }
        );
    }
    py_wrap_collection_item(name, typ, role, context)
}

pub(crate) fn py_wrap_collection_input_for_receiver(
    name: &str,
    typ: &TypeMeta,
    role: CollectionInputRole,
    context: &PythonProjectionContext,
    input_contract: super::collections::CollectionInputContract,
) -> String {
    if input_contract.string_key(typ, role) {
        let boxed_str = format!(
            "(lambda _b: (_temps.append(_b), _b)[1])({}(str.__str__({name}), {}.String))",
            context.support_symbol_reference(PythonSupportSymbol::BoxObject),
            context.support_symbol_reference(PythonSupportSymbol::PropertyType),
        );
        let fallback = py_wrap_collection_input(name, typ, role, context);
        format!("({boxed_str} if isinstance({name}, str) else {fallback})")
    } else {
        py_wrap_collection_input(name, typ, role, context)
    }
}

fn py_wrap_collection(
    name: &str,
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> Option<String> {
    let TypeMeta::Parameterized { args, .. } = typ else {
        return None;
    };
    let kind = type_kind(typ)?;
    if is_mapping_input(kind, args) {
        let (key, value) = if matches!(
            kind,
            CollectionKind::Mapping | CollectionKind::MutableMapping
        ) {
            (args.first()?, args.get(1)?)
        } else {
            match args.first()? {
                TypeMeta::Parameterized {
                    args: pair_args, ..
                } => (pair_args.first()?, pair_args.get(1)?),
                _ => return None,
            }
        };
        if kind == CollectionKind::Mapping {
            return Some(format!(
                "_dynwinrt_map_view({}, lambda item: {}, lambda item: {}, {}, {}, {}.iid())",
                name,
                py_wrap_collection_item("item", key, CollectionInputRole::Key, context),
                py_wrap_collection_item("item", value, CollectionInputRole::Value, context),
                py_dynwinrt_type(key),
                py_dynwinrt_type(value),
                py_dynwinrt_type(typ),
            ));
        }
        return Some(format!(
            "_dynwinrt_map({}, lambda item: {}, lambda item: {}, {}, {})",
            name,
            py_wrap_collection_item("item", key, CollectionInputRole::Key, context),
            py_wrap_collection_item("item", value, CollectionInputRole::Value, context),
            py_dynwinrt_type(key),
            py_dynwinrt_type(value)
        ));
    }
    if matches!(kind, CollectionKind::Sequence | CollectionKind::Iterable) {
        let element = args.first()?;
        return Some(format!(
            "_dynwinrt_vector_view({}, lambda item: {}, {}, {}.iid())",
            name,
            py_wrap_collection_item("item", element, CollectionInputRole::Element, context),
            py_dynwinrt_type(element),
            py_dynwinrt_type(typ),
        ));
    }
    if kind == CollectionKind::MutableSequence {
        let element = args.first()?;
        return Some(format!(
            "_dynwinrt_vector({}, lambda item: {}, {})",
            name,
            py_wrap_collection_item("item", element, CollectionInputRole::Element, context),
            py_dynwinrt_type(element)
        ));
    }
    None
}

pub(crate) fn py_type_guard(
    name: &str,
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    if let Some(inner) = ireference_inner_type(typ) {
        return format!(
            "({name} is None or {})",
            py_type_guard(name, inner, context)
        );
    }

    if let TypeMeta::Parameterized { args, .. } = typ
        && let Some(kind) = type_kind(typ)
    {
        if is_mapping_input(kind, args) {
            return format!("isinstance({name}, Mapping)");
        }
        if matches!(
            kind,
            CollectionKind::Iterable
                | CollectionKind::Iterator
                | CollectionKind::Sequence
                | CollectionKind::MutableSequence
        ) {
            return format!(
                "isinstance({name}, Iterable) and not isinstance({name}, (str, bytes, bytearray))"
            );
        }
    }
    if let Some((min, max)) = py_integer_bounds(typ) {
        return format!("{} and {min} <= {name} <= {max}", py_exact_int_guard(name));
    }
    match typ {
        TypeMeta::Bool => format!("isinstance({name}, bool)"),
        TypeMeta::F32 | TypeMeta::F64 => py_real_number_guard(name),
        TypeMeta::Char16 => {
            format!("isinstance({name}, str) and len({name}) == 1 and ord({name}) <= 65535")
        }
        TypeMeta::String => format!("isinstance({name}, str)"),
        TypeMeta::Guid => format!("isinstance({name}, UUID)"),
        TypeMeta::Enum {
            namespace,
            name: type_name,
            ..
        } if context.is_known_type(typ) => format!(
            "isinstance({name}, {})",
            py_runtime_named_symbol(
                context,
                TypeIdentityKind::Enum,
                namespace,
                type_name,
                &context.projected_name_for_type(typ)
            )
        ),
        TypeMeta::Enum { .. } => py_exact_int_guard(name),
        TypeMeta::Array(inner) if matches!(inner.as_ref(), TypeMeta::U8) => format!(
            "isinstance({name}, (DynWinRTArray, bytes, bytearray, Sequence)) and not isinstance({name}, str) and (not isinstance({name}, memoryview) or ({name}.ndim == 1 and {name}.itemsize == 1 and {name}.format.lstrip('@=<>!') == 'B'))"
        ),
        TypeMeta::Array(_) => format!(
            "isinstance({name}, (DynWinRTArray, Sequence)) and not isinstance({name}, (str, bytes, bytearray)) and not (isinstance({name}, memoryview) and {name}.ndim == 1 and {name}.itemsize == 1 and {name}.format.lstrip('@=<>!') == 'B')"
        ),
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => {
            format!("isinstance({name}, datetime)")
        }
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => {
            format!("isinstance({name}, timedelta)")
        }
        TypeMeta::Struct { .. } => format!(
            "isinstance({name}, {})",
            context.reference_name_for_type(typ)
        ),
        typ @ TypeMeta::RuntimeClass { .. } if py_runtime_class_iid_const(typ).is_some() => {
            let (iid, _) = py_runtime_class_iid_const(typ).expect("checked above");
            format!(
                "{}({name}, {})",
                context.support_symbol_reference(PythonSupportSymbol::CanCast),
                context.argument_iid_reference(&iid)
            )
        }
        TypeMeta::RuntimeClass {
            namespace,
            name: type_name,
            ..
        } if context.is_known_type(typ) => format!(
            "isinstance({name}, {})",
            py_runtime_named_symbol(
                context,
                TypeIdentityKind::Class,
                namespace,
                type_name,
                &context.projected_name_for_type(typ)
            )
        ),
        TypeMeta::Interface {
            namespace,
            name: type_name,
            ..
        } if context.is_known_type(typ) => format!(
            "isinstance({name}, {})",
            py_runtime_named_symbol(
                context,
                TypeIdentityKind::Interface,
                namespace,
                type_name,
                &context.projected_name_for_type(typ)
            )
        ),
        TypeMeta::Object => format!(
            "{}({name})",
            context.support_symbol_reference(PythonSupportSymbol::CanBoxObject)
        ),
        TypeMeta::Delegate { .. }
        | TypeMeta::RuntimeClass { .. }
        | TypeMeta::Interface { .. }
        | TypeMeta::Parameterized { .. } => {
            format!("isinstance(getattr({name}, '_obj', {name}), DynWinRTValue)")
        }
        _ => "True".to_string(),
    }
}

/// QueryInterface-based guard for a known interface-typed overload parameter.
///
/// Generated runtime-class wrappers do not inherit interface wrapper classes, so the
/// exact `isinstance` guard from [`py_type_guard`] rejects runtime-class objects and raw
/// `DynWinRTValue`s that implement the interface. This relaxed guard keeps the exact
/// check (for interface wrappers and Python implementations) and also accepts any
/// object that supports the interface through QueryInterface. Returns `None` when the
/// parameter keeps its exact guard.
pub(crate) fn py_interface_cast_guard(
    name: &str,
    typ: &TypeMeta,
    context: &PythonProjectionContext,
) -> Option<String> {
    if !context.is_known_type(typ) {
        return None;
    }
    if matches!(typ, TypeMeta::Interface { .. }) {
        let (iid, _) = py_interface_iid_const(typ)?;
        return Some(format!(
            "({} or {}({name}, {}))",
            py_type_guard(name, typ, context),
            context.support_symbol_reference(PythonSupportSymbol::CanCast),
            context.argument_iid_reference(&iid)
        ));
    }
    if let TypeMeta::Parameterized { piid, .. } = typ
        && !piid.is_empty()
        && type_kind(typ).is_none()
        && ireference_inner_type(typ).is_none()
    {
        return Some(format!(
            "{}({name}, {}.iid())",
            context.support_symbol_reference(PythonSupportSymbol::CanCast),
            py_dynwinrt_type(typ)
        ));
    }
    None
}

pub(crate) fn py_has_permissive_guard(typ: &TypeMeta, context: &PythonProjectionContext) -> bool {
    !context.is_delegate_type(typ) && py_interface_cast_guard("value", typ, context).is_some()
}

pub(super) fn return_type_resolver(context: &PythonProjectionContext, typ: &TypeMeta) -> String {
    let module = context.implementation_module_for_type(typ);
    let name = context.projected_name_for_type(typ);
    // Length-prefix each component so dots never enter the identifier and
    // underscores in namespace or module names cannot alias another resolver.
    let mut resolver = String::from("_dynwinrt_resolve");
    for segment in module.split('.') {
        resolver.push_str(&format!("_{}_{segment}", segment.len()));
    }
    format!("{resolver}_{name}")
}

/// Dynamic Object/class projection and callable delegates handle null themselves.
/// For other references share one wrapping rule across methods and callbacks.
pub(super) fn nullable_projection(
    typ: &TypeMeta,
    context: &PythonProjectionContext,
    value: &str,
    wrapper: impl FnOnce() -> String,
) -> Option<String> {
    match typ {
        TypeMeta::Object if !context.raw_object_returns() => None,
        TypeMeta::RuntimeClass { .. } if context.is_known_type(typ) => {
            if !context.raw_object_returns() && context.is_unsealed_class(typ) {
                None
            } else if context.can_use_exact_sealed_return(typ) {
                Some(format!("{}._from_native_exact({value})", wrapper()))
            } else {
                Some(format!("{}._from_native({value})", wrapper()))
            }
        }
        TypeMeta::Parameterized { .. } if ireference_inner_type(typ).is_some() => {
            Some(format!("{}({value}).value", wrapper()))
        }
        TypeMeta::Interface { .. } | TypeMeta::Delegate { .. } | TypeMeta::Parameterized { .. }
            if context.is_callable_delegate(typ) =>
        {
            None
        }
        TypeMeta::Interface { .. } | TypeMeta::Parameterized { .. }
            if context.is_delegate_type(typ) =>
        {
            Some(value.into())
        }
        TypeMeta::Interface { .. } if context.is_known_type(typ) => {
            Some(format!("{}._from_native({value})", wrapper()))
        }
        TypeMeta::Parameterized { .. } if context.is_known_type(typ) => {
            Some(format!("{}({value})", wrapper()))
        }
        TypeMeta::Object
        | TypeMeta::RuntimeClass { .. }
        | TypeMeta::Interface { .. }
        | TypeMeta::Delegate { .. }
        | TypeMeta::Parameterized { .. } => Some(value.into()),
        _ => None,
    }
}

/// Convert a Python return expression, given the raw `.call()` result expression.
pub(crate) fn py_convert_return(
    expr: &str,
    return_type: Option<&TypeMeta>,
    is_async: bool,
    context: &PythonProjectionContext,
) -> String {
    if is_async {
        return py_wrap_async(
            expr,
            return_type.expect("async conversion requires a return type"),
            None,
            context,
        );
    }
    if let Some(typ) = return_type
        && let Some(project) = nullable_projection(typ, context, "value", || {
            py_runtime_type_symbol(context, typ, &context.projected_name_for_type(typ))
        })
    {
        return format!("(lambda value: None if value.is_null() else {project})({expr})");
    }
    match return_type {
        Some(TypeMeta::String) => format!(
            "{}({expr})",
            context.support_symbol_reference(PythonSupportSymbol::StringResult)
        ),
        Some(TypeMeta::Guid) => format!("_dynwinrt_uuid({}.to_guid())", expr),
        Some(TypeMeta::I8 | TypeMeta::U8 | TypeMeta::I16 | TypeMeta::U16 | TypeMeta::I32) => {
            format!("{}.to_number()", expr)
        }
        Some(TypeMeta::U32) => format!("{}.to_u32()", expr),
        Some(TypeMeta::Char16) => format!("chr({}.to_number())", expr),
        Some(TypeMeta::I64) => format!("{}.to_i64()", expr),
        Some(TypeMeta::U64) => format!("{}.to_u64()", expr),
        Some(TypeMeta::F32 | TypeMeta::F64) => format!("{}.to_f64()", expr),
        Some(TypeMeta::Bool) => format!("{}.to_bool()", expr),
        Some(typ @ TypeMeta::Enum { .. }) if context.is_known_type(typ) => {
            format!(
                "_dynwinrt_enum('{}', '{}', {}.to_number())",
                context.implementation_module_for_type(typ),
                context.projected_name_for_type(typ),
                expr
            )
        }

        Some(TypeMeta::Enum { .. }) => format!("{}.to_number()", expr),
        Some(typ @ TypeMeta::RuntimeClass { .. }) => format!(
            "{}({}, '{}', '{}')",
            context.support_symbol_reference(PythonSupportSymbol::ProjectClass),
            expr,
            context.implementation_module_for_type(typ),
            context.projected_name_for_type(typ)
        ),
        Some(TypeMeta::Struct { name, .. }) if name == "HResult" => format!("{}.to_number()", expr),
        Some(typ @ TypeMeta::Struct { .. }) => format!(
            "{}({})",
            context.struct_symbol(typ, PythonSymbol::PrivateUnpack),
            expr
        ),
        Some(typ) if context.is_callable_delegate(typ) => {
            let identity = context.identity_for_type(typ);
            format!(
                "_dynwinrt_delegate_from_native('{}', '{}', {})",
                context.implementation_module(&identity),
                context.delegate_helper_for_identity(&identity, "delegate-wrap", "FromValue"),
                expr
            )
        }
        Some(TypeMeta::Object) if !context.raw_object_returns() => {
            format!(
                "{}({})",
                context.support_symbol_reference(PythonSupportSymbol::ProjectObject),
                expr
            )
        }
        Some(TypeMeta::Array(inner)) => {
            let arr_expr = format!("{}.as_array()", expr);
            py_convert_array_return(&arr_expr, inner, context)
        }
        _ => expr.to_string(),
    }
}

fn py_value_converter(typ: &TypeMeta, context: &PythonProjectionContext) -> String {
    format!(
        "lambda value: {}",
        py_convert_return("value", Some(typ), false, context)
    )
}

pub(crate) fn py_wrap_async(
    expr: &str,
    async_type: &TypeMeta,
    result_converter: Option<String>,
    context: &PythonProjectionContext,
) -> String {
    py_wrap_async_with_converters(expr, async_type, result_converter, None, context)
}

pub(crate) fn py_wrap_async_with_converters(
    expr: &str,
    async_type: &TypeMeta,
    result_converter: Option<String>,
    progress_converter: Option<String>,
    context: &PythonProjectionContext,
) -> String {
    match async_type {
        TypeMeta::AsyncAction => format!(
            "_dynwinrt_track_projected(_DynWinRTAsync({}, {}), 'WinRTAsync')",
            expr,
            result_converter.unwrap_or_else(|| "lambda _value: None".to_string())
        ),
        TypeMeta::AsyncOperation(result) => format!(
            "_dynwinrt_track_projected(_DynWinRTAsync({}, {}), 'WinRTAsync')",
            expr,
            result_converter.unwrap_or_else(|| py_value_converter(result, context))
        ),
        TypeMeta::AsyncActionWithProgress(progress) => format!(
            "_dynwinrt_track_projected(_DynWinRTAsyncWithProgress({}, {}, {}), 'WinRTAsyncWithProgress')",
            expr,
            result_converter.unwrap_or_else(|| "lambda _value: None".to_string()),
            progress_converter.unwrap_or_else(|| py_value_converter(progress, context))
        ),
        TypeMeta::AsyncOperationWithProgress(result, progress) => format!(
            "_dynwinrt_track_projected(_DynWinRTAsyncWithProgress({}, {}, {}), 'WinRTAsyncWithProgress')",
            expr,
            result_converter.unwrap_or_else(|| py_value_converter(result, context)),
            progress_converter.unwrap_or_else(|| py_value_converter(progress, context))
        ),
        _ => panic!("py_wrap_async requires an async type: {:?}", async_type),
    }
}

/// Convert an array return expression to the appropriate Python list.
pub(crate) fn py_convert_array_return(
    arr_expr: &str,
    inner: &TypeMeta,
    context: &PythonProjectionContext,
) -> String {
    match inner {
        typ if context.is_callable_delegate(typ) => {
            let identity = context.identity_for_type(typ);
            format!(
                "_dynwinrt_wrap_delegates('{}', '{}', {}.to_values())",
                context.implementation_module(&identity),
                context.delegate_helper_for_identity(&identity, "delegate-wrap", "FromValue"),
                arr_expr
            )
        }
        TypeMeta::Object if !context.raw_object_returns() => {
            format!(
                "[{}({v}) for {v} in {arr_expr}.to_values()]",
                context.support_symbol_reference(PythonSupportSymbol::ProjectObject),
                v = "v"
            )
        }
        typ if matches!(typ, TypeMeta::Object | TypeMeta::Delegate { .. })
            || context.is_delegate_type(typ) =>
        {
            format!("[None if v.is_null() else v for v in {arr_expr}.to_values()]")
        }
        TypeMeta::I8 => format!("{}.to_i8_list()", arr_expr),
        TypeMeta::U8 => format!("{}.to_bytes()", arr_expr),
        TypeMeta::I16 => format!("{}.to_i16_list()", arr_expr),
        TypeMeta::U16 => format!("{}.to_u16_list()", arr_expr),
        TypeMeta::Char16 => format!("[chr(value) for value in {}.to_u16_list()]", arr_expr),
        TypeMeta::I32 => format!("{}.to_i32_list()", arr_expr),
        typ @ TypeMeta::Enum { underlying, .. } => {
            let values = py_convert_array_return(arr_expr, underlying, context);
            if context.is_known_type(typ) {
                format!(
                    "[_dynwinrt_enum('{}', '{}', value) for value in {}]",
                    context.implementation_module_for_type(typ),
                    context.projected_name_for_type(typ),
                    values
                )
            } else {
                values
            }
        }
        TypeMeta::U32 => format!("{}.to_u32_list()", arr_expr),
        TypeMeta::I64 => format!("{}.to_i64_list()", arr_expr),
        TypeMeta::U64 => format!("{}.to_u64_list()", arr_expr),
        TypeMeta::F32 => format!("{}.to_f32_list()", arr_expr),
        TypeMeta::F64 => format!("{}.to_f64_list()", arr_expr),
        TypeMeta::Bool => format!("[v.to_bool() for v in {}.to_values()]", arr_expr),
        TypeMeta::String => format!("{}.to_string_list()", arr_expr),
        TypeMeta::Guid => format!(
            "[_dynwinrt_uuid(v.to_guid()) for v in {}.to_values()]",
            arr_expr
        ),
        TypeMeta::Struct { name, .. } if name == "HResult" => format!("{}.to_i32_list()", arr_expr),
        TypeMeta::Struct { .. } => format!(
            "[{}(v) for v in {}.to_values()]",
            context.struct_symbol(inner, PythonSymbol::PrivateUnpack),
            arr_expr
        ),
        typ @ TypeMeta::RuntimeClass { .. } if context.is_known_type(typ) => {
            if !context.raw_object_returns() && context.is_unsealed_class(typ) {
                format!(
                    "{}('{}', '{}', {}.to_values())",
                    context.support_symbol_reference(PythonSupportSymbol::WrapUnsealedValues),
                    context.implementation_module_for_type(typ),
                    context.projected_name_for_type(typ),
                    arr_expr
                )
            } else if context.can_use_exact_sealed_return(typ) {
                format!(
                    "_dynwinrt_wrap_values('{}', '{}', {}.to_values(), exact=True)",
                    context.implementation_module_for_type(typ),
                    context.projected_name_for_type(typ),
                    arr_expr
                )
            } else {
                format!(
                    "_dynwinrt_wrap_values('{}', '{}', {}.to_values())",
                    context.implementation_module_for_type(typ),
                    context.projected_name_for_type(typ),
                    arr_expr
                )
            }
        }
        typ @ TypeMeta::Interface { .. } if context.is_known_type(typ) => {
            let projected_name = context.projected_name_for_type(typ);
            format!(
                "_dynwinrt_wrap_values('{}', '{}', {}.to_values())",
                context.implementation_module_for_type(typ),
                projected_name,
                arr_expr
            )
        }
        typ @ TypeMeta::Parameterized { .. } => {
            let concrete = context.projected_name_for_type(typ);
            if context.is_known_type(typ) {
                format!(
                    "_dynwinrt_wrap_values('{}', '{}', {}.to_values())",
                    context.implementation_module_for_type(typ),
                    concrete,
                    arr_expr
                )
            } else {
                format!(
                    "[None if v.is_null() else v for v in {}.to_values()]",
                    arr_expr
                )
            }
        }
        TypeMeta::RuntimeClass { .. } | TypeMeta::Interface { .. } => {
            format!("[None if v.is_null() else v for v in {arr_expr}.to_values()]")
        }
        _ => format!("{}.to_values()", arr_expr),
    }
}

pub(crate) fn py_interface_reg_base(var_name: &str) -> &str {
    var_name.strip_prefix('_').unwrap_or(var_name)
}

pub(crate) fn py_interface_get_fn(var_name: &str) -> String {
    format!("_get_{}", py_interface_reg_base(var_name))
}

pub(crate) fn py_interface_method_fn(var_name: &str) -> String {
    format!("_m_{}", py_interface_reg_base(var_name))
}

pub(crate) fn py_interface_uses_dense_list(iface: &InterfaceMeta) -> bool {
    iface
        .methods
        .iter()
        .map(|m| m.vtable_index)
        .max()
        .is_some_and(|slot| slot <= 512)
}

#[derive(Clone, Debug)]
pub(crate) enum SlotAccessor {
    /// Local dense slot cache `_s_<base>` + lazy initializer `_m_<base>(slot)`.
    /// Emits `(_s_<base>[slot] or _m_<base>(slot))` so hot calls avoid a Python
    /// function call frame completely.
    DenseList { base: String },
    /// Callable expression taking `(slot)` (dict-backed or cross-module accessor).
    Callable(String),
}

impl SlotAccessor {
    pub(crate) fn for_local(iface: &InterfaceMeta, reg_var: &str) -> Self {
        let base = py_interface_reg_base(reg_var).to_string();
        if py_interface_uses_dense_list(iface) {
            Self::DenseList { base }
        } else {
            Self::Callable(format!("_m_{base}"))
        }
    }

    pub(crate) fn call(&self, slot: usize) -> String {
        match self {
            Self::DenseList { base } => format!("(_s_{base}[{slot}] or _m_{base}({slot}))"),
            Self::Callable(expr) => format!("{expr}({slot})"),
        }
    }
}

/// Generate a lazy Python interface registration + dense per-slot method-handle cache.
///
/// Uses pairwise-disjoint variable names (`_c_<Base>`, `_s_<Base>`, `_get_<Base>`,
/// `_m_<Base>`) so custom interface names such as `IFoo` and `IFooM` can never collide.
pub(crate) fn py_generate_interface_registration(
    iface: &InterfaceMeta,
    var_name: &str,
    symbol_name: &str,
    context: &PythonProjectionContext,
    factory_class: Option<&str>,
) -> String {
    let base = py_interface_reg_base(var_name);
    let cache_var = format!("_c_{base}");
    let slots_var = format!("_s_{base}");
    let get_fn = format!("_get_{base}");
    let method_fn = format!("_m_{base}");
    let make_slot = context.support_symbol_reference(PythonSupportSymbol::MakeSlotGetter);
    let max_slot = iface.methods.iter().map(|m| m.vtable_index).max();
    let use_dense_list = py_interface_uses_dense_list(iface);

    let mut out = String::new();
    out.push_str(&format!("{cache_var} = None\n"));
    if let Some(max_slot) = max_slot.filter(|_| use_dense_list) {
        out.push_str(&format!("{slots_var} = [None] * {}\n", max_slot + 1));
    } else {
        out.push_str(&format!("{slots_var} = {{}}\n"));
    }
    out.push('\n');
    out.push_str(&format!("def {get_fn}():\n"));
    out.push_str(&format!("    global {cache_var}\n"));
    out.push_str(&format!("    if {cache_var} is None:\n"));
    if iface.methods.is_empty() {
        out.push_str(&format!(
            "        {cache_var} = DynWinRTType.register_interface(\"{}\", IID_{symbol_name})\n",
            iface.name
        ));
    } else {
        out.push_str(&format!("        {cache_var} = (\n"));
        out.push_str(&format!(
            "            DynWinRTType.register_interface(\"{}\", IID_{symbol_name})\n",
            iface.name
        ));
        for method in &iface.methods {
            out.push_str(&format!(
                "            .add_method(\"{}\", {})\n",
                method.name,
                py_build_method_sig(method),
            ));
        }
        out.push_str("        )\n");
    }
    out.push_str(&format!("    return {cache_var}\n\n"));
    let binding = factory_class
        .map(|name| format!(", '{name}', IID_{symbol_name}"))
        .unwrap_or_default();
    out.push_str(&format!(
        "{method_fn} = {make_slot}({slots_var}, {get_fn}{binding})\n"
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enum_type(name: &str, is_flags: bool) -> TypeMeta {
        TypeMeta::Enum {
            namespace: "Contoso".into(),
            name: name.into(),
            underlying: Box::new(TypeMeta::I32),
            members: Vec::new(),
            is_flags,
            doc: None,
            deprecated: None,
        }
    }

    fn geometry_type() -> TypeMeta {
        TypeMeta::RuntimeClass {
            namespace: "Microsoft.UI.Xaml.Media".into(),
            name: "Geometry".into(),
            default_interface: Some(Box::new(TypeMeta::Interface {
                namespace: "Microsoft.UI.Xaml.Media".into(),
                name: "IGeometry".into(),
                iid: "dc102dcc-3be2-5414-8599-94b6e76ef39b".into(),
            })),
        }
    }

    #[test]
    fn runtime_class_inputs_cast_to_the_expected_interface() {
        let geometry = geometry_type();
        assert_eq!(
            py_type_guard("value", &geometry, &PythonProjectionContext::default()),
            "_dynwinrt_can_cast(value, IID_ARG_Microsoft_UI_Xaml_Media_Geometry)"
        );
        // Rust's `coerce_input_object` performs the stack-scoped QueryInterface
        // without allocating or leaking a temporary Python DynWinRTValue.
        assert_eq!(
            py_wrap_native_value("value", &geometry, &PythonProjectionContext::default()),
            "getattr(value, '_obj', value)"
        );
        let mut constants = Vec::new();
        py_collect_runtime_class_iid_consts(&TypeMeta::Array(Box::new(geometry)), &mut constants);
        assert_eq!(
            constants,
            vec![(
                "IID_ARG_Microsoft_UI_Xaml_Media_Geometry".into(),
                "dc102dcc-3be2-5414-8599-94b6e76ef39b".into(),
            )]
        );
    }

    #[test]
    fn collection_items_validate_none_before_type_specific_conversion() {
        let context = PythonProjectionContext::default();
        let geometry = geometry_type();
        let nullable =
            py_wrap_collection_item("value", &geometry, CollectionInputRole::Element, &context);
        assert!(nullable.contains("_dynwinrt_collection_item(value,"));
        assert!(nullable.contains("getattr(item, '_obj', item)"));
        assert!(nullable.contains("True, 'collection element'"));

        let key = py_wrap_collection_item("key", &geometry, CollectionInputRole::Key, &context);
        assert!(key.contains("True, 'map key'"));
        let string_key =
            py_wrap_collection_item("key", &TypeMeta::String, CollectionInputRole::Key, &context);
        assert!(string_key.contains("False, 'map key'"));
        let guid_key =
            py_wrap_collection_item("key", &TypeMeta::Guid, CollectionInputRole::Key, &context);
        assert!(guid_key.contains("False, 'map key'"));
        let scalar = py_wrap_collection_item(
            "value",
            &TypeMeta::I32,
            CollectionInputRole::Value,
            &context,
        );
        assert!(scalar.contains("DynWinRTValue.from_i32(item)"));
        assert!(scalar.contains("False, 'map value'"));

        let array = py_wrap_collection_input(
            "items",
            &TypeMeta::Array(Box::new(geometry)),
            CollectionInputRole::Element,
            &context,
        );
        assert!(array.starts_with("_dynwinrt_array(items, lambda item:"));
        assert!(array.contains("True, 'collection element'"));
    }

    #[test]
    fn py_wrap_collection_separates_views_from_mutable_collections() {
        let context = PythonProjectionContext::default();
        let map_view = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IMapView`2".into(),
            piid: crate::codegen::winrt::python::collections::IMAP_VIEW_PIID.into(),
            args: vec![TypeMeta::String, TypeMeta::I32],
        };
        let map = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IMap`2".into(),
            piid: crate::codegen::winrt::python::collections::IMAP_PIID.into(),
            args: vec![TypeMeta::String, TypeMeta::I32],
        };
        let vector_view = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVectorView`1".into(),
            piid: crate::codegen::winrt::python::collections::IVECTOR_VIEW_PIID.into(),
            args: vec![TypeMeta::String],
        };
        let vector = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVector`1".into(),
            piid: crate::codegen::winrt::python::collections::IVECTOR_PIID.into(),
            args: vec![TypeMeta::String],
        };

        let wrapped_map_view = py_wrap_arg("items", &map_view, &context);
        assert!(
            wrapped_map_view.starts_with("_dynwinrt_map_view(items, "),
            "{wrapped_map_view}"
        );
        assert!(
            wrapped_map_view.ends_with(
                "DynWinRTType.parameterized(WinGUID.parse('e480ce40-a338-4ada-adcf-272272e48cb9'), [DynWinRTType.hstring(), DynWinRTType.i32_type()]).iid())"
            ),
            "{wrapped_map_view}"
        );

        let wrapped_map = py_wrap_arg("items", &map, &context);
        assert!(
            wrapped_map.starts_with("_dynwinrt_map(items, "),
            "{wrapped_map}"
        );
        assert!(!wrapped_map.contains("_dynwinrt_map_view"), "{wrapped_map}");

        let wrapped_vec_view = py_wrap_arg("items", &vector_view, &context);
        assert!(
            wrapped_vec_view.starts_with("_dynwinrt_vector_view(items, "),
            "{wrapped_vec_view}"
        );
        assert!(
            wrapped_vec_view.ends_with(
                "DynWinRTType.parameterized(WinGUID.parse('bbe1fa4c-b0e3-4583-baef-1f1b2e483e56'), [DynWinRTType.hstring()]).iid())"
            ),
            "{wrapped_vec_view}"
        );

        let iterable = TypeMeta::Parameterized {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IIterable`1".into(),
            piid: crate::codegen::winrt::python::collections::IITERABLE_PIID.into(),
            args: vec![TypeMeta::String],
        };
        let wrapped_iterable = py_wrap_arg("items", &iterable, &context);
        assert!(wrapped_iterable.starts_with("_dynwinrt_vector_view(items, "));
        assert!(wrapped_iterable.ends_with(
            "DynWinRTType.parameterized(WinGUID.parse('faa585ea-6214-4217-afda-7f46de5869b3'), [DynWinRTType.hstring()]).iid())"
        ));

        let wrapped_vec = py_wrap_arg("items", &vector, &context);
        assert!(
            wrapped_vec.starts_with("_dynwinrt_vector(items, "),
            "{wrapped_vec}"
        );
        assert!(
            !wrapped_vec.contains("_dynwinrt_vector_view"),
            "{wrapped_vec}"
        );
    }

    #[test]
    fn known_interface_inputs_get_a_query_interface_dispatch_guard() {
        let stream = TypeMeta::Interface {
            namespace: "Windows.Storage.Streams".into(),
            name: "IOutputStream".into(),
            iid: "905a0fe6-bc53-11df-8c49-001e4fc686da".into(),
        };
        let context = PythonProjectionContext::packaged([stream.type_identity()]).unwrap();
        let exact = "isinstance(value, _dynwinrt_symbol('windows.storage.streams.i_output_stream', 'IOutputStream'))";

        assert_eq!(py_type_guard("value", &stream, &context), exact);
        assert_eq!(
            py_interface_cast_guard("value", &stream, &context),
            Some(format!(
                "({exact} or _dynwinrt_can_cast(value, IID_ARG_Windows_Storage_Streams_IOutputStream))"
            ))
        );
        assert_eq!(
            py_interface_cast_guard("value", &stream, &PythonProjectionContext::default()),
            None,
            "unknown interfaces keep their permissive native-object guard"
        );
        assert_eq!(
            py_interface_cast_guard("value", &geometry_type(), &context),
            None,
            "runtime classes already use a QueryInterface guard"
        );
        let mut constants = Vec::new();
        py_collect_argument_iid_consts(&stream, &mut constants);
        py_collect_argument_iid_consts(
            &TypeMeta::Interface {
                namespace: "Contoso".into(),
                name: "IUnnamed".into(),
                iid: String::new(),
            },
            &mut constants,
        );
        assert_eq!(
            constants,
            vec![(
                "IID_ARG_Windows_Storage_Streams_IOutputStream".into(),
                "905a0fe6-bc53-11df-8c49-001e4fc686da".into(),
            )]
        );
    }

    #[test]
    fn python_numeric_overload_integer_guards_use_exact_ranges() {
        let context = PythonProjectionContext::default();
        assert_eq!(
            py_type_guard("value", &TypeMeta::I8, &context),
            "isinstance(value, int) and not isinstance(value, bool) and not isinstance(value, __import__('enum').Enum) and -128 <= value <= 127"
        );
        assert_eq!(
            py_type_guard("value", &TypeMeta::U8, &context),
            "isinstance(value, int) and not isinstance(value, bool) and not isinstance(value, __import__('enum').Enum) and 0 <= value <= 255"
        );
        assert_eq!(
            py_type_guard("value", &TypeMeta::U64, &context),
            format!(
                "isinstance(value, int) and not isinstance(value, bool) and not isinstance(value, __import__('enum').Enum) and 0 <= value <= {}",
                u64::MAX
            )
        );
    }

    #[test]
    fn python_numeric_overload_float_guards_reject_enum_instances() {
        let context = PythonProjectionContext::default();
        assert_eq!(
            py_type_guard("value", &TypeMeta::F64, &context),
            "isinstance(value, (int, float)) and not isinstance(value, bool) and not isinstance(value, __import__('enum').Enum)"
        );
    }

    #[test]
    fn python_known_enum_guards_are_precise_and_unknown_enums_fail_closed() {
        let mode = enum_type("Mode", false);
        let context = PythonProjectionContext::packaged([mode.type_identity()]).unwrap();
        assert_eq!(
            py_type_guard("value", &mode, &context),
            "isinstance(value, _dynwinrt_symbol('contoso.mode', 'Mode'))"
        );
        assert_eq!(
            py_type_guard(
                "value",
                &enum_type("Mode", false),
                &PythonProjectionContext::default()
            ),
            "isinstance(value, int) and not isinstance(value, bool) and not isinstance(value, __import__('enum').Enum)"
        );
        assert_eq!(
            py_type_guard(
                "value",
                &enum_type("Options", true),
                &PythonProjectionContext::default()
            ),
            "isinstance(value, int) and not isinstance(value, bool) and not isinstance(value, __import__('enum').Enum)"
        );
    }

    #[test]
    fn python_array_overload_guards_distinguish_u8_buffers_from_other_arrays() {
        let context = PythonProjectionContext::default();
        assert_eq!(
            py_type_guard("value", &TypeMeta::Array(Box::new(TypeMeta::U8)), &context),
            "isinstance(value, (DynWinRTArray, bytes, bytearray, Sequence)) and not isinstance(value, str) and (not isinstance(value, memoryview) or (value.ndim == 1 and value.itemsize == 1 and value.format.lstrip('@=<>!') == 'B'))"
        );
        for inner in [
            TypeMeta::String,
            TypeMeta::I32,
            TypeMeta::U16,
            TypeMeta::Enum {
                namespace: "Contoso".into(),
                name: "ByteEnum".into(),
                underlying: Box::new(TypeMeta::U8),
                members: Vec::new(),
                is_flags: false,
                doc: None,
                deprecated: None,
            },
        ] {
            assert_eq!(
                py_type_guard("value", &TypeMeta::Array(Box::new(inner.clone())), &context),
                "isinstance(value, (DynWinRTArray, Sequence)) and not isinstance(value, (str, bytes, bytearray)) and not (isinstance(value, memoryview) and value.ndim == 1 and value.itemsize == 1 and value.format.lstrip('@=<>!') == 'B')",
                "unexpected guard for Array({inner:?})"
            );
        }
    }
}
