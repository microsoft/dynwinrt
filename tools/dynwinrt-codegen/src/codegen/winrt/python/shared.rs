// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared Python codegen helpers used by both `python` (implementation) and
//! `python_stub` (.pyi stub) emitters.

use std::collections::HashSet;

use crate::codegen::winrt::shared::imports::{
    collect_iface_type_imports_except, collect_used_generic_identities_from_methods,
};
use crate::codegen::winrt::shared::structs::collect_used_structs_from_iface;
use crate::meta::{InterfaceMeta, MethodMeta};
use crate::types::{TypeIdentity, TypeIdentityKind, TypeKind, TypeMeta, TypeRef};

use super::member_plan::interface_instance_interfaces;
use super::naming::{PythonProjectionContext, PythonSupportSymbol};

pub(crate) fn collect_python_iface_used_structs(iface: &InterfaceMeta) -> Vec<TypeMeta> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for source in interface_instance_interfaces(iface) {
        for s in collect_used_structs_from_iface(source) {
            if let TypeMeta::Struct {
                namespace, name, ..
            } = &s
            {
                if seen.insert(format!("{namespace}.{name}")) {
                    result.push(s);
                }
            }
        }
    }
    result
}

pub(crate) fn collect_python_iface_type_imports_by_identity(
    iface: &InterfaceMeta,
) -> HashSet<TypeRef> {
    let self_identity = iface.type_identity();
    let mut imports = HashSet::new();
    for source in interface_instance_interfaces(iface) {
        imports.extend(collect_iface_type_imports_except(source, ""));
    }
    imports.retain(|reference| {
        let kind = match reference.kind {
            TypeKind::Class => TypeIdentityKind::Class,
            TypeKind::Enum => TypeIdentityKind::Enum,
            TypeKind::Interface => TypeIdentityKind::Interface,
        };
        TypeIdentity::named(kind, &reference.namespace, &reference.name) != self_identity
    });
    imports
}

pub(crate) fn collect_python_iface_generic_identities(iface: &InterfaceMeta) -> Vec<TypeIdentity> {
    let mut identities = Vec::new();
    for source in interface_instance_interfaces(iface) {
        identities.extend(collect_used_generic_identities_from_methods(
            &source.methods,
        ));
        for delegate in &source.implementation_metadata.delegates {
            identities.extend(collect_used_generic_identities_from_methods(
                std::slice::from_ref(&delegate.invoke),
            ));
        }
    }
    identities.sort();
    identities.dedup();
    identities
}

pub(crate) fn collect_python_iface_all_methods(iface: &InterfaceMeta) -> Vec<MethodMeta> {
    interface_instance_interfaces(iface)
        .into_iter()
        .flat_map(|source| source.methods.iter().cloned())
        .collect()
}

pub(crate) fn py_deprecated_decorator(
    context: &PythonProjectionContext,
    indent: &str,
    deprecated: Option<&str>,
    stacklevel: Option<u8>,
) -> String {
    let Some(message) = deprecated else {
        return String::new();
    };
    let sym = context.support_symbol_reference(PythonSupportSymbol::Deprecated);
    let escaped = serde_json::to_string(message).expect("serialize deprecation message");
    match stacklevel {
        Some(level) => format!("{indent}@{sym}({escaped}, stacklevel={level})\n"),
        None => format!("{indent}@{sym}({escaped})\n"),
    }
}

pub(super) const ICLOSABLE_IID: &str = "30d5a829-7fa4-4026-83bb-d75bae4ea99e";

pub(super) fn is_closable(interface: &InterfaceMeta) -> bool {
    interface.generic_piid.is_none() && interface.iid.eq_ignore_ascii_case(ICLOSABLE_IID)
}

pub(super) fn requires_closable(interface: &InterfaceMeta) -> bool {
    if interface.implementation_metadata.is_generic_definition
        || interface.is_delegate()
        || (interface.iid.is_empty() && interface.generic_piid.is_none())
    {
        return false;
    }
    is_closable(interface)
        || interface
            .base_interfaces
            .iter()
            // The parser records the substituted, transitive WinMD requirements here.
            .chain(&interface.implementation_metadata.required_interfaces)
            .any(|typ| {
                matches!(typ, TypeMeta::Interface { iid, .. } if iid.eq_ignore_ascii_case(ICLOSABLE_IID))
            })
}

