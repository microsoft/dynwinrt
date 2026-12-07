// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Single policy deciding whether a projected TypeScript output declaration
//! admits `null`.
//!
//! WinRT metadata carries no nullability, so whether a consumer-facing `.d.ts`
//! return, property, out-parameter, async result, or factory activation is
//! annotated `T | null` depends on the value's type, the position where it is
//! received, and facts attached to the producing `MethodMeta` (`documented_null_result`,
//! `Try*` pattern, `contract_nullable_outputs`).

use crate::codegen::winrt::shared::imports::ireference_inner_type;
use crate::meta::MethodMeta;
use crate::types::TypeMeta;

use super::input::CollectionInput;

/// Where a TypeScript consumer receives a value from the projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputPosition {
    /// Return value of a method.
    Return,
    /// Out parameter or tuple element in a multi-output method.
    OutParam,
    /// Value read from a property getter.
    Property,
    /// Completed value of an async operation (`Promise<T>`).
    AsyncResult,
    /// Progress value reported by an async operation.
    AsyncProgress,
    /// Instance created by a factory / activation method.
    Activation,
}

/// Output position plus facts about the WinRT member producing the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OutputSite {
    pub(crate) position: OutputPosition,
    /// The member follows the WinRT `Try*` pattern, where a null result is part
    /// of its contract ("not found", "could not compute/parse").
    pub(crate) try_method: bool,
    /// Windows SDK documentation states this member's result can be null.
    pub(crate) documented_null: bool,
    /// The native member contract marks this specific logical output as an
    /// optional interface pointer (e.g. `IMapView.Split` halves).
    pub(crate) contract_nullable: bool,
}

impl OutputSite {
    pub(crate) fn of(position: OutputPosition) -> Self {
        Self {
            position,
            try_method: false,
            documented_null: false,
            contract_nullable: false,
        }
    }

    pub(crate) fn for_method(method: &MethodMeta, position: OutputPosition) -> Self {
        Self {
            position,
            try_method: is_try_method(method),
            documented_null: method.documented_null_result,
            contract_nullable: false,
        }
    }

    pub(crate) fn for_method_output(
        method: &MethodMeta,
        position: OutputPosition,
        index: usize,
    ) -> Self {
        Self {
            contract_nullable: method.contract_nullable_outputs.contains(&index),
            ..Self::for_method(method, position)
        }
    }

    pub(crate) fn nested(self, position: OutputPosition) -> Self {
        Self { position, ..self }
    }
}

/// `TryParse`, `TryCompute`, `TryGetItemAsync`, ...: CLR name starts with
/// `Try` followed by an ASCII uppercase letter.
pub(crate) fn is_try_method(method: &MethodMeta) -> bool {
    method
        .raw_name
        .strip_prefix("Try")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|next| next.is_ascii_uppercase())
}

/// Whether the runtime converts a null ABI value of `typ` to `null`: interface
/// pointers (`Object`, delegates, runtime classes, interfaces, parameterized
/// interfaces including `IReference<T>`). Value types, strings, arrays, and
/// async operation wrappers never project as `null`.
pub(crate) fn may_project_null(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Object
            | TypeMeta::Delegate { .. }
            | TypeMeta::RuntimeClass { .. }
            | TypeMeta::Interface { .. }
            | TypeMeta::Parameterized { .. }
    )
}

/// Whether the `.d.ts` annotation of `typ` at `site` admits `null`.
pub(crate) fn output_admits_null(typ: &TypeMeta, site: OutputSite, is_delegate: bool) -> bool {
    if ireference_inner_type(typ).is_some() {
        return true;
    }
    if !may_project_null(typ) {
        return false;
    }
    if matches!(typ, TypeMeta::Object) || is_delegate || CollectionInput::from_type(typ).is_some() {
        return true;
    }
    let member_result = matches!(
        site.position,
        OutputPosition::Return
            | OutputPosition::OutParam
            | OutputPosition::Property
            | OutputPosition::AsyncResult
            | OutputPosition::Activation
    );
    member_result && (site.try_method || site.documented_null || site.contract_nullable)
}

/// Append ` | null` to a TypeScript type expression idempotently.
pub(crate) fn apply_nullability(ts_type: String, nullable: bool) -> String {
    if !nullable || ts_type == "void" || ts_type == "null" || ts_type.ends_with("| null") {
        ts_type
    } else {
        format!("{ts_type} | null")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn method(raw_name: &str) -> MethodMeta {
        MethodMeta {
            name: raw_name.into(),
            raw_name: raw_name.into(),
            ..Default::default()
        }
    }

    fn widget() -> TypeMeta {
        TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "Widget".into(),
            default_interface: None,
        }
    }

    #[test]
    fn try_methods_require_uppercase_continuation() {
        assert!(is_try_method(&method("TryCompute")));
        assert!(is_try_method(&method("TryGetItemAsync")));
        assert!(!is_try_method(&method("Try")));
        assert!(!is_try_method(&method("Trying")));
        assert!(!is_try_method(&method("GetTryCount")));
    }

    #[test]
    fn documented_null_and_try_apply_to_member_results_only() {
        let doc_null = MethodMeta {
            documented_null_result: true,
            ..method("GetDefault")
        };
        let try_get = method("TryGetItemAsync");
        for m in [&doc_null, &try_get] {
            for pos in [
                OutputPosition::Return,
                OutputPosition::OutParam,
                OutputPosition::Property,
                OutputPosition::AsyncResult,
                OutputPosition::Activation,
            ] {
                assert!(
                    output_admits_null(&widget(), OutputSite::for_method(m, pos), false),
                    "{:?} at {pos:?}",
                    m.raw_name
                );
            }
            assert!(!output_admits_null(
                &widget(),
                OutputSite::for_method(m, OutputPosition::AsyncProgress),
                false
            ));
            assert!(!output_admits_null(
                &TypeMeta::String,
                OutputSite::for_method(m, OutputPosition::Return),
                false
            ));
            assert!(!output_admits_null(
                &TypeMeta::I32,
                OutputSite::for_method(m, OutputPosition::Return),
                false
            ));
        }
    }

    #[test]
    fn contract_nullable_outputs_apply_per_index() {
        let split = MethodMeta {
            contract_nullable_outputs: vec![0, 1],
            ..method("Split")
        };
        assert!(output_admits_null(
            &widget(),
            OutputSite::for_method_output(&split, OutputPosition::OutParam, 0),
            false
        ));
        assert!(output_admits_null(
            &widget(),
            OutputSite::for_method_output(&split, OutputPosition::OutParam, 1),
            false
        ));
        assert!(!output_admits_null(
            &widget(),
            OutputSite::for_method_output(&split, OutputPosition::OutParam, 2),
            false
        ));
    }

    #[test]
    fn apply_nullability_is_idempotent() {
        assert_eq!(apply_nullability("Uri".into(), false), "Uri");
        assert_eq!(apply_nullability("Uri".into(), true), "Uri | null");
        assert_eq!(apply_nullability("Uri | null".into(), true), "Uri | null");
        assert_eq!(apply_nullability("void".into(), true), "void");
    }
}
