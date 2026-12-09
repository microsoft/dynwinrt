// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::meta::{
    ClassMeta, CollectionInputRole, InterfaceMeta, WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
};
use crate::types::{TypeIdentity, TypeIdentityKind, TypeKind, TypeMeta};

use super::member_plan::CollectionHelperPlan;
use super::naming::{PythonProjectionContext, PythonSupportSymbol};
use super::nullability::{AnnotationSurface, ElementContainer, may_project_none};
use super::type_helpers::{
    py_collection_input_type, py_collection_item_type, py_optional_type, py_param_type_safe,
};

pub(crate) const IITERABLE_PIID: &str = "faa585ea-6214-4217-afda-7f46de5869b3";
pub(crate) const IITERATOR_PIID: &str = "6a79e863-4300-459a-9966-cbb660963ee1";
pub(crate) const IVECTOR_PIID: &str = "913337e9-11a1-4345-a3a2-4e7f956e222d";
pub(crate) const IVECTOR_VIEW_PIID: &str = "bbe1fa4c-b0e3-4583-baef-1f1b2e483e56";
pub(crate) const IOBSERVABLE_VECTOR_PIID: &str = "5917eb53-50b4-4a0d-b309-65862b3f1dbc";
pub(crate) const IMAP_PIID: &str = "3c2925fe-8519-45c1-aa79-197b6718c1c1";
pub(crate) const IOBSERVABLE_MAP_PIID: &str = "65df2bf5-bf39-41b5-aebc-5a9d865e472b";
pub(crate) const IMAP_VIEW_PIID: &str = "e480ce40-a338-4ada-adcf-272272e48cb9";
pub(crate) const IKEY_VALUE_PAIR_PIID: &str = "02b51929-c1c4-4a7e-8940-0312b5c18500";
pub(crate) const IPROPERTY_SET_IID: &str = "8a43ed9f-f4e6-4421-acf9-1dab2986820c";
pub(crate) const IPROPERTY_VALUE_IID: &str = "4bd682dd-7554-40e9-9a9b-82654ede7e62";

#[derive(Clone, Copy)]
pub(crate) struct NonNullJsonCollection {
    pub(crate) class_name: &'static str,
    pub(crate) class_iid: &'static str,
}

const JSON_ARRAY: NonNullJsonCollection = NonNullJsonCollection {
    class_name: "Windows.Data.Json.JsonArray",
    class_iid: "08c1ddb6-0cbd-4a9a-b5d3-2f852dc37e81",
};
const JSON_OBJECT: NonNullJsonCollection = NonNullJsonCollection {
    class_name: "Windows.Data.Json.JsonObject",
    class_iid: "064e24dd-29c2-4f83-9ac1-9ee11578beb3",
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CollectionInputContract {
    #[default]
    General,
    NonNullJson,
    ResourceDictionary,
}

impl CollectionInputContract {
    pub(crate) fn for_class(class: &ClassMeta) -> Self {
        if stock_json_class_contract(class).is_some() {
            return Self::NonNullJson;
        }
        let is_resource_dictionary = |namespace: &str, name: &str| {
            matches!(namespace, "Microsoft.UI.Xaml" | "Windows.UI.Xaml")
                && name == "ResourceDictionary"
        };
        let inherits_resource_dictionary = class
            .base_class
            .iter()
            .chain(&class.ancestor_classes)
            .any(|ancestor| {
                ancestor.kind == TypeKind::Class
                    && is_resource_dictionary(&ancestor.namespace, &ancestor.name)
            });
        if class.full_name == format!("{}.{}", class.namespace, class.name)
            && (is_resource_dictionary(&class.namespace, &class.name)
                || inherits_resource_dictionary)
            && class_interface(class).is_some_and(|iface| {
                iface.namespace == WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
                    && iface.generic_piid.as_deref() == Some(IMAP_PIID)
                    && iface.generic_args == [TypeMeta::Object, TypeMeta::Object]
            })
        {
            Self::ResourceDictionary
        } else {
            Self::General
        }
    }

    pub(crate) fn is_non_null_json(self) -> bool {
        self == Self::NonNullJson
    }

    pub(crate) fn string_key(self, typ: &TypeMeta, role: CollectionInputRole) -> bool {
        self == Self::ResourceDictionary
            && role == CollectionInputRole::Key
            && *typ == TypeMeta::Object
    }

    pub(crate) fn key_input_type(
        self,
        typ: &TypeMeta,
        context: &PythonProjectionContext,
    ) -> String {
        let input = py_collection_input_type(typ, context);
        if self.string_key(typ, CollectionInputRole::Key) {
            format!("str | {}", super::type_helpers::unquoted(&input))
        } else {
            input
        }
    }
}

fn is_json_value(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Interface {
            namespace,
            name,
            iid,
        } if namespace == "Windows.Data.Json"
            && name == "IJsonValue"
            && iid.eq_ignore_ascii_case("a3219ecb-f0b3-4dcd-beee-19d48cd3ed1e")
    )
}

