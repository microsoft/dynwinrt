// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

pub(crate) mod docs;
pub(crate) mod implementation;
pub(crate) mod implementation_symbols;
pub(crate) mod imports;
pub(crate) mod structs;

use crate::meta::{InterfaceMeta, MethodMeta};
use crate::types::TypeMeta;

/// IPropertyValueStatics declares these as Object, but the result is always a
/// value box. CreateInspectable and CreateInspectableArray are not on this list.
pub(crate) fn returns_property_value_box(iface: &InterfaceMeta, method: &MethodMeta) -> bool {
    if !iface
        .iid
        .eq_ignore_ascii_case("629bdbc8-d932-4ff4-96b9-8d96c5c1e858")
        || !matches!(method.return_type, Some(TypeMeta::Object))
        || imports::method_abi_output_count(method) != 1
    {
        return false;
    }

    let name = method.raw_name.as_str();
    name == "CreateEmpty"
        || matches!(
            name.strip_suffix("Array").unwrap_or(name),
            "CreateUInt8"
                | "CreateInt16"
                | "CreateUInt16"
                | "CreateInt32"
                | "CreateUInt32"
                | "CreateInt64"
                | "CreateUInt64"
                | "CreateSingle"
                | "CreateDouble"
                | "CreateChar16"
                | "CreateBoolean"
                | "CreateString"
                | "CreateGuid"
                | "CreateDateTime"
                | "CreateTimeSpan"
                | "CreatePoint"
                | "CreateSize"
                | "CreateRect"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_value_boxes_require_the_declaring_iid_and_original_method_name() {
        let mut iface = InterfaceMeta {
            iid: "629bdbc8-d932-4ff4-96b9-8d96c5c1e858".into(),
            ..Default::default()
        };
        let method = |name: &str| MethodMeta {
            name: "CreateInt32".into(),
            raw_name: name.into(),
            return_type: Some(TypeMeta::Object),
            ..Default::default()
        };
        for name in [
            "CreateEmpty",
            "CreateInt32",
            "CreateString",
            "CreateRectArray",
        ] {
            assert!(returns_property_value_box(&iface, &method(name)), "{name}");
        }
        for name in [
            "CreateInspectable",
            "CreateInspectableArray",
            "CreateEmptyArray",
            "CreateOther",
        ] {
            assert!(!returns_property_value_box(&iface, &method(name)), "{name}");
        }
        iface.iid = "629bdbc8-d932-4ff4-96b9-8d96c5c1e859".into();
        assert!(!returns_property_value_box(&iface, &method("CreateInt32")));
    }
}