pub(super) const CLOSE_STUB: &str = "    def close(self) -> None: ...\n";
pub(super) const CONTEXT_MANAGER_STUB: &str = "\
    \x20   def __enter__(self) -> Self: ...\n\
    \x20   def __exit__(self, exc_type: object, exc_value: object, traceback: object) -> Literal[False]: ...\n";

pub(super) const NATIVE_OBJECT_PROTOCOL_STUB: &str = "

class _DynWinRTObject(Protocol):
    @property
    def _obj(self) -> DynWinRTValue: ...


class _WinRTBoxableValue(Protocol):
    @property
    def property_type(self) -> IntEnum: ...


_DynWinRTObjectReturn = DynWinRTValue | _DynWinRTObject | None
_DynWinRTObjectInput = (
    DynWinRTValue
    | _DynWinRTObject
    | str
    | bool
    | UUID
    | WinGUID
    | datetime
    | timedelta
    | bytes
    | bytearray
    | memoryview
    | _WinRTBoxableValue
    | None
)
";

pub(super) const NATIVE_OBJECT_PROTOCOL_RUNTIME: &str = "

class _DynWinRTObject(Protocol):
    @property
    def _obj(self) -> DynWinRTValue: ...


class _WinRTBoxableValue(Protocol):
    @property
    def property_type(self) -> IntEnum: ...


if TYPE_CHECKING or (isinstance(DynWinRTValue, type) and isinstance(WinGUID, type)):
    _DynWinRTObjectReturn = DynWinRTValue | _DynWinRTObject | None
    _DynWinRTObjectInput = (
        DynWinRTValue
        | _DynWinRTObject
        | str
        | bool
        | UUID
        | WinGUID
        | datetime
        | timedelta
        | bytes
        | bytearray
        | memoryview
        | _WinRTBoxableValue
        | None
    )
else:
    _DynWinRTObjectReturn = object
    _DynWinRTObjectInput = object
";

pub(super) const MAPPING_INPUT_PROTOCOL: &str = "
_MapKeyT = TypeVar('_MapKeyT')
_MapKeyT_co = TypeVar('_MapKeyT_co', covariant=True)
_MapValueT_co = TypeVar('_MapValueT_co', covariant=True)


class _SupportsKeysAndGetItem(Protocol[_MapKeyT, _MapValueT_co]):
    def keys(self) -> Iterable[_MapKeyT]: ...
    def __getitem__(self, key: _MapKeyT, /) -> _MapValueT_co: ...


class _DynWinRTMapping(Protocol[_MapKeyT_co, _MapValueT_co]):
    def __len__(self) -> int: ...
    def __iter__(self) -> Iterator[_MapKeyT_co]: ...
    def items(self) -> Iterable[tuple[_MapKeyT_co, _MapValueT_co]]: ...
";

/// Reorder methods so that property getters always come before their matching setters.
/// Python requires `@property` to appear before `@prop.setter`.
pub(crate) fn reorder_getters_before_setters(methods: &[MethodMeta]) -> Vec<&MethodMeta> {
    let mut getters: Vec<&MethodMeta> = Vec::new();
    let mut setters: Vec<&MethodMeta> = Vec::new();
    let mut others: Vec<&MethodMeta> = Vec::new();
    for m in methods {
        if m.is_property_getter {
            getters.push(m);
        } else if m.is_property_setter {
            setters.push(m);
        } else {
            others.push(m);
        }
    }
    let mut result = Vec::with_capacity(methods.len());
    for g in &getters {
        result.push(*g);
        let getter_prop = g.name.strip_prefix("get_").unwrap_or(&g.name);
        if let Some(pos) = setters
            .iter()
            .position(|s| s.name.strip_prefix("put_").unwrap_or(&s.name) == getter_prop)
        {
            result.push(setters.remove(pos));
        }
    }
    result.extend(setters);
    result.extend(others);
    result
}