pub(crate) fn non_null_json_input(
    role: CollectionInputRole,
    typ: &TypeMeta,
) -> Option<NonNullJsonCollection> {
    let element = match typ {
        TypeMeta::Array(element) => element.as_ref(),
        element => element,
    };
    if !is_json_value(element) {
        return None;
    }
    match role {
        CollectionInputRole::Element => Some(JSON_ARRAY),
        CollectionInputRole::Value => Some(JSON_OBJECT),
        CollectionInputRole::Key => None,
    }
}

pub(crate) fn non_null_json_collection(
    kind: CollectionKind,
    args: &[TypeMeta],
) -> Option<NonNullJsonCollection> {
    match (kind, args) {
        (CollectionKind::MutableSequence, [value]) if is_json_value(value) => Some(JSON_ARRAY),
        (CollectionKind::MutableMapping, [TypeMeta::String, value]) if is_json_value(value) => {
            Some(JSON_OBJECT)
        }
        _ => None,
    }
}

pub(crate) fn stock_json_class_contract(class: &ClassMeta) -> Option<NonNullJsonCollection> {
    let iface = class_interface(class)?;
    let contract = non_null_json_collection(interface_kind(iface)?, &iface.generic_args)?;
    (class.full_name == contract.class_name).then_some(contract)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CollectionKind {
    Iterable,
    Iterator,
    Sequence,
    MutableSequence,
    Mapping,
    MutableMapping,
    KeyValuePair,
}

pub(crate) fn kind_from_piid(piid: &str) -> Option<CollectionKind> {
    match piid {
        IITERABLE_PIID => Some(CollectionKind::Iterable),
        IITERATOR_PIID => Some(CollectionKind::Iterator),
        IVECTOR_PIID => Some(CollectionKind::MutableSequence),
        IOBSERVABLE_VECTOR_PIID => Some(CollectionKind::MutableSequence),
        IVECTOR_VIEW_PIID => Some(CollectionKind::Sequence),
        IMAP_PIID => Some(CollectionKind::MutableMapping),
        IMAP_VIEW_PIID => Some(CollectionKind::Mapping),
        IKEY_VALUE_PAIR_PIID => Some(CollectionKind::KeyValuePair),
        _ => None,
    }
}

pub(crate) fn interface_kind(iface: &InterfaceMeta) -> Option<CollectionKind> {
    iface.generic_piid.as_deref().and_then(kind_from_piid)
}

pub(crate) fn is_property_set(iface: &InterfaceMeta) -> bool {
    iface.generic_piid.is_none()
        && iface.namespace == WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
        && iface.iid.eq_ignore_ascii_case(IPROPERTY_SET_IID)
}

pub(crate) fn is_property_set_type(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Interface { namespace, iid, .. }
            if namespace == WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
                && iid.eq_ignore_ascii_case(IPROPERTY_SET_IID)
    )
}

pub(crate) fn is_observable_map_type(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Parameterized { namespace, piid, args, .. }
            if namespace == WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
                && piid.eq_ignore_ascii_case(IOBSERVABLE_MAP_PIID)
                && args.len() == 2
    )
}

pub(crate) fn is_iproperty_value(iface: &InterfaceMeta) -> bool {
    iface.generic_piid.is_none()
        && iface.namespace == "Windows.Foundation"
        && iface.name == "IPropertyValue"
        && iface.iid.eq_ignore_ascii_case(IPROPERTY_VALUE_IID)
}

pub(crate) fn projected_collection_args(iface: &InterfaceMeta) -> std::borrow::Cow<'_, [TypeMeta]> {
    if is_property_set(iface) {
        std::borrow::Cow::Owned(vec![TypeMeta::String, TypeMeta::Object])
    } else {
        std::borrow::Cow::Borrowed(&iface.generic_args)
    }
}

/// Collection protocol of an interface's own Python projection. An
/// `IObservableMap<K, V>` projection extends its `IMap<K, V>` companion, and
/// `IPropertySet` extends `IObservableMap<String, Object>`.
pub(crate) fn projected_interface_kind(iface: &InterfaceMeta) -> Option<CollectionKind> {
    interface_kind(iface)
        .or_else(|| observable_map_identity(iface).map(|_| CollectionKind::MutableMapping))
        .or_else(|| is_property_set(iface).then_some(CollectionKind::MutableMapping))
}

pub(crate) fn class_interface(class: &ClassMeta) -> Option<&InterfaceMeta> {
    class
        .default_interface
        .iter()
        .chain(class.required_interfaces.iter())
        .filter_map(|iface| interface_kind(iface).map(|kind| (collection_rank(kind), iface)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, iface)| iface)
}

fn collection_rank(kind: CollectionKind) -> u8 {
    match kind {
        CollectionKind::MutableMapping => 0,
        CollectionKind::Mapping => 1,
        CollectionKind::MutableSequence => 2,
        CollectionKind::Sequence => 3,
        CollectionKind::Iterator => 4,
        CollectionKind::Iterable => 5,
        CollectionKind::KeyValuePair => 6,
    }
}

pub(crate) fn type_kind(typ: &TypeMeta) -> Option<CollectionKind> {
    match typ {
        TypeMeta::Parameterized { piid, .. } => kind_from_piid(piid),
        _ => None,
    }
}

pub(crate) fn runtime_mixin(kind: CollectionKind) -> Option<&'static str> {
    match kind {
        CollectionKind::Iterable => Some("_WinRTIterableMixin"),
        CollectionKind::Iterator => Some("_WinRTIteratorMixin"),
        CollectionKind::Sequence => Some("_WinRTSequenceMixin"),
        CollectionKind::MutableSequence => Some("_WinRTMutableSequenceMixin"),
        CollectionKind::Mapping => Some("_WinRTMappingMixin"),
        CollectionKind::MutableMapping => Some("_WinRTMutableMappingMixin"),
        CollectionKind::KeyValuePair => None,
    }
}

pub(crate) fn abc_name(kind: CollectionKind) -> Option<&'static str> {
    match kind {
        CollectionKind::Iterable => Some("Iterable"),
        CollectionKind::Iterator => Some("Iterator"),
        CollectionKind::Sequence => Some("Sequence"),
        CollectionKind::MutableSequence => Some("MutableSequence"),
        CollectionKind::Mapping => Some("Mapping"),
        CollectionKind::MutableMapping => Some("MutableMapping"),
        CollectionKind::KeyValuePair => None,
    }
}

pub(crate) fn map_iterable_identity(args: &[TypeMeta]) -> Option<TypeIdentity> {
    if args.len() != 2 {
        return None;
    }
    let pair = TypeIdentity::closed_generic(
        TypeIdentityKind::Interface,
        WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
        "IKeyValuePair",
        args.iter().map(TypeMeta::type_identity),
    );
    Some(TypeIdentity::closed_generic(
        TypeIdentityKind::Interface,
        WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
        "IIterable",
        [pair],
    ))
}

pub(crate) fn observable_vector_identity(iface: &InterfaceMeta) -> Option<TypeIdentity> {
    (iface.generic_piid.as_deref() == Some(IOBSERVABLE_VECTOR_PIID)
        && iface.generic_args.len() == 1)
        .then(|| {
            TypeIdentity::closed_generic(
                TypeIdentityKind::Interface,
                WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                "IVector",
                iface.generic_args.iter().map(TypeMeta::type_identity),
            )
        })
}

/// The mutable `IMap<K, V>` an `IObservableMap<K, V>` projection extends.
pub(crate) fn observable_map_identity(iface: &InterfaceMeta) -> Option<TypeIdentity> {
    (iface.generic_piid.as_deref() == Some(IOBSERVABLE_MAP_PIID) && iface.generic_args.len() == 2)
        .then(|| {
            TypeIdentity::closed_generic(
                TypeIdentityKind::Interface,
                WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                "IMap",
                iface.generic_args.iter().map(TypeMeta::type_identity),
            )
        })
}

/// The `IObservableMap<String, Object>` companion an `IPropertySet` projection extends.
pub(crate) fn property_set_observable_map_identity(iface: &InterfaceMeta) -> Option<TypeIdentity> {
    is_property_set(iface).then(|| {
        TypeIdentity::closed_generic(
            TypeIdentityKind::Interface,
            WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
            "IObservableMap",
            [
                TypeMeta::String.type_identity(),
                TypeMeta::Object.type_identity(),
            ],
        )
    })
}

/// The mutable `IMap<String, Object>` dispatch target of `IPropertySet`.
pub(crate) fn property_set_map_identity(iface: &InterfaceMeta) -> Option<TypeIdentity> {
    is_property_set(iface).then(|| {
        TypeIdentity::closed_generic(
            TypeIdentityKind::Interface,
            WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
            "IMap",
            [
                TypeMeta::String.type_identity(),
                TypeMeta::Object.type_identity(),
            ],
        )
    })
}

/// Companion `IMap<K, V>` identity used for `_dynwinrt_map_dispatch` on
/// interfaces that inherit a mutable map (`IObservableMap`, `IPropertySet`).
pub(crate) fn map_dispatch_companion_identity(iface: &InterfaceMeta) -> Option<TypeIdentity> {
    observable_map_identity(iface).or_else(|| property_set_map_identity(iface))
}

/// Observable collections extend their mutable companion in Python, so an
/// event sender still behaves as a sequence or mapping.
pub(crate) fn observable_collection_identity(iface: &InterfaceMeta) -> Option<TypeIdentity> {
    observable_vector_identity(iface).or_else(|| observable_map_identity(iface))
}

pub(crate) fn is_mapping_input(kind: CollectionKind, args: &[TypeMeta]) -> bool {
    matches!(
        kind,
        CollectionKind::Mapping | CollectionKind::MutableMapping
    ) || (kind == CollectionKind::Iterable
        && args.len() == 1
        && matches!(
            &args[0],
            TypeMeta::Parameterized { piid, .. } if piid == IKEY_VALUE_PAIR_PIID
        ))
}

/// Module scope lets type checkers bind defaults and get_type_hints resolve them.
pub(super) fn protocol_helper_typevars(
    helpers: &CollectionHelperPlan,
    context: &PythonProjectionContext,
    input_contract: CollectionInputContract,
) -> String {
    if input_contract != CollectionInputContract::ResourceDictionary
        || !(helpers.get || helpers.pop)
    {
        return String::new();
    }
    let default = context.support_symbol_reference(PythonSupportSymbol::MappingDefault);
    format!("\n{default} = TypeVar('{default}')\n")
}

/// Bulk helpers write the same inputs as item assignment, but return only the
/// read projection (or Self), never the caller's unconverted input.
pub(super) fn protocol_helper_methods(
    iface: &InterfaceMeta,
    helpers: &CollectionHelperPlan,
    owner_name: &str,
    context: &PythonProjectionContext,
    surface: AnnotationSurface,
    input_contract: CollectionInputContract,
    indent_spaces: usize,
) -> String {
    let indent = " ".repeat(indent_spaces);
    let input = |typ| {
        if input_contract.is_non_null_json() {
            py_param_type_safe(typ, context)
        } else {
            py_collection_input_type(typ, context)
        }
    };
    let is_stub = surface == AnnotationSurface::Stub;
    let collection_args = projected_collection_args(iface);
    match (projected_interface_kind(iface), collection_args.as_ref()) {
        (Some(CollectionKind::MutableSequence), [element]) => {
            let element = input(element);
            let mut result = String::new();
            if helpers.extend {
                result.push_str(&if is_stub {
                    format!("{indent}def extend(self, values: Iterable[{element}]) -> None: ...\n")
                } else {
                    format!(
                        "\n{indent}def extend(self, values: Iterable[{element}]) -> None:\n\
                         {indent}    super().extend(values)\n"
                    )
                });
            }
            if helpers.iadd {
                result.push_str(&if is_stub {
                    format!(
                        "{indent}def __iadd__(self, values: Iterable[{element}]) -> Self: ...\n"
                    )
                } else {
                    format!(
                        "\n{indent}def __iadd__(self, values: Iterable[{element}]) -> Self:\n\
                         {indent}    self.extend(values)\n\
                         {indent}    return self\n"
                    )
                });
            }
            result
        }
        (Some(CollectionKind::MutableMapping), [key, value]) => {
            let key_input = input_contract.key_input_type(key, context);
            let value_input = input(value);
            let value_read = if input_contract.is_non_null_json() {
                py_param_type_safe(value, context)
            } else {
                py_collection_item_type(value, ElementContainer::Mutable, surface, context)
            };
            let supports = context.support_symbol_reference(PythonSupportSymbol::MappingInput);
            let key_variable = context.support_symbol_reference(PythonSupportSymbol::MappingKey);
            let key_reference = if is_stub {
                key_variable.to_string()
            } else {
                format!("{owner_name}.{key_variable}")
            };
            let key_bound = serde_json::to_string(super::type_helpers::unquoted(&key_input))
                .expect("serialize a Python type annotation");
            let mapping = format!("{supports}[{key_reference}, {value_input}]");
            let pairs = format!("Iterable[tuple[{key_input}, {value_input}]]");
            let accepts_kwargs =
                matches!(key, TypeMeta::String | TypeMeta::Char16 | TypeMeta::Object)
                    || input_contract.string_key(key, CollectionInputRole::Key);
            let mut result = String::new();
            if helpers.update {
                if accepts_kwargs {
                    result.push_str(&format!(
                        "\n{indent}{key_variable} = TypeVar('{key_variable}', bound={key_bound})\n\
                         \n{indent}@overload\n\
                         {indent}def update(self, other: {mapping}, /, **kwargs: {value_input}) -> None: ...\n\
                         {indent}@overload\n\
                         {indent}def update(self, other: {pairs}, /, **kwargs: {value_input}) -> None: ...\n\
                         {indent}@overload\n\
                         {indent}def update(self, **kwargs: {value_input}) -> None: ...\n"
                    ));
                } else {
                    result.push_str(&format!(
                        "\n{indent}{key_variable} = TypeVar('{key_variable}', bound={key_bound})\n\
                         \n{indent}@overload\n\
                         {indent}def update(self, other: {mapping}, /) -> None: ...\n\
                         {indent}@overload\n\
                         {indent}def update(self, other: {pairs} = (), /) -> None: ...\n"
                    ));
                }
                if !is_stub {
                    // Keep runtime kwargs handling, including partial updates, in
                    // the existing checked mixin even for non-string key types.
                    result.push_str(&format!(
                        "{indent}def update(self, other: {mapping} | {pairs} = (), /, **kwargs: {value_input}) -> None:\n\
                         {indent}    super().update(other, **kwargs)\n"
                    ));
                }
            }
            let nullable = may_project_none(value) && !input_contract.is_non_null_json();
            if helpers.setdefault && is_stub {
                let default = if nullable { " = None" } else { "" };
                let ignore = if nullable {
                    "  # type: ignore[override, unused-ignore]"
                } else {
                    ""
                };
                result.push_str(&format!(
                    "\n{indent}def setdefault(self, key: {key_input}, default: {value_input}{default}) -> {value_read}: ...{ignore}\n"
                ));
            } else if helpers.setdefault {
                if !nullable {
                    result.push_str(&format!(
                            "\n{indent}@overload\n\
                             {indent}def setdefault(self, key: {key_input}, default: {value_input}, /) -> {value_read}: ...\n\
                             {indent}@overload\n\
                             {indent}def setdefault(self, key: {key_input}, *, default: {value_input}) -> {value_read}: ...\n"
                        ));
                }
                let default_input = py_optional_type(value_input.clone());
                let ignore = if nullable {
                    "  # type: ignore[override, unused-ignore]"
                } else {
                    ""
                };
                // An omitted/invalid default is still ignored for an existing
                // key. The overloads constrain values that may be inserted.
                result.push_str(&format!(
                        "\n{indent}def setdefault(self, key: {key_input}, default: {default_input} = None) -> {value_read}:{ignore}\n\
                         {indent}    return super().setdefault(key, default)\n"
                    ));
            }
            if input_contract.string_key(key, CollectionInputRole::Key) {
                if helpers.getitem && !is_stub {
                    if context.raw_object_returns() {
                        result.push_str(&format!(
                            "\n{indent}def __getitem__(self, key: {key_input}) -> {value_read}:\n\
                             {indent}    value = super().__getitem__(key)\n\
                             {indent}    if value is None or isinstance(value, DynWinRTValue):\n\
                             {indent}        return value\n\
                             {indent}    raise TypeError('ResourceDictionary Object results must remain raw DynWinRTValue objects')\n"
                        ));
                    } else {
                        result.push_str(&format!(
                            "\n{indent}def __getitem__(self, key: {key_input}) -> {value_read}:\n\
                             {indent}    return super().__getitem__(key)\n"
                        ));
                    }
                }
                if helpers.setitem && !is_stub {
                    result.push_str(&format!(
                        "\n{indent}def __setitem__(self, key: {key_input}, value: {value_input}) -> None:\n\
                         {indent}    super().__setitem__(key, value)\n"
                    ));
                }
                if helpers.delitem && !is_stub {
                    result.push_str(&format!(
                        "\n{indent}def __delitem__(self, key: {key_input}) -> None:\n\
                         {indent}    super().__delitem__(key)\n"
                    ));
                }
                if helpers.get || helpers.pop {
                    let default_variable =
                        context.support_symbol_reference(PythonSupportSymbol::MappingDefault);
                    for (name, enabled) in [("get", helpers.get), ("pop", helpers.pop)] {
                        if !enabled {
                            continue;
                        }
                        let pyright_ignore = if is_stub {
                            "  # pyright: ignore[reportIncompatibleMethodOverride]"
                        } else {
                            ""
                        };
                        result.push_str(&format!(
                            "\n{indent}@overload\n\
                             {indent}def {name}(self, key: {key_input}) -> {value_read}: ...\n\
                             {indent}@overload\n\
                             {indent}def {name}(self, key: {key_input}, default: {default_variable}) -> {value_read} | {default_variable}: ...{pyright_ignore}\n"
                        ));
                        if !is_stub {
                            result.push_str(&format!(
                                "{indent}def {name}(self, key: {key_input}, *args: object, **kwargs: object) -> object:  # pyright: ignore[reportIncompatibleMethodOverride]\n\
                                 {indent}    return super().{name}(key, *args, **kwargs)\n"
                            ));
                        }
                    }
                }
            }
            result
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_keys_require_the_full_class_identity_and_object_map_contract() {
        let resource = |namespace: &str| ClassMeta {
            namespace: namespace.into(),
            name: "ResourceDictionary".into(),
            full_name: format!("{namespace}.ResourceDictionary"),
            default_interface: Some(InterfaceMeta {
                namespace: WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
                generic_piid: Some(IMAP_PIID.into()),
                generic_args: vec![TypeMeta::Object, TypeMeta::Object],
                ..Default::default()
            }),
            ..Default::default()
        };
        for namespace in ["Microsoft.UI.Xaml", "Windows.UI.Xaml"] {
            let class = resource(namespace);
            let contract = CollectionInputContract::for_class(&class);
            assert_eq!(contract, CollectionInputContract::ResourceDictionary);
            assert!(contract.string_key(&TypeMeta::Object, CollectionInputRole::Key));
            assert!(!contract.string_key(&TypeMeta::Object, CollectionInputRole::Value));
            assert!(!contract.string_key(&TypeMeta::Object, CollectionInputRole::Element));
            assert!(!contract.string_key(&TypeMeta::String, CollectionInputRole::Key));

            let base = crate::types::TypeRef {
                namespace: namespace.into(),
                name: "ResourceDictionary".into(),
                kind: TypeKind::Class,
            };
            let mut derived = ClassMeta {
                namespace: "Contoso".into(),
                name: "DerivedResources".into(),
                full_name: "Contoso.DerivedResources".into(),
                base_class: Some(base.clone()),
                default_interface: Some(InterfaceMeta {
                    namespace: "Contoso".into(),
                    name: "IDerivedResources".into(),
                    ..Default::default()
                }),
                required_interfaces: vec![class.default_interface.unwrap()],
                ..Default::default()
            };
            assert_eq!(
                CollectionInputContract::for_class(&derived),
                CollectionInputContract::ResourceDictionary
            );
            derived.base_class = Some(crate::types::TypeRef {
                namespace: "Contoso".into(),
                name: "IntermediateResources".into(),
                kind: TypeKind::Class,
            });
            assert_eq!(
                CollectionInputContract::for_class(&derived),
                CollectionInputContract::General
            );
            derived.ancestor_classes.push(base);
            assert_eq!(
                CollectionInputContract::for_class(&derived),
                CollectionInputContract::ResourceDictionary
            );
            derived.required_interfaces[0].generic_args[0] = TypeMeta::String;
            assert_eq!(
                CollectionInputContract::for_class(&derived),
                CollectionInputContract::General
            );
        }
        let mut controls = vec![resource("Contoso")];
        let mut wrong_full_name = resource("Microsoft.UI.Xaml");
        wrong_full_name.full_name = "Contoso.ResourceDictionary".into();
        controls.push(wrong_full_name);
        let mut wrong_class = resource("Microsoft.UI.Xaml");
        wrong_class.name = "Other".into();
        wrong_class.full_name = "Microsoft.UI.Xaml.Other".into();
        controls.push(wrong_class);
        for (namespace, piid, args) in [
            (
                "Contoso",
                IMAP_PIID,
                vec![TypeMeta::Object, TypeMeta::Object],
            ),
            (
                WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                IMAP_VIEW_PIID,
                vec![TypeMeta::Object, TypeMeta::Object],
            ),
            (
                WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                IMAP_PIID,
                vec![TypeMeta::String, TypeMeta::Object],
            ),
            (
                WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                IMAP_PIID,
                vec![TypeMeta::Object, TypeMeta::String],
            ),
        ] {
            let mut class = resource("Microsoft.UI.Xaml");
            let iface = class.default_interface.as_mut().unwrap();
            iface.namespace = namespace.into();
            iface.generic_piid = Some(piid.into());
            iface.generic_args = args;
            controls.push(class);
        }
        for class in controls {
            assert_eq!(
                CollectionInputContract::for_class(&class),
                CollectionInputContract::General
            );
        }
    }

    #[test]
    fn mapping_default_typevars_are_module_scoped_and_collision_aware() {
        let peer = TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "_MapDefaultT".into(),
            default_interface: None,
        };
        let interface = InterfaceMeta {
            namespace: WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
            generic_piid: Some(IMAP_PIID.into()),
            generic_args: vec![TypeMeta::Object, TypeMeta::Object],
            methods: vec![crate::meta::MethodMeta {
                return_type: Some(peer.clone()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let class = ClassMeta {
            namespace: "Microsoft.UI.Xaml".into(),
            name: "ResourceDictionary".into(),
            full_name: "Microsoft.UI.Xaml.ResourceDictionary".into(),
            default_interface: Some(interface.clone()),
            ..Default::default()
        };
        let context = PythonProjectionContext::standalone([
            TypeIdentity::named(TypeIdentityKind::Class, &class.namespace, &class.name),
            peer.type_identity(),
        ])
        .unwrap();
        let local = context.for_class_module(&class, &[]);
        let symbol = local.support_symbol_reference(PythonSupportSymbol::MappingDefault);
        assert_ne!(symbol, "_MapDefaultT");
        let helpers = CollectionHelperPlan {
            get: true,
            pop: true,
            ..Default::default()
        };
        let contract = CollectionInputContract::ResourceDictionary;
        assert_eq!(
            protocol_helper_typevars(&helpers, &local, contract),
            format!("\n{symbol} = TypeVar('{symbol}')\n")
        );
        assert!(
            protocol_helper_typevars(&helpers, &local, CollectionInputContract::General).is_empty()
        );
        for surface in [AnnotationSurface::Runtime, AnnotationSurface::Stub] {
            let methods = protocol_helper_methods(
                &interface,
                &helpers,
                &class.name,
                &local,
                surface,
                contract,
                4,
            );
            assert!(methods.contains(&format!("default: {symbol}")));
            assert!(!methods.contains(&format!("{}.{symbol}", class.name)));
            assert!(!methods.contains("TypeVar("));
        }
    }

    #[test]
    fn json_null_contract_needs_the_exact_element_iid_and_native_class() {
        let json_value = TypeMeta::Interface {
            namespace: "Windows.Data.Json".into(),
            name: "IJsonValue".into(),
            iid: "a3219ecb-f0b3-4dcd-beee-19d48cd3ed1e".into(),
        };
        assert_eq!(
            non_null_json_input(CollectionInputRole::Element, &json_value)
                .unwrap()
                .class_name,
            "Windows.Data.Json.JsonArray"
        );
        assert_eq!(
            non_null_json_input(
                CollectionInputRole::Value,
                &TypeMeta::Array(Box::new(json_value.clone()))
            )
            .unwrap()
            .class_name,
            "Windows.Data.Json.JsonObject"
        );
        assert!(non_null_json_input(CollectionInputRole::Key, &json_value).is_none());
        assert!(
            non_null_json_collection(
                CollectionKind::MutableMapping,
                &[TypeMeta::String, json_value.clone()]
            )
            .is_some()
        );

        let iface = InterfaceMeta {
            generic_piid: Some(IVECTOR_PIID.into()),
            generic_args: vec![json_value.clone()],
            ..Default::default()
        };
        let custom = ClassMeta {
            full_name: "Contoso.CustomJsonVector".into(),
            default_interface: Some(iface.clone()),
            ..Default::default()
        };
        assert!(stock_json_class_contract(&custom).is_none());
        assert!(
            stock_json_class_contract(&ClassMeta {
                full_name: JSON_ARRAY.class_name.into(),
                default_interface: Some(iface),
                ..Default::default()
            })
            .is_some()
        );

        let TypeMeta::Interface {
            namespace,
            name,
            iid: _,
        } = json_value
        else {
            unreachable!()
        };
        let wrong_iid = TypeMeta::Interface {
            namespace,
            name,
            iid: "00000000-0000-0000-0000-000000000000".into(),
        };
        assert!(non_null_json_input(CollectionInputRole::Element, &wrong_iid).is_none());
        assert!(non_null_json_collection(CollectionKind::MutableSequence, &[wrong_iid]).is_none());
        assert!(non_null_json_input(CollectionInputRole::Value, &TypeMeta::Object).is_none());
    }

    #[test]
    fn map_piids_project_to_python_mapping_protocols() {
        assert_eq!(
            kind_from_piid(IMAP_VIEW_PIID),
            Some(CollectionKind::Mapping)
        );
        assert_eq!(
            runtime_mixin(CollectionKind::Mapping),
            Some("_WinRTMappingMixin")
        );
        assert_eq!(abc_name(CollectionKind::Mapping), Some("Mapping"));

        assert_eq!(
            kind_from_piid(IMAP_PIID),
            Some(CollectionKind::MutableMapping)
        );
        assert_eq!(
            runtime_mixin(CollectionKind::MutableMapping),
            Some("_WinRTMutableMappingMixin")
        );
        assert_eq!(
            abc_name(CollectionKind::MutableMapping),
            Some("MutableMapping")
        );
    }
}
