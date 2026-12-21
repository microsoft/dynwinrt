// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::Path;

use windows_metadata::{AsRow, HasAttributes, reader};

use crate::types::{EnumMember, TypeIdentity, TypeIdentityKind, TypeKind, TypeMeta, TypeRef};

mod raw_signature;

pub const WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE: &str = "Windows.Foundation.Collections";
pub const PIID_IVECTOR: &str = "913337e9-11a1-4345-a3a2-4e7f956e222d";
pub const PIID_IOBSERVABLE_VECTOR: &str = "5917eb53-50b4-4a0d-b309-65862b3f1dbc";
pub const PIID_IMAP: &str = "3c2925fe-8519-45c1-aa79-197b6718c1c1";
pub const PIID_IOBSERVABLE_MAP: &str = "65df2bf5-bf39-41b5-aebc-5a9d865e472b";
pub const IID_IPROPERTY_SET: &str = "8a43ed9f-f4e6-4421-acf9-1dab2986820c";

/// Direction of a method parameter at the ABI level.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamDirection {
    In,
    Out,
    /// FillArray: caller allocates buffer, callee fills it.
    OutFill,
}

/// A single method parameter.
#[derive(Debug, Clone)]
pub struct ParamMeta {
    pub name: String,
    pub typ: TypeMeta,
    pub direction: ParamDirection,
}

/// A method on a WinRT interface.
#[derive(Debug, Clone, Default)]
pub struct MethodMeta {
    pub name: String,
    pub vtable_index: usize,
    pub params: Vec<ParamMeta>,
    pub return_type: Option<TypeMeta>,
    pub is_property_getter: bool,
    pub is_property_setter: bool,
    pub is_event_add: bool,
    pub is_event_remove: bool,
    /// Original CLR method name before any OverloadAttribute rename.
    /// Used for XML doc lookup (`.xml` keys the CLR name, not the renamed name).
    pub raw_name: String,
    /// CLR-style signature key for overload disambiguation in XML doc:
    /// `(Type1,Type2)` or `()` for no-arg methods. Uses raw winmd parameter
    /// order (including out-params), with CLR type names like `System.String`.
    pub raw_signature_key: String,
    /// XML doc summary (populated from sibling .xml).
    pub doc: Option<String>,
    /// XML `<deprecated>` text.
    pub deprecated: Option<String>,
    /// Per-parameter doc, keyed by raw param name.
    pub param_docs: std::collections::HashMap<String, String>,
    /// XML `<returns>` text.
    pub returns_doc: Option<String>,
    /// The Windows SDK documentation says the result can be null: a method's
    /// return value (for asynchronous methods, the completed result) or a
    /// property's value. See `documented_nulls`.
    pub documented_null_result: bool,
    /// Set on the members that read elements of the
    /// `Windows.Foundation.Collections` interface declaring them.
    pub element_access: Option<ElementAccess>,
    /// Input parameters that represent collection elements, map keys, or map
    /// values. Python uses this to validate and wrap `None` at the collection
    /// boundary without changing general WinRT parameter conversion.
    pub collection_inputs: Vec<(usize, CollectionInputRole)>,
    /// Logical output indexes whose native contract permits a null reference
    /// independently of general result nullability. `IMapView.Split` uses this
    /// for its two optional map-view halves.
    pub contract_nullable_outputs: Vec<usize>,
    /// The final explicit output counts the fill buffer but stays in the result tuple.
    pub explicit_fill_count: bool,
}

impl MethodMeta {
    pub(crate) fn has_outputs(&self) -> bool {
        self.return_type.is_some()
            || self
                .params
                .iter()
                .any(|p| p.direction != ParamDirection::In)
    }
}

/// How a member reads the elements of the `Windows.Foundation.Collections`
/// interface declaring it: `GetAt`, `GetMany`, `Lookup`, `Current`, `Key` and
/// `Value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementAccess {
    /// `IIterator`, `IVectorView`, `IMapView` and `IKeyValuePair.Value`.
    ReadOnly,
    /// `IVector` and `IMap`, in which anyone can store null.
    Mutable,
    /// The key of an `IKeyValuePair`. Whether null is valid depends on the
    /// declared key ABI type.
    MapKey,
}

/// The role of an input parameter on a collection interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionInputRole {
    Element,
    Key,
    Value,
}

fn collection_element_access(
    namespace: &str,
    definition: &str,
    member: &str,
) -> Option<ElementAccess> {
    if namespace != WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE {
        return None;
    }
    let access = match (definition, member) {
        ("IKeyValuePair`2", "get_Key") => return Some(ElementAccess::MapKey),
        ("IKeyValuePair`2", "get_Value") => return Some(ElementAccess::ReadOnly),
        ("IIterator`1" | "IVectorView`1" | "IMapView`2", _) => ElementAccess::ReadOnly,
        ("IVector`1" | "IMap`2", _) => ElementAccess::Mutable,
        _ => return None,
    };
    matches!(
        member,
        "GetAt" | "GetMany" | "Lookup" | "get_Current" | "get_Key" | "get_Value"
    )
    .then_some(access)
}

fn collection_input_roles(
    namespace: &str,
    definition: &str,
    member: &str,
) -> Vec<(usize, CollectionInputRole)> {
    if (namespace, definition, member) == ("Windows.Data.Json", "IJsonObject", "SetNamedValue") {
        return vec![(1, CollectionInputRole::Value)];
    }
    if namespace != WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE {
        return Vec::new();
    }
    use CollectionInputRole::{Element, Key, Value};
    match (definition, member) {
        ("IVector`1" | "IVectorView`1", "IndexOf") => vec![(0, Element)],
        ("IVector`1", "SetAt" | "InsertAt") => vec![(1, Element)],
        ("IVector`1", "Append" | "ReplaceAll") => vec![(0, Element)],
        ("IMap`2" | "IMapView`2", "Lookup" | "HasKey") | ("IMap`2", "Remove") => vec![(0, Key)],
        ("IMap`2", "Insert") => vec![(0, Key), (1, Value)],
        _ => Vec::new(),
    }
}

fn collection_nullable_output_indices(
    namespace: &str,
    definition: &str,
    member: &str,
) -> Vec<usize> {
    if namespace == WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
        && definition == "IMapView`2"
        && member == "Split"
    {
        vec![0, 1]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod collection_contract_tests {
    use super::*;

    #[test]
    fn map_view_split_alone_has_two_optional_outputs() {
        assert_eq!(
            collection_nullable_output_indices(
                WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                "IMapView`2",
                "Split"
            ),
            vec![0, 1]
        );
        for (definition, member) in [
            ("IMapView`2", "Lookup"),
            ("IMap`2", "Split"),
            ("IVectorView`1", "Split"),
        ] {
            assert!(
                collection_nullable_output_indices(
                    WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                    definition,
                    member
                )
                .is_empty()
            );
        }
    }

    #[test]
    fn map_key_inputs_cover_mutable_and_view_operations() {
        for (definition, member) in [
            ("IMap`2", "Lookup"),
            ("IMap`2", "HasKey"),
            ("IMap`2", "Remove"),
            ("IMapView`2", "Lookup"),
            ("IMapView`2", "HasKey"),
        ] {
            assert_eq!(
                collection_input_roles(
                    WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                    definition,
                    member
                ),
                vec![(0, CollectionInputRole::Key)]
            );
        }
        assert_eq!(
            collection_input_roles(WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE, "IMap`2", "Insert"),
            vec![
                (0, CollectionInputRole::Key),
                (1, CollectionInputRole::Value)
            ]
        );
    }

    #[test]
    fn key_value_pair_key_and_value_have_distinct_element_contracts() {
        assert_eq!(
            collection_element_access(
                WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                "IKeyValuePair`2",
                "get_Key"
            ),
            Some(ElementAccess::MapKey)
        );
        assert_eq!(
            collection_element_access(
                WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                "IKeyValuePair`2",
                "get_Value"
            ),
            Some(ElementAccess::ReadOnly)
        );
    }
}

/// A WinRT interface with its methods.
#[derive(Debug, Clone, Default)]
pub struct InterfaceMeta {
    pub name: String,
    pub namespace: String,
    pub iid: String,
    /// Direct WinRT interface bases, excluding IInspectable/IUnknown.
    pub base_interfaces: Vec<TypeMeta>,
    /// Transitive required WinRT interfaces in BFS declaration order, excluding
    /// IInspectable/IUnknown (used for Python interface member flattening).
    pub required_interfaces: Vec<InterfaceMeta>,
    pub methods: Vec<MethodMeta>,
    /// For parameterized interfaces: the PIID (generic IID before instantiation).
    pub generic_piid: Option<String>,
    /// Metadata name of the generic definition before projection name mangling.
    pub generic_name: Option<String>,
    /// For parameterized interfaces: the type arguments used to instantiate.
    pub generic_args: Vec<TypeMeta>,
    /// Reverse-call evidence kept separate from the permissive outbound projection.
    pub implementation_metadata: InterfaceImplementationMetadata,
    /// XML doc summary (populated from sibling .xml).
    pub doc: Option<String>,
    /// XML `<deprecated>` text.
    pub deprecated: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct InterfaceImplementationMetadata {
    pub diagnostics: Vec<String>,
    pub required_interfaces: Vec<TypeMeta>,
    pub is_generic_definition: bool,
    pub delegates: Vec<ImplementationDelegateMeta>,
}

#[derive(Debug, Clone)]
pub struct ImplementationDelegateMeta {
    pub typ: TypeMeta,
    pub invoke: MethodMeta,
}

impl InterfaceMeta {
    pub fn is_delegate(&self) -> bool {
        self.methods.iter().any(|method| method.name == ".ctor")
            && self.methods.iter().any(|method| method.name == "Invoke")
    }

    pub fn type_identity(&self) -> TypeIdentity {
        let kind = if self.is_delegate() {
            TypeIdentityKind::Delegate
        } else {
            TypeIdentityKind::Interface
        };
        if self.generic_piid.is_some() {
            let generic_name = self
                .generic_name
                .as_deref()
                .unwrap_or_else(|| self.name.split('_').next().unwrap_or(self.name.as_str()));
            TypeIdentity::closed_generic(
                kind,
                self.namespace.clone(),
                generic_name,
                self.generic_args.iter().map(TypeMeta::type_identity),
            )
        } else {
            TypeIdentity::named(kind, self.namespace.clone(), self.name.clone())
        }
    }
}

fn same_interface_identity(left: &InterfaceMeta, right: &InterfaceMeta) -> bool {
    if left.namespace != right.namespace {
        return false;
    }
    match (&left.generic_piid, &right.generic_piid) {
        (Some(left_piid), Some(right_piid)) => {
            left_piid == right_piid && left.generic_args == right.generic_args
        }
        (None, None) if !left.iid.is_empty() || !right.iid.is_empty() => left.iid == right.iid,
        (None, None) => left.name == right.name,
        _ => false,
    }
}

fn push_unique_interface(interfaces: &mut Vec<InterfaceMeta>, interface: InterfaceMeta) {
    if !interfaces
        .iter()
        .any(|existing| same_interface_identity(existing, &interface))
    {
        interfaces.push(interface);
    }
}

/// How an interface relates to a RuntimeClass.
#[derive(Debug, Clone, PartialEq)]
pub enum InterfaceRole {
    Default,
    Factory,
    Static,
    Other,
}

/// The WinMD activation metadata that defines a runtime-class constructor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstructorKind {
    DefaultActivation,
    FactoryActivation,
    PublicComposition,
    ProtectedComposition,
}

/// A constructor declared by ActivatableAttribute or ComposableAttribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstructorMeta {
    pub kind: ConstructorKind,
    pub factory_interface: Option<TypeRef>,
}

impl ConstructorMeta {
    pub fn is_public(&self) -> bool {
        self.kind != ConstructorKind::ProtectedComposition
    }
}

/// A WinRT RuntimeClass with all its interfaces.
#[derive(Debug, Clone, Default)]
pub struct ClassMeta {
    pub name: String,
    pub namespace: String,
    pub full_name: String,
    /// Direct WinRT runtime-class base, excluding System.Object.
    pub base_class: Option<TypeRef>,
    /// Resolved WinMD ancestor classes, nearest first, excluding System.Object.
    pub ancestor_classes: Vec<TypeRef>,
    pub default_interface: Option<InterfaceMeta>,
    /// Supplemental interfaces, including parameterized and versioned interfaces.
    pub required_interfaces: Vec<InterfaceMeta>,
    /// Full transitive closure of implemented WinRT interface types (including
    /// 0-method composite interfaces like IRandomAccessStreamWithContentType
    /// and IPropertySet) for Python structural identity typing.
    pub implemented_interfaces: Vec<TypeMeta>,
    /// Native virtual interfaces marked OverridableAttribute. These describe
    /// implementation callbacks, not callable projected instance members.
    pub overridable_interfaces: Vec<InterfaceMeta>,
    pub factory_interfaces: Vec<InterfaceMeta>,
    pub static_interfaces: Vec<InterfaceMeta>,
    pub has_default_constructor: bool,
    pub constructors: Vec<ConstructorMeta>,
    /// The runtime class appears as a value in a loaded WinRT method signature.
    pub is_referenced_as_value: bool,
    /// The runtime class is declared `sealed` (`TypeAttributes::Sealed`) in WinMD.
    pub is_sealed: bool,
    /// The runtime class declares MarshalingBehavior(Agile).
    pub is_agile: bool,
    /// XML doc summary (populated from sibling .xml).
    pub doc: Option<String>,
    /// XML `<deprecated>` text.
    pub deprecated: Option<String>,
}

impl ClassMeta {
    /// Iterate over every interface implemented or exposed by the class.
    pub fn all_interfaces(&self) -> impl Iterator<Item = &InterfaceMeta> {
        self.default_interface
            .iter()
            .chain(self.factory_interfaces.iter())
            .chain(self.static_interfaces.iter())
            .chain(self.required_interfaces.iter())
    }

    /// Whether authoritative WinMD metadata declares parameterless activation.
    pub fn has_default_activation(&self) -> bool {
        self.constructors
            .iter()
            .any(|constructor| constructor.kind == ConstructorKind::DefaultActivation)
    }

    /// Whether metadata declares at least one public composable constructor.
    pub fn has_public_composition(&self) -> bool {
        self.constructors
            .iter()
            .any(|constructor| constructor.kind == ConstructorKind::PublicComposition)
    }

    /// Whether metadata declares at least one protected composable constructor.
    pub fn has_protected_composition(&self) -> bool {
        self.constructors
            .iter()
            .any(|constructor| constructor.kind == ConstructorKind::ProtectedComposition)
    }

    /// Whether metadata declares any public or protected composable constructor.
    pub fn is_composable(&self) -> bool {
        self.has_public_composition() || self.has_protected_composition()
    }

    /// Whether an interface is named by public activation/composition metadata.
    pub fn is_public_constructor_factory(&self, interface: &InterfaceMeta) -> bool {
        self.constructors.iter().any(|constructor| {
            constructor.is_public()
                && constructor
                    .factory_interface
                    .as_ref()
                    .is_some_and(|reference| {
                        reference.namespace == interface.namespace
                            && reference.name == interface.name
                    })
        })
    }
}

#[derive(Default)]
struct ParseCaches {
    interfaces: HashMap<(String, String), Option<InterfaceMeta>>,
    parameterized_interfaces:
        HashMap<(String, String, String, String, Vec<TypeMeta>), Option<InterfaceMeta>>,
    named_types: HashMap<(String, String), TypeMeta>,
    piids: HashMap<(String, String), String>,
}

#[derive(Clone, Copy)]
struct ParseContext<'a> {
    index: &'a reader::Index,
    caches: Option<&'a RefCell<ParseCaches>>,
}

impl<'a> ParseContext<'a> {
    fn uncached(index: &'a reader::Index) -> Self {
        Self {
            index,
            caches: None,
        }
    }
}

/// Reusable WinMD metadata session that loads `windows_metadata::reader::Index`
/// once, buckets TypeDefs by namespace, and memoizes repeated interface,
/// parameterized-interface, struct, enum, and named-type parses across deep
/// inheritance hierarchies and multi-namespace generation.
pub struct MetadataSession {
    index: reader::Index,
    emit_files: usize,
    by_namespace: OnceCell<HashMap<String, Vec<String>>>,
    ambiguous_named_types: OnceCell<HashSet<String>>,
    method_signature_types: OnceCell<Result<HashSet<(String, String)>, String>>,
    caches: RefCell<ParseCaches>,
}

impl MetadataSession {
    pub fn open(winmd_paths: &str) -> Option<Self> {
        Self::try_open(winmd_paths).ok().flatten()
    }

    pub fn try_open(winmd_paths: &str) -> Result<Option<Self>, String> {
        Ok(try_load_index(winmd_paths)?.map(Self::from_index))
    }

    pub fn from_index(index: reader::Index) -> Self {
        Self {
            index,
            emit_files: usize::MAX,
            by_namespace: OnceCell::new(),
            ambiguous_named_types: OnceCell::new(),
            method_signature_types: OnceCell::new(),
            caches: RefCell::new(ParseCaches::default()),
        }
    }

    pub(crate) fn index(&self) -> &reader::Index {
        &self.index
    }

    /// Restrict root enumeration, keeping the entire index available to resolve signatures.
    pub fn try_open_for_generation(paths: &str, emit_files: usize) -> Result<Option<Self>, String> {
        // File ordinals distinguish roots from references, so a missing file must
        // not silently shift later definitions into the emit range.
        Ok(load_index_from_paths(paths, false)?.map(|index| {
            let mut session = Self::from_index(index);
            session.emit_files = emit_files;
            session
        }))
    }

    pub fn has_emit_type(&self, namespace: &str, name: &str) -> bool {
        self.index
            .get(namespace, name)
            .any(|def| def.to_row().file < self.emit_files)
    }

    fn ctx(&self) -> ParseContext<'_> {
        ParseContext {
            index: &self.index,
            caches: Some(&self.caches),
        }
    }

    fn namespace_buckets(&self) -> &HashMap<String, Vec<String>> {
        self.by_namespace.get_or_init(|| {
            let mut buckets: HashMap<&str, Vec<&str>> = HashMap::new();
            for def in self.index.all() {
                if def.to_row().file >= self.emit_files {
                    continue;
                }
                let ns = def.str(2);
                if ns.is_empty() {
                    continue;
                }
                let raw_name = def.str(1);
                let key = raw_name.split('`').next().unwrap_or(raw_name);
                buckets.entry(ns).or_default().push(key);
            }
            buckets
                .into_iter()
                .map(|(ns, mut keys)| {
                    keys.sort_unstable();
                    keys.dedup();
                    (
                        ns.to_string(),
                        keys.into_iter().map(str::to_string).collect(),
                    )
                })
                .collect()
        })
    }

    pub(crate) fn defs_in_namespace(
        &self,
        namespace: &str,
    ) -> impl Iterator<Item = reader::TypeDef<'_>> {
        let keys = self
            .namespace_buckets()
            .get(namespace)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        keys.iter()
            .flat_map(move |key| self.index.get(namespace, key))
            .filter(|def| def.to_row().file < self.emit_files)
    }

    pub fn list_namespaces(&self) -> Vec<String> {
        let mut sorted: Vec<String> = self.namespace_buckets().keys().cloned().collect();
        sorted.sort();
        sorted
    }

    pub fn ambiguous_named_type_names(&self) -> &HashSet<String> {
        self.ambiguous_named_types.get_or_init(|| {
            enum SeenIdentity<'a> {
                One(&'a str, TypeIdentityKind),
                Multiple,
            }

            let mut seen = HashMap::<&str, SeenIdentity<'_>>::new();
            for def in self.index.all() {
                let namespace = def.str(2);
                if namespace.is_empty() {
                    continue;
                }
                let raw_name = def.str(1);
                let name = raw_name.split('`').next().unwrap_or(raw_name);
                let kind = match def.extends() {
                    Some(base) if base.namespace() == "System" && base.name() == "Enum" => {
                        TypeIdentityKind::Enum
                    }
                    Some(base) if base.namespace() == "System" && base.name() == "ValueType" => {
                        TypeIdentityKind::Struct
                    }
                    Some(base)
                        if base.namespace() == "System"
                            && matches!(base.name(), "Delegate" | "MulticastDelegate") =>
                    {
                        TypeIdentityKind::Delegate
                    }
                    Some(_) => TypeIdentityKind::Class,
                    None => TypeIdentityKind::Interface,
                };
                match seen.get_mut(name) {
                    None => {
                        seen.insert(name, SeenIdentity::One(namespace, kind));
                    }
                    Some(entry @ SeenIdentity::One(_, _)) => {
                        if let SeenIdentity::One(first_ns, first_kind) = *entry
                            && (first_ns != namespace || first_kind != kind)
                        {
                            *entry = SeenIdentity::Multiple;
                        }
                    }
                    Some(SeenIdentity::Multiple) => {}
                }
            }
            seen.into_iter()
                .filter_map(|(name, state)| {
                    matches!(state, SeenIdentity::Multiple).then(|| name.to_string())
                })
                .collect()
        })
    }

    pub fn method_signature_type_names(&self) -> Result<&HashSet<(String, String)>, String> {
        let result = self
            .method_signature_types
            .get_or_init(|| collect_method_signature_type_names_raw(&self.index));
        result.as_ref().map_err(Clone::clone)
    }

    pub fn is_runtime_class(&self, namespace: &str, name: &str) -> bool {
        self.index
            .get(namespace, name)
            .any(|def| def.name() == name && is_runtime_class_def(&def))
    }

    pub fn parse_class(&self, namespace: &str, name: &str) -> Result<Option<ClassMeta>, String> {
        parse_class_from_ctx(self.ctx(), namespace, name)
    }

    pub fn parse_namespace(&self, namespace: &str) -> Result<Vec<ClassMeta>, String> {
        let ctx = self.ctx();
        let mut classes = Vec::new();
        for def in self.defs_in_namespace(namespace) {
            if !is_runtime_class_def(&def) {
                continue;
            }
            if let Some(class) = parse_class_from_ctx(ctx, namespace, def.name())? {
                classes.push(class);
            }
        }
        Ok(classes)
    }

    pub fn parse_interfaces(&self, namespace: &str) -> Result<Vec<InterfaceMeta>, String> {
        let ctx = self.ctx();
        let mut interfaces = Vec::new();
        for def in self.defs_in_namespace(namespace) {
            if let Some(iface) = parse_public_interface_from_def(ctx, &def)? {
                interfaces.push(iface);
            }
        }
        Ok(interfaces)
    }

    pub fn parse_public_interface(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<InterfaceMeta>, String> {
        let Some(def) = self.index.get(namespace, name).next() else {
            return Ok(None);
        };
        parse_public_interface_from_def(self.ctx(), &def)
    }

    pub fn parse_delegate(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<InterfaceMeta>, String> {
        let Some(def) = self.index.get(namespace, name).next() else {
            return Ok(None);
        };
        if !is_delegate_definition(&def) {
            return Ok(None);
        }
        parse_delegate_from_def(self.ctx(), &def).map(Some)
    }

    pub fn parse_delegates(&self, namespace: &str) -> Result<Vec<InterfaceMeta>, String> {
        let ctx = self.ctx();
        self.defs_in_namespace(namespace)
            .filter(|def| {
                is_delegate_definition(def)
                    && def
                        .flags()
                        .contains(windows_metadata::TypeAttributes::WindowsRuntime)
                    && def
                        .flags()
                        .contains(windows_metadata::TypeAttributes::Public)
                    && !def.flags().is_nested()
                    && !def.name().starts_with('<')
                    && def.generic_params().next().is_none()
            })
            .map(|def| parse_delegate_from_def(ctx, &def))
            .collect()
    }

    pub fn parse_enums(&self, namespace: &str) -> Vec<TypeMeta> {
        let mut enums = Vec::new();
        for def in self.defs_in_namespace(namespace) {
            if def.name().starts_with('<') {
                continue;
            }
            if let Some(extends) = def.extends() {
                if extends.namespace() == "System" && extends.name() == "Enum" {
                    enums.push(parse_enum_def(&def));
                }
            }
        }
        enums
    }

    pub fn parse_structs(&self, namespace: &str) -> Result<Vec<TypeMeta>, String> {
        let ctx = self.ctx();
        let mut structs = Vec::new();
        for def in self.defs_in_namespace(namespace) {
            if !is_winrt_struct_def(&def) {
                continue;
            }
            structs.push(parse_struct_def(ctx, &def)?);
        }
        structs.sort_by(|left, right| match (left, right) {
            (TypeMeta::Struct { name: a, .. }, TypeMeta::Struct { name: b, .. }) => a.cmp(b),
            _ => std::cmp::Ordering::Equal,
        });
        Ok(structs)
    }

    pub fn parse_struct(&self, namespace: &str, name: &str) -> Result<Option<TypeMeta>, String> {
        let Some(def) = self.index.get(namespace, name).next() else {
            return Ok(None);
        };
        if !is_winrt_struct_def(&def) {
            return Ok(None);
        }
        parse_struct_def(self.ctx(), &def).map(Some)
    }

    pub fn resolve_dependencies(
        &self,
        classes: &[ClassMeta],
        existing_interfaces: &[InterfaceMeta],
        existing_enums: &[TypeMeta],
    ) -> Result<ResolvedDeps, String> {
        resolve_dependencies_with_session_impl(
            self,
            classes,
            existing_interfaces,
            existing_enums,
            &[],
            false,
            false,
            true,
            |_| Vec::new(),
        )
    }

    pub fn resolve_dependencies_with_projection(
        &self,
        classes: &[ClassMeta],
        existing_interfaces: &[InterfaceMeta],
        existing_enums: &[TypeMeta],
        projection_dependencies: fn(&InterfaceMeta) -> Vec<TypeMeta>,
    ) -> Result<ResolvedDeps, String> {
        self.resolve_dependencies_with_projection_and_structs(
            classes,
            existing_interfaces,
            existing_enums,
            &[],
            projection_dependencies,
        )
    }

    pub fn resolve_dependencies_with_projection_and_structs(
        &self,
        classes: &[ClassMeta],
        existing_interfaces: &[InterfaceMeta],
        existing_enums: &[TypeMeta],
        existing_structs: &[TypeMeta],
        projection_dependencies: fn(&InterfaceMeta) -> Vec<TypeMeta>,
    ) -> Result<ResolvedDeps, String> {
        resolve_dependencies_with_session_impl(
            self,
            classes,
            existing_interfaces,
            existing_enums,
            existing_structs,
            false,
            true,
            true,
            projection_dependencies,
        )
    }

    pub fn resolve_python_dependencies_with_structs(
        &self,
        classes: &[ClassMeta],
        existing_interfaces: &[InterfaceMeta],
        existing_enums: &[TypeMeta],
        existing_structs: &[TypeMeta],
    ) -> Result<ResolvedDeps, String> {
        resolve_dependencies_with_session_impl(
            self,
            classes,
            existing_interfaces,
            existing_enums,
            existing_structs,
            true,
            true,
            true,
            python_projection_dependencies,
        )
    }
}

struct TokenSeenSet {
    by_file: Vec<Vec<u64>>,
    overflow: HashSet<(usize, usize)>,
}

impl TokenSeenSet {
    const MAX_BITSET_WORDS: usize = 65_536;

    fn new() -> Self {
        Self {
            by_file: Vec::new(),
            overflow: HashSet::new(),
        }
    }

    #[inline]
    fn insert(&mut self, file: usize, raw_code: usize) -> bool {
        let word = raw_code >> 6;
        if word >= Self::MAX_BITSET_WORDS {
            return self.overflow.insert((file, raw_code));
        }
        if file >= self.by_file.len() {
            self.by_file.resize_with(file + 1, Vec::new);
        }
        let bits = &mut self.by_file[file];
        if word >= bits.len() {
            bits.resize(word + 1, 0);
        }
        let mask = 1u64 << (raw_code & 63);
        if bits[word] & mask != 0 {
            false
        } else {
            bits[word] |= mask;
            true
        }
    }
}

fn collect_method_signature_type_names_raw(
    index: &reader::Index,
) -> Result<HashSet<(String, String)>, String> {
    fn record_type_def_or_ref<'a>(
        index: &'a reader::Index,
        file: usize,
        raw_code: usize,
        def: &reader::TypeDef<'a>,
        seen: &mut TokenSeenSet,
        names: &mut HashSet<(&'a str, &'a str)>,
    ) -> Result<(), String> {
        if !seen.insert(file, raw_code) {
            return Ok(());
        }
        match <reader::TypeDefOrRef<'a> as reader::Decode<'a>>::decode(index, file, raw_code) {
            reader::TypeDefOrRef::TypeDef(row) => {
                names.insert((row.str(2), row.str(1)));
            }
            reader::TypeDefOrRef::TypeRef(row) => {
                names.insert((row.str(2), row.str(1)));
            }
            reader::TypeDefOrRef::TypeSpec(spec) => {
                let spec_file = spec.to_row().file;
                let mut blob = spec.blob(0);
                let result = scan_type_code(index, spec_file, &mut blob, def, seen, names);
                while !blob.is_empty() {
                    blob.read_u8();
                }
                result?;
            }
        }
        Ok(())
    }

    fn scan_type_signature<'a>(
        index: &'a reader::Index,
        file: usize,
        blob: &mut reader::Blob<'a>,
        def: &reader::TypeDef<'a>,
        seen: &mut TokenSeenSet,
        names: &mut HashSet<(&'a str, &'a str)>,
    ) -> Result<(), String> {
        // ELEMENT_TYPE_CMOD_REQD (0x1f) | ELEMENT_TYPE_CMOD_OPT (0x20)
        while blob.try_read(0x1f) || blob.try_read(0x20) {
            let _ = blob.read_compressed();
        }
        // ELEMENT_TYPE_BYREF (0x10)
        let _ = blob.try_read(0x10);
        // ELEMENT_TYPE_VOID (0x01)
        if blob.try_read(0x01) {
            return Ok(());
        }
        // ELEMENT_TYPE_SZARRAY (0x1d)
        let _ = blob.try_read(0x1d);
        // ELEMENT_TYPE_PTR (0x0f)*
        while blob.try_read(0x0f) {}
        scan_type_code(index, file, blob, def, seen, names)
    }

    fn scan_type_code<'a>(
        index: &'a reader::Index,
        file: usize,
        blob: &mut reader::Blob<'a>,
        def: &reader::TypeDef<'a>,
        seen: &mut TokenSeenSet,
        names: &mut HashSet<(&'a str, &'a str)>,
    ) -> Result<(), String> {
        match blob.read_u8() {
            // VOID..=STRING, I (0x18), U (0x19), OBJECT (0x1c), AttributeEnum (0x55)
            0x01..=0x0e | 0x18 | 0x19 | 0x1c | 0x55 => Ok(()),
            // ELEMENT_TYPE_VALUETYPE (0x11) | ELEMENT_TYPE_CLASS (0x12)
            0x11 | 0x12 => {
                let raw_code = blob.read_compressed();
                record_type_def_or_ref(index, file, raw_code, def, seen, names)
            }
            // ELEMENT_TYPE_VAR (0x13)
            0x13 => {
                let var_index = blob.read_compressed();
                if u16::try_from(var_index).is_err() {
                    return Err(format!(
                        "Generic parameter index exceeds u16 for {}.{}",
                        def.namespace(),
                        def.name()
                    ));
                }
                Ok(())
            }
            // ELEMENT_TYPE_ARRAY (0x14)
            0x14 => {
                scan_type_signature(index, file, blob, def, seen, names)?;
                let _rank = blob.read_compressed();
                let num_sizes = blob.read_compressed();
                for _ in 0..num_sizes {
                    let _ = blob.read_compressed();
                }
                let num_lo_bounds = blob.read_compressed();
                for _ in 0..num_lo_bounds {
                    let _ = blob.read_compressed();
                }
                Ok(())
            }
            // ELEMENT_TYPE_GENERICINST (0x15)
            0x15 => {
                let _type_code = blob.read_u8();
                let raw_code = blob.read_compressed();
                record_type_def_or_ref(index, file, raw_code, def, seen, names)?;
                let arg_count = blob.read_compressed();
                for _ in 0..arg_count {
                    scan_type_code(index, file, blob, def, seen, names)?;
                }
                Ok(())
            }
            rest => Err(format!(
                "Unsupported ECMA-335 element type 0x{rest:02x} in {}.{}",
                def.namespace(),
                def.name()
            )),
        }
    }

    let mut seen = TokenSeenSet::new();
    let mut borrowed_names: HashSet<(&str, &str)> = HashSet::new();
    for def in index.all() {
        if !def
            .flags()
            .contains(windows_metadata::TypeAttributes::WindowsRuntime)
        {
            continue;
        }
        let file = def.to_row().file;
        for method in def.list::<reader::MethodDef>(5) {
            let mut blob = method.blob(4);
            let result = (|| -> Result<(), String> {
                let _flags = blob.read_u8();
                let param_count = blob.read_compressed();
                scan_type_signature(index, file, &mut blob, &def, &mut seen, &mut borrowed_names)?;
                for _ in 0..param_count {
                    scan_type_signature(
                        index,
                        file,
                        &mut blob,
                        &def,
                        &mut seen,
                        &mut borrowed_names,
                    )?;
                }
                Ok(())
            })();
            while !blob.is_empty() {
                blob.read_u8();
            }
            result?;
        }
    }
    Ok(borrowed_names
        .into_iter()
        .map(|(ns, name)| (ns.to_string(), name.to_string()))
        .collect())
}

fn is_runtime_class_def(def: &reader::TypeDef) -> bool {
    // Skip CLR projection types (e.g. "<CLR>AdaptiveTextStyle") — .NET interop internals
    if def.name().starts_with('<') {
        return false;
    }
    let Some(extends) = def.extends() else {
        return false;
    };
    // A WinRT runtime class either extends System.Object directly or extends
    // another WinRT class (WinUI XAML classes: Button -> ButtonBase ->
    // ContentControl -> ... -> UIElement -> DependencyObject). Filter out
    // structs/enums/interfaces (which extend System.ValueType, System.Enum,
    // or nothing) but keep any class that extends a real WinRT type.
    let extends_system_object = extends.namespace() == "System" && extends.name() == "Object";
    let extends_winrt_class = !matches!(
        (extends.namespace(), extends.name()),
        ("System", "Object")
            | ("System", "ValueType")
            | ("System", "Enum")
            | ("System", "Delegate")
            | ("System", "MulticastDelegate")
            | ("System", _)
    );
    extends_system_object || extends_winrt_class
}

/// Collect every named type that appears in a WinRT method signature, including
/// types nested inside arrays and parameterized types.
pub fn method_signature_type_names(winmd_paths: &str) -> Result<HashSet<(String, String)>, String> {
    let session = MetadataSession::try_open(winmd_paths)?
        .ok_or_else(|| "Failed to load metadata method signatures".to_string())?;
    session.method_signature_type_names().cloned()
}

/// List all unique namespaces found in the given winmd files.
pub fn list_namespaces(winmd_paths: &str) -> Vec<String> {
    MetadataSession::open(winmd_paths)
        .map(|session| session.list_namespaces())
        .unwrap_or_default()
}

/// Return named type short names that identify more than one semantic type in
/// the loaded metadata graph.
pub fn ambiguous_named_type_names(winmd_paths: &str) -> HashSet<String> {
    MetadataSession::open(winmd_paths)
        .map(|session| session.ambiguous_named_type_names().clone())
        .unwrap_or_default()
}

/// Parse a WinMD file and extract metadata for a single RuntimeClass.
/// Accepts multiple winmd paths separated by ';'.
pub fn parse_class(
    winmd_paths: &str,
    namespace: &str,
    name: &str,
) -> Result<Option<ClassMeta>, String> {
    let Some(session) = MetadataSession::try_open(winmd_paths)? else {
        return Ok(None);
    };
    session.parse_class(namespace, name)
}

/// Parse all RuntimeClasses in a given namespace.
pub fn parse_namespace(winmd_paths: &str, namespace: &str) -> Result<Vec<ClassMeta>, String> {
    let Some(session) = MetadataSession::try_open(winmd_paths)? else {
        return Ok(Vec::new());
    };
    session.parse_namespace(namespace)
}

/// Parse public (non-exclusive) interfaces in a namespace.
/// Exclusive interfaces (prefixed with I and paired with a RuntimeClass) are skipped
/// since they are implementation details. We only generate public-facing interfaces.
pub fn parse_interfaces(winmd_paths: &str, namespace: &str) -> Result<Vec<InterfaceMeta>, String> {
    let Some(session) = MetadataSession::try_open(winmd_paths)? else {
        return Ok(Vec::new());
    };
    session.parse_interfaces(namespace)
}

/// Parse one public interface without interpreting unrelated types in its namespace.
pub fn parse_public_interface(
    winmd_paths: &str,
    namespace: &str,
    name: &str,
) -> Result<Option<InterfaceMeta>, String> {
    let Some(session) = MetadataSession::try_open(winmd_paths)? else {
        return Ok(None);
    };
    session.parse_public_interface(namespace, name)
}

fn parse_public_interface_from_def(
    ctx: ParseContext<'_>,
    def: &reader::TypeDef,
) -> Result<Option<InterfaceMeta>, String> {
    if def.name().starts_with('<')
        || def.extends().is_some()
        || def.generic_params().next().is_some()
        || def.has_attribute("ExclusiveToAttribute")
    {
        return Ok(None);
    }
    if extract_iid(def)?.is_none() {
        return Ok(None);
    }
    parse_interface(ctx, def.namespace(), def.name())
}

/// Parse a non-generic WinRT delegate root through the interface dependency pipeline.
/// Invalid delegate definitions must not fall back to runtime-class projection.
pub fn parse_delegate(
    winmd_paths: &str,
    namespace: &str,
    name: &str,
) -> Result<Option<InterfaceMeta>, String> {
    let session = MetadataSession::try_open(winmd_paths)?
        .ok_or_else(|| "Failed to load WinRT delegate metadata".to_string())?;
    session.parse_delegate(namespace, name)
}

/// Parse public, non-generic WinRT delegates selected by a namespace root.
pub fn parse_delegates(winmd_paths: &str, namespace: &str) -> Result<Vec<InterfaceMeta>, String> {
    let session = MetadataSession::try_open(winmd_paths)?
        .ok_or_else(|| "Failed to load WinRT delegate metadata".to_string())?;
    session.parse_delegates(namespace)
}

fn is_delegate_definition(def: &reader::TypeDef) -> bool {
    def.extends().is_some_and(|base| {
        base.namespace() == "System" && matches!(base.name(), "Delegate" | "MulticastDelegate")
    })
}

fn parse_delegate_from_def(
    ctx: ParseContext<'_>,
    def: &reader::TypeDef,
) -> Result<InterfaceMeta, String> {
    use windows_metadata::{Type, TypeAttributes};

    let invalid = |reason: &str| {
        format!(
            "Cannot generate WinRT delegate {}.{}: {reason}",
            def.namespace(),
            def.name()
        )
    };
    if !def.flags().contains(TypeAttributes::WindowsRuntime)
        || !def.flags().contains(TypeAttributes::Public)
        || def.flags().is_nested()
        || def.flags().contains(TypeAttributes::Interface)
        || def.name().starts_with('<')
        || def.has_attribute("ExclusiveToAttribute")
    {
        return Err(invalid("not a public Windows Runtime delegate"));
    }
    if def.generic_params().next().is_some() {
        return Err(invalid(
            "open generic delegate roots require closed type arguments and are not supported",
        ));
    }
    match extract_iid(def) {
        Ok(Some(_)) => {}
        Ok(None) => return Err(invalid("missing GuidAttribute")),
        Err(error) => return Err(invalid(&error)),
    }
    if !def.methods().any(|method| method.name() == ".ctor")
        || def
            .methods()
            .filter(|method| method.name() == "Invoke")
            .count()
            != 1
    {
        return Err(invalid("requires .ctor and exactly one Invoke contract"));
    }

    let mut contract = InterfaceImplementationMetadata::default();
    collect_implementation_delegates(
        &Type::named(def.namespace(), def.name()),
        ctx,
        &[],
        &mut contract,
    )?;
    if !contract.diagnostics.is_empty() {
        return Err(invalid(&contract.diagnostics.join("; ")));
    }
    parse_interface(ctx, def.namespace(), def.name())?
        .filter(InterfaceMeta::is_delegate)
        .ok_or_else(|| invalid("could not parse delegate metadata"))
}

/// Parse enums in a namespace.
pub fn parse_enums(winmd_paths: &str, namespace: &str) -> Vec<TypeMeta> {
    MetadataSession::open(winmd_paths)
        .map(|session| session.parse_enums(namespace))
        .unwrap_or_default()
}

fn is_winrt_struct_def(def: &reader::TypeDef) -> bool {
    if def.name().starts_with('<')
        || !def
            .flags()
            .contains(windows_metadata::TypeAttributes::WindowsRuntime)
        || !def
            .flags()
            .contains(windows_metadata::TypeAttributes::Public)
        || def.flags().is_nested()
        || def.has_attribute("ApiContractAttribute")
        || (def.namespace() == "Windows.Foundation" && def.name() == "HResult")
    {
        return false;
    }
    def.extends()
        .is_some_and(|base| base.namespace() == "System" && base.name() == "ValueType")
}

fn parse_struct_def(ctx: ParseContext<'_>, def: &reader::TypeDef) -> Result<TypeMeta, String> {
    let fields = def
        .fields()
        .filter(|field| {
            !field
                .flags()
                .contains(windows_metadata::FieldAttributes::Static)
        })
        .map(|field| {
            Ok(crate::types::FieldMeta {
                name: field.name().to_string(),
                typ: map_winmd_type(&field.ty(), ctx)?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(TypeMeta::Struct {
        namespace: def.namespace().to_string(),
        name: def.name().to_string(),
        fields,
    })
}

/// Parse public WinRT structs in a namespace (excluding API contract marker
/// structs and `Windows.Foundation.HResult`).
pub fn parse_structs(winmd_paths: &str, namespace: &str) -> Result<Vec<TypeMeta>, String> {
    let Some(session) = MetadataSession::try_open(winmd_paths)? else {
        return Ok(Vec::new());
    };
    session.parse_structs(namespace)
}

/// Parse a single public WinRT struct by namespace and name.
pub fn parse_struct(
    winmd_paths: &str,
    namespace: &str,
    name: &str,
) -> Result<Option<TypeMeta>, String> {
    let Some(session) = MetadataSession::try_open(winmd_paths)? else {
        return Ok(None);
    };
    session.parse_struct(namespace, name)
}

/// Collect all type references from a class (both same-namespace and cross-namespace).
/// Excludes the class itself.
pub fn collect_imports(class: &ClassMeta) -> HashSet<(String, String)> {
    let mut imports: HashSet<(String, String)> = HashSet::new();
    let class_name = &class.name;

    fn visit_type(typ: &TypeMeta, class_name: &str, imports: &mut HashSet<(String, String)>) {
        let mut named = Vec::new();
        let mut _param = Vec::new();
        visit_type_refs(typ, &mut named, &mut _param);
        for r in named {
            if r.name != class_name {
                imports.insert((r.namespace, r.name));
            }
        }
    }

    for iface in class.all_interfaces() {
        for m in &iface.methods {
            for p in &m.params {
                visit_type(&p.typ, class_name, &mut imports);
            }
            if let Some(ref rt) = m.return_type {
                visit_type(rt, class_name, &mut imports);
            }
        }
    }

    imports
}

/// Resolved dependency types that need to be generated.
pub struct ResolvedDeps {
    pub classes: Vec<ClassMeta>,
    pub interfaces: Vec<InterfaceMeta>,
    pub enums: Vec<TypeMeta>,
}

/// Resolve all referenced types that don't have generated files yet.
/// Uses fixpoint iteration to recursively discover transitive dependencies.
pub fn resolve_dependencies(
    winmd_paths: &str,
    classes: &[ClassMeta],
    existing_interfaces: &[InterfaceMeta],
    existing_enums: &[TypeMeta],
) -> Result<ResolvedDeps, String> {
    resolve_dependencies_impl(
        winmd_paths,
        classes,
        existing_interfaces,
        existing_enums,
        &[],
        false,
        false,
        true,
        |_| Vec::new(),
    )
}

/// Resolve metadata plus language-projection interface dependencies at each fixpoint step.
pub fn resolve_dependencies_with_projection(
    winmd_paths: &str,
    classes: &[ClassMeta],
    existing_interfaces: &[InterfaceMeta],
    existing_enums: &[TypeMeta],
    projection_dependencies: fn(&InterfaceMeta) -> Vec<TypeMeta>,
) -> Result<ResolvedDeps, String> {
    resolve_dependencies_with_projection_and_structs(
        winmd_paths,
        classes,
        existing_interfaces,
        existing_enums,
        &[],
        projection_dependencies,
    )
}

pub fn resolve_dependencies_with_projection_and_structs(
    winmd_paths: &str,
    classes: &[ClassMeta],
    existing_interfaces: &[InterfaceMeta],
    existing_enums: &[TypeMeta],
    existing_structs: &[TypeMeta],
    projection_dependencies: fn(&InterfaceMeta) -> Vec<TypeMeta>,
) -> Result<ResolvedDeps, String> {
    resolve_dependencies_impl(
        winmd_paths,
        classes,
        existing_interfaces,
        existing_enums,
        existing_structs,
        false,
        true,
        true,
        projection_dependencies,
    )
}

/// Resolve dependencies needed by Python's structural class and interface stubs.
pub fn resolve_python_dependencies(
    winmd_paths: &str,
    classes: &[ClassMeta],
    existing_interfaces: &[InterfaceMeta],
    existing_enums: &[TypeMeta],
) -> Result<ResolvedDeps, String> {
    resolve_python_dependencies_with_structs(
        winmd_paths,
        classes,
        existing_interfaces,
        existing_enums,
        &[],
    )
}

fn python_projection_dependencies(interface: &InterfaceMeta) -> Vec<TypeMeta> {
    if interface.generic_piid.is_none()
        && interface.namespace == WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
        && interface.iid.eq_ignore_ascii_case(IID_IPROPERTY_SET)
    {
        return vec![
            TypeMeta::Parameterized {
                namespace: WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
                name: "IObservableMap`2".into(),
                piid: PIID_IOBSERVABLE_MAP.into(),
                args: vec![TypeMeta::String, TypeMeta::Object],
            },
            TypeMeta::Parameterized {
                namespace: WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
                name: "IMap`2".into(),
                piid: PIID_IMAP.into(),
                args: vec![TypeMeta::String, TypeMeta::Object],
            },
        ];
    }
    if interface.generic_piid.as_deref() == Some(PIID_IOBSERVABLE_MAP)
        && interface.generic_args.len() == 2
    {
        return vec![TypeMeta::Parameterized {
            namespace: WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
            name: "IMap`2".into(),
            piid: PIID_IMAP.into(),
            args: interface.generic_args.clone(),
        }];
    }
    Vec::new()
}

/// Resolve Python dependencies including transitive references from standalone structs.
pub fn resolve_python_dependencies_with_structs(
    winmd_paths: &str,
    classes: &[ClassMeta],
    existing_interfaces: &[InterfaceMeta],
    existing_enums: &[TypeMeta],
    existing_structs: &[TypeMeta],
) -> Result<ResolvedDeps, String> {
    resolve_dependencies_impl(
        winmd_paths,
        classes,
        existing_interfaces,
        existing_enums,
        existing_structs,
        true,
        true,
        true,
        python_projection_dependencies,
    )
}

fn resolve_dependencies_impl(
    winmd_paths: &str,
    classes: &[ClassMeta],
    existing_interfaces: &[InterfaceMeta],
    existing_enums: &[TypeMeta],
    existing_structs: &[TypeMeta],
    include_class_bases: bool,
    include_interface_bases: bool,
    preserve_semantic_identity: bool,
    projection_dependencies: fn(&InterfaceMeta) -> Vec<TypeMeta>,
) -> Result<ResolvedDeps, String> {
    let Some(session) = MetadataSession::try_open(winmd_paths)? else {
        return Ok(ResolvedDeps {
            classes: vec![],
            interfaces: vec![],
            enums: vec![],
        });
    };
    resolve_dependencies_with_session_impl(
        &session,
        classes,
        existing_interfaces,
        existing_enums,
        existing_structs,
        include_class_bases,
        include_interface_bases,
        preserve_semantic_identity,
        projection_dependencies,
    )
}

fn resolve_dependencies_with_session_impl(
    session: &MetadataSession,
    classes: &[ClassMeta],
    existing_interfaces: &[InterfaceMeta],
    existing_enums: &[TypeMeta],
    existing_structs: &[TypeMeta],
    include_class_bases: bool,
    include_interface_bases: bool,
    preserve_semantic_identity: bool,
    projection_dependencies: fn(&InterfaceMeta) -> Vec<TypeMeta>,
) -> Result<ResolvedDeps, String> {
    let ctx = session.ctx();
    let index = ctx.index;

    // Preserve semantic identities so namespace-distinct and closed generic
    // dependencies cannot collapse before either language projects a name.
    let mut known: HashSet<TypeIdentity> = HashSet::new();
    for c in classes {
        known.insert(dependency_identity(
            TypeIdentity::named(TypeIdentityKind::Class, c.namespace.clone(), c.name.clone()),
            &c.name,
            preserve_semantic_identity,
        ));
    }
    for i in existing_interfaces {
        known.insert(dependency_identity(
            i.type_identity(),
            &i.name,
            preserve_semantic_identity,
        ));
    }
    for typ in existing_enums {
        known.insert(type_dependency_identity(typ, preserve_semantic_identity));
    }
    let mut dep_classes: Vec<ClassMeta> = Vec::new();
    let mut dep_interfaces: Vec<InterfaceMeta> = Vec::new();
    let mut dep_enums: Vec<TypeMeta> = Vec::new();

    // Seed the worklist from initial types
    let mut worklist: Vec<TypeRef> = Vec::new();
    let mut param_worklist: Vec<TypeMeta> = Vec::new();
    collect_all_refs_from_classes(
        classes,
        &known,
        &mut worklist,
        &mut param_worklist,
        include_class_bases,
        preserve_semantic_identity,
    );
    collect_all_refs_from_interfaces(
        existing_interfaces,
        &known,
        &mut worklist,
        &mut param_worklist,
        include_interface_bases,
        preserve_semantic_identity,
    );
    for typ in existing_structs {
        let mut named = Vec::new();
        let mut parameterized = Vec::new();
        visit_type_refs(typ, &mut named, &mut parameterized);
        for r in named {
            if !known.contains(&type_ref_dependency_identity(
                &r,
                preserve_semantic_identity,
            )) {
                worklist.push(r);
            }
        }
        for r in parameterized {
            if !known.contains(&type_dependency_identity(&r, preserve_semantic_identity)) {
                param_worklist.push(r);
            }
        }
    }
    param_worklist.extend(existing_interfaces.iter().flat_map(projection_dependencies));

    // Fixpoint: keep resolving until no new types are discovered
    loop {
        let has_work = !worklist.is_empty() || !param_worklist.is_empty();
        if !has_work {
            break;
        }

        let batch: Vec<_> = worklist.drain(..).collect();
        let param_batch: Vec<_> = param_worklist.drain(..).collect();
        let mut new_classes = Vec::new();
        let mut new_interfaces = Vec::new();

        for r in &batch {
            let identity = type_ref_dependency_identity(r, preserve_semantic_identity);
            if known.contains(&identity) {
                continue;
            }
            known.insert(identity);

            match r.kind {
                TypeKind::Interface => {
                    if let Some(iface) = parse_interface(ctx, &r.namespace, &r.name)? {
                        new_interfaces.push(iface);
                    } else {
                        eprintln!(
                            "warning: interface {}.{} not found in loaded winmd files",
                            r.namespace, r.name
                        );
                    }
                }
                TypeKind::Class => {
                    if let Some(class) = parse_class_from_ctx(ctx, &r.namespace, &r.name)? {
                        new_classes.push(class);
                    } else {
                        eprintln!(
                            "warning: class {}.{} not found in loaded winmd files",
                            r.namespace, r.name
                        );
                    }
                }
                TypeKind::Enum => {
                    if r.name.starts_with('<') {
                        continue;
                    } // skip CLR projection types
                    if let Some(def) = index.get(&r.namespace, &r.name).next() {
                        dep_enums.push(parse_enum_def(&def));
                    } else {
                        eprintln!(
                            "warning: enum {}.{} not found in loaded winmd files",
                            r.namespace, r.name
                        );
                    }
                }
            }
        }

        // Resolve parameterized interfaces (e.g. IVector<String>)
        for param_type in &param_batch {
            if let TypeMeta::Parameterized {
                namespace,
                name,
                piid,
                args,
            } = param_type
            {
                let resolved_args = args
                    .iter()
                    .map(|argument| {
                        map_winmd_type_with_generics_ctx(
                            &type_meta_to_winmd_type(argument),
                            ctx,
                            &[],
                        )
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                if resolved_args
                    .iter()
                    .any(|argument| !is_resolved_generic_arg(argument))
                {
                    continue;
                }
                let concrete_name = make_parameterized_name(name, &resolved_args);
                let resolved_type = TypeMeta::Parameterized {
                    namespace: namespace.clone(),
                    name: name.clone(),
                    piid: piid.clone(),
                    args: resolved_args.clone(),
                };
                let identity = type_dependency_identity(&resolved_type, preserve_semantic_identity);
                if known.contains(&identity) {
                    continue;
                }
                known.insert(identity);

                if let Some(iface) = parse_parameterized_interface(
                    ctx,
                    namespace,
                    name,
                    &concrete_name,
                    piid,
                    &resolved_args,
                )? {
                    new_interfaces.push(iface);
                } else {
                    eprintln!(
                        "warning: parameterized interface {}.{} (as {}) not found in loaded winmd files",
                        namespace, name, concrete_name
                    );
                }
            }
        }

        // Discover new references from the newly resolved types
        collect_all_refs_from_classes(
            &new_classes,
            &known,
            &mut worklist,
            &mut param_worklist,
            include_class_bases,
            preserve_semantic_identity,
        );
        collect_all_refs_from_interfaces(
            &new_interfaces,
            &known,
            &mut worklist,
            &mut param_worklist,
            include_interface_bases,
            preserve_semantic_identity,
        );
        param_worklist.extend(new_interfaces.iter().flat_map(projection_dependencies));

        dep_classes.extend(new_classes);
        dep_interfaces.extend(new_interfaces);
    }

    Ok(ResolvedDeps {
        classes: dep_classes,
        interfaces: dep_interfaces,
        enums: dep_enums,
    })
}

/// Visit a TypeMeta tree and collect both named type references and parameterized types.
fn visit_type_refs(typ: &TypeMeta, named: &mut Vec<TypeRef>, parameterized: &mut Vec<TypeMeta>) {
    match typ {
        TypeMeta::Interface {
            namespace, name, ..
        }
        | TypeMeta::Delegate {
            namespace, name, ..
        } => {
            named.push(TypeRef {
                namespace: namespace.clone(),
                name: name.clone(),
                kind: TypeKind::Interface,
            });
        }
        TypeMeta::RuntimeClass {
            namespace, name, ..
        } => {
            named.push(TypeRef {
                namespace: namespace.clone(),
                name: name.clone(),
                kind: TypeKind::Class,
            });
        }
        TypeMeta::Enum {
            namespace, name, ..
        } => {
            named.push(TypeRef {
                namespace: namespace.clone(),
                name: name.clone(),
                kind: TypeKind::Enum,
            });
        }
        TypeMeta::AsyncOperation(inner) | TypeMeta::AsyncActionWithProgress(inner) => {
            visit_type_refs(inner, named, parameterized);
        }
        TypeMeta::AsyncOperationWithProgress(r, p) => {
            visit_type_refs(r, named, parameterized);
            visit_type_refs(p, named, parameterized);
        }
        TypeMeta::Struct { fields, .. } => {
            for f in fields {
                visit_type_refs(&f.typ, named, parameterized);
            }
        }
        TypeMeta::Array(inner) => {
            visit_type_refs(inner, named, parameterized);
        }
        TypeMeta::Parameterized { args, .. } => {
            parameterized.push(typ.clone());
            for arg in args {
                visit_type_refs(arg, named, parameterized);
            }
        }
        _ => {}
    }
}

/// Collect all type references from methods: both named and parameterized.
fn collect_all_refs_from_methods(
    methods: &[MethodMeta],
    known: &HashSet<TypeIdentity>,
    named_out: &mut Vec<TypeRef>,
    param_out: &mut Vec<TypeMeta>,
    preserve_semantic_identity: bool,
) {
    let mut named = Vec::new();
    let mut parameterized = Vec::new();
    for m in methods {
        for p in &m.params {
            visit_type_refs(&p.typ, &mut named, &mut parameterized);
        }
        if let Some(ref rt) = m.return_type {
            visit_type_refs(rt, &mut named, &mut parameterized);
        }
    }
    for r in named {
        if !known.contains(&type_ref_dependency_identity(
            &r,
            preserve_semantic_identity,
        )) {
            named_out.push(r);
        }
    }
    for r in parameterized {
        if !known.contains(&type_dependency_identity(&r, preserve_semantic_identity)) {
            param_out.push(r);
        }
    }
}

fn collect_interface_base_ref(
    base: &TypeMeta,
    known: &HashSet<TypeIdentity>,
    named_out: &mut Vec<TypeRef>,
    param_out: &mut Vec<TypeMeta>,
    preserve_semantic_identity: bool,
) {
    let mut named = Vec::new();
    let mut parameterized = Vec::new();
    visit_type_refs(base, &mut named, &mut parameterized);
    named_out.extend(named.into_iter().filter(|reference| {
        !known.contains(&type_ref_dependency_identity(
            reference,
            preserve_semantic_identity,
        ))
    }));
    param_out.extend(parameterized.into_iter().filter(|reference| {
        !known.contains(&type_dependency_identity(
            reference,
            preserve_semantic_identity,
        ))
    }));
}

fn dependency_identity(
    semantic: TypeIdentity,
    legacy_name: &str,
    preserve_semantic_identity: bool,
) -> TypeIdentity {
    if preserve_semantic_identity {
        semantic
    } else {
        TypeIdentity::Primitive {
            name: format!("legacy:{legacy_name}"),
        }
    }
}

fn type_dependency_identity(typ: &TypeMeta, preserve_semantic_identity: bool) -> TypeIdentity {
    dependency_identity(
        typ.type_identity(),
        &type_meta_short_name(typ),
        preserve_semantic_identity,
    )
}

fn type_ref_dependency_identity(
    reference: &TypeRef,
    preserve_semantic_identity: bool,
) -> TypeIdentity {
    let kind = match reference.kind {
        TypeKind::Class => TypeIdentityKind::Class,
        TypeKind::Enum => TypeIdentityKind::Enum,
        TypeKind::Interface => TypeIdentityKind::Interface,
    };
    dependency_identity(
        TypeIdentity::named(kind, reference.namespace.clone(), reference.name.clone()),
        &reference.name,
        preserve_semantic_identity,
    )
}

/// Generate a concrete name for a parameterized interface, e.g. "IVector_String", "IMap_String_Object".
pub fn make_parameterized_name(generic_name: &str, args: &[TypeMeta]) -> String {
    let base = generic_name.split('`').next().unwrap_or(generic_name);
    let arg_names: Vec<String> = args.iter().map(|a| type_meta_short_name(a)).collect();
    format!("{}_{}", base, arg_names.join("_"))
}

fn type_meta_short_name(typ: &TypeMeta) -> String {
    match typ {
        TypeMeta::Bool => "Boolean".to_string(),
        TypeMeta::I8 => "Int8".to_string(),
        TypeMeta::U8 => "UInt8".to_string(),
        TypeMeta::I16 => "Int16".to_string(),
        TypeMeta::U16 => "UInt16".to_string(),
        TypeMeta::I32 => "Int32".to_string(),
        TypeMeta::U32 => "UInt32".to_string(),
        TypeMeta::I64 => "Int64".to_string(),
        TypeMeta::U64 => "UInt64".to_string(),
        TypeMeta::F32 => "Single".to_string(),
        TypeMeta::F64 => "Double".to_string(),
        TypeMeta::String => "String".to_string(),
        TypeMeta::Char16 => "Char16".to_string(),
        TypeMeta::Guid => "Guid".to_string(),
        TypeMeta::Object => "Object".to_string(),
        TypeMeta::RuntimeClass { name, .. }
        | TypeMeta::Interface { name, .. }
        | TypeMeta::Delegate { name, .. }
        | TypeMeta::Enum { name, .. }
        | TypeMeta::Struct { name, .. } => name.clone(),
        TypeMeta::Parameterized { name, args, .. } => make_parameterized_name(name, args),
        _ => "Unknown".to_string(),
    }
}

/// Collect all refs from a list of classes (iterates all interface methods).
fn collect_all_refs_from_classes(
    classes: &[ClassMeta],
    known: &HashSet<TypeIdentity>,
    named_out: &mut Vec<TypeRef>,
    param_out: &mut Vec<TypeMeta>,
    include_class_bases: bool,
    preserve_semantic_identity: bool,
) {
    for c in classes {
        if include_class_bases
            && let Some(base) = &c.base_class
            && !known.contains(&type_ref_dependency_identity(
                base,
                preserve_semantic_identity,
            ))
        {
            named_out.push(base.clone());
        }
        for iface in c.all_interfaces() {
            collect_all_refs_from_methods(
                &iface.methods,
                known,
                named_out,
                param_out,
                preserve_semantic_identity,
            );
        }
        if c.is_composable() {
            for iface in &c.overridable_interfaces {
                collect_all_refs_from_methods(
                    &iface.methods,
                    known,
                    named_out,
                    param_out,
                    preserve_semantic_identity,
                );
                for delegate in &iface.implementation_metadata.delegates {
                    collect_all_refs_from_methods(
                        std::slice::from_ref(&delegate.invoke),
                        known,
                        named_out,
                        param_out,
                        preserve_semantic_identity,
                    );
                }
            }
        }
        // Required interfaces themselves may need to be resolved
        for iface in &c.required_interfaces {
            if iface.generic_piid.is_none()
                && !iface.name.is_empty()
                && !known.contains(&dependency_identity(
                    iface.type_identity(),
                    &iface.name,
                    preserve_semantic_identity,
                ))
            {
                named_out.push(TypeRef {
                    namespace: iface.namespace.clone(),
                    name: iface.name.clone(),
                    kind: TypeKind::Interface,
                });
            }
        }
    }
}

/// Collect all refs from a list of standalone interfaces.
fn collect_all_refs_from_interfaces(
    interfaces: &[InterfaceMeta],
    known: &HashSet<TypeIdentity>,
    named_out: &mut Vec<TypeRef>,
    param_out: &mut Vec<TypeMeta>,
    include_interface_bases: bool,
    preserve_semantic_identity: bool,
) {
    for i in interfaces {
        collect_all_refs_from_methods(
            &i.methods,
            known,
            named_out,
            param_out,
            preserve_semantic_identity,
        );
        if include_interface_bases {
            for base in &i.base_interfaces {
                collect_interface_base_ref(
                    base,
                    known,
                    named_out,
                    param_out,
                    preserve_semantic_identity,
                );
            }
        }
        if i.generic_piid.as_deref() == Some(PIID_IOBSERVABLE_VECTOR) && i.generic_args.len() == 1 {
            let vector = TypeMeta::Parameterized {
                namespace: WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
                name: "IVector".into(),
                piid: PIID_IVECTOR.into(),
                args: i.generic_args.clone(),
            };
            if !known.contains(&type_dependency_identity(
                &vector,
                preserve_semantic_identity,
            )) {
                param_out.push(vector);
            }
        }
    }
}

// --- Internal helpers ---

/// Well-known PIIDs for generic interfaces whose GuidAttribute can't be read via extract_iid.
/// Expand winmd paths by discovering sibling .winmd files in the same directories.
/// Returns a new `;`-separated path string with siblings appended.
pub fn expand_winmd_paths(winmd_paths: &str) -> String {
    expand_winmd_paths_with_refs(winmd_paths, &[]).0
}

/// Emit files precede resolution-only references in the index. Explicit references
/// cannot become implicit emit siblings; an explicit emit wins over a duplicate ref.
pub fn expand_winmd_paths_with_refs(winmd_paths: &str, refs: &[String]) -> (String, usize) {
    let explicit: Vec<&str> = winmd_paths.split(';').filter(|s| !s.is_empty()).collect();

    let mut all_paths: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // Add explicit paths first
    for p in &explicit {
        let canonical = Path::new(p)
            .canonicalize()
            .map(|c| c.to_string_lossy().to_string())
            .unwrap_or_else(|_| p.to_string());
        if seen.insert(canonical.clone()) {
            all_paths.push(p.to_string());
        }
    }

    let mut references = Vec::new();
    for path in refs {
        let canonical = Path::new(path)
            .canonicalize()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.clone());
        if seen.insert(canonical) {
            references.push(path.clone());
        }
    }

    // Scan sibling .winmd files in the same directories
    let mut scanned_dirs: HashSet<String> = HashSet::new();
    for p in &explicit {
        if let Some(parent) = Path::new(p).parent() {
            let dir_key = parent
                .canonicalize()
                .map(|c| c.to_string_lossy().to_string())
                .unwrap_or_else(|_| parent.to_string_lossy().to_string());
            if !scanned_dirs.insert(dir_key) {
                continue;
            }
            if let Ok(entries) = std::fs::read_dir(parent) {
                let mut siblings = entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.extension()
                            .map_or(false, |ext| ext.eq_ignore_ascii_case("winmd"))
                    })
                    .collect::<Vec<_>>();
                siblings.sort_by(|left, right| {
                    let left = left.to_string_lossy();
                    let right = right.to_string_lossy();
                    left.to_ascii_lowercase()
                        .cmp(&right.to_ascii_lowercase())
                        .then_with(|| left.cmp(&right))
                });
                for path in siblings {
                    let canonical = path
                        .canonicalize()
                        .map(|c| c.to_string_lossy().to_string())
                        .unwrap_or_else(|_| path.to_string_lossy().to_string());
                    if seen.insert(canonical) {
                        eprintln!("Auto-discovered sibling winmd: {}", path.display());
                        all_paths.push(path.to_string_lossy().to_string());
                    }
                }
            }
        }
    }

    let emit_files = all_paths.len();
    all_paths.extend(references);
    (all_paths.join(";"), emit_files)
}

pub(crate) fn load_index(winmd_paths: &str) -> Option<reader::Index> {
    try_load_index(winmd_paths).ok().flatten()
}

pub(crate) fn try_load_index(winmd_paths: &str) -> Result<Option<reader::Index>, String> {
    load_index_from_paths(winmd_paths, true)
}

fn load_index_from_paths(
    winmd_paths: &str,
    skip_missing: bool,
) -> Result<Option<reader::Index>, String> {
    let paths: Vec<&str> = winmd_paths.split(';').filter(|s| !s.is_empty()).collect();
    if paths.is_empty() {
        eprintln!("warning: no winmd paths provided");
        return Ok(None);
    }
    let mut files = Vec::with_capacity(paths.len());
    for path in &paths {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if skip_missing && error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("warning: failed to read winmd file: {path}");
                continue;
            }
            Err(error) => {
                return Err(format!("Failed to read WinMD file `{path}`: {error}"));
            }
        };
        crate::win32_metadata::validate_winmd_bytes(&bytes)
            .map_err(|error| format!("Failed to validate WinMD `{path}`: {error}"))?;
        let file = reader::File::new(bytes)
            .ok_or_else(|| format!("Failed to parse WinMD file `{path}`"))?;
        files.push(file);
    }
    if files.is_empty() {
        if paths.len() > 1 {
            eprintln!(
                "warning: none of the {} winmd files could be loaded",
                paths.len()
            );
        }
        Ok(None)
    } else {
        Ok(Some(reader::Index::new(files)))
    }
}

fn parse_class_from_ctx(
    ctx: ParseContext<'_>,
    namespace: &str,
    name: &str,
) -> Result<Option<ClassMeta>, String> {
    let index = ctx.index;
    let Some(def) = index.get(namespace, name).next() else {
        return Ok(None);
    };
    let full_name = format!("{}.{}", namespace, name);
    let is_sealed = def
        .flags()
        .contains(windows_metadata::TypeAttributes::Sealed);
    let base_class = def.extends().and_then(|base| {
        let namespace = base.namespace().to_string();
        let name = base.name().to_string();
        (!(namespace == "System" && name == "Object")).then_some(TypeRef {
            namespace,
            name,
            kind: TypeKind::Class,
        })
    });

    let mut default_interface = parse_default_interface(ctx, &def)?;
    let mut factory_interfaces = Vec::new();
    let mut static_interfaces = Vec::new();
    let mut generic_required_interfaces = Vec::new();
    let mut overridable_interfaces = Vec::new();
    let mut has_default_constructor = false;
    let mut constructors = Vec::new();
    let mut is_agile = false;

    // 1. Collect all required and overridable interfaces
    let mut required_iface_names: Vec<(String, String)> = Vec::new();
    for iface_impl in def.interface_impls() {
        if iface_impl.has_attribute("DefaultAttribute")
            && !iface_impl.has_attribute("OverridableAttribute")
        {
            continue;
        }
        let iface_tn = decode_closed_interface_impl(&full_name, "InterfaceImpl", &iface_impl)?;
        let iface_ty = windows_metadata::Type::Name(iface_tn.clone());
        let (iface_ns, iface_name) = (iface_tn.namespace, iface_tn.name);

        if iface_impl.has_attribute("OverridableAttribute") {
            if let Some(iface_meta) = parse_interface_type(ctx, &iface_ty)?
                && !overridable_interfaces
                    .iter()
                    .any(|existing| same_interface_identity(existing, &iface_meta))
            {
                overridable_interfaces.push(iface_meta);
            }
            continue;
        }
        if iface_impl.has_attribute("DefaultAttribute") {
            continue;
        }
        if !iface_tn.generics.is_empty() {
            if let Some(iface_meta) = parse_interface_type(ctx, &iface_ty)? {
                push_unique_interface(&mut generic_required_interfaces, iface_meta);
            }
        } else {
            // Non-default required interface (e.g. ILanguageModel2, versioned interfaces)
            required_iface_names.push((iface_ns, iface_name));
        }
    }

    // 1a. Walk ancestor classes and inherit their interfaces. In WinRT the runtime
    // reaches parent-class members via QI on the child instance — but each parent's
    // interface_impls are only listed on the parent's TypeDef, not repeated on the
    // child. So we walk def.extends() ourselves and flatten every
    // ancestor interface onto this class's required_interfaces. Without this,
    // Button.background (from Control), ScrollViewer.content (from ContentControl),
    // and every other inherited member is silently absent from the wrapper class.
    let mut ancestor_key: Option<(String, String)> = def
        .extends()
        .map(|e| (e.namespace().to_string(), e.name().to_string()));
    // The documentation lists inherited members under the class declaring them.
    let mut documentation_owners = vec![full_name.clone()];
    let mut ancestor_classes = Vec::new();
    while let Some((ext_ns, ext_name)) = ancestor_key.take() {
        if ext_ns == "System" && ext_name == "Object" {
            break;
        }
        let parent_def = match index.get(&ext_ns, &ext_name).next() {
            Some(d) => d,
            None => break,
        };
        ancestor_classes.push(TypeRef {
            namespace: ext_ns.clone(),
            name: ext_name.clone(),
            kind: TypeKind::Class,
        });
        let parent_owner = format!("{ext_ns}.{ext_name}");
        documentation_owners.push(parent_owner.clone());
        let _ = find_default_interface_type(&parent_def, ctx)?;
        for iface_impl in parent_def.interface_impls() {
            let tn = decode_closed_interface_impl(&parent_owner, "InterfaceImpl", &iface_impl)?;
            let iface_ty = windows_metadata::Type::Name(tn.clone());
            if iface_impl.has_attribute("OverridableAttribute") {
                if let Some(iface_meta) = parse_interface_type(ctx, &iface_ty)?
                    && !overridable_interfaces
                        .iter()
                        .any(|existing| same_interface_identity(existing, &iface_meta))
                {
                    overridable_interfaces.push(iface_meta);
                }
                continue;
            }
            if !tn.generics.is_empty() {
                // Do not fall back to the open generic definition: a failed
                // resolution would register the wrong IID and method types.
                if let Some(iface_meta) = parse_interface_type(ctx, &iface_ty)?
                    && !default_interface
                        .as_ref()
                        .is_some_and(|default| same_interface_identity(default, &iface_meta))
                {
                    push_unique_interface(&mut generic_required_interfaces, iface_meta);
                }
                continue;
            }
            let key = (tn.namespace, tn.name);
            if default_interface.as_ref().is_some_and(|default| {
                default.generic_piid.is_none()
                    && default.namespace == key.0
                    && default.name == key.1
            }) {
                continue;
            }
            if required_iface_names.iter().any(|k| k == &key) {
                continue;
            }
            required_iface_names.push(key);
        }
        ancestor_key = parent_def
            .extends()
            .map(|e| (e.namespace().to_string(), e.name().to_string()));
    }

    // 1b. Parse required interfaces (e.g. ILanguageModel2, versioned interfaces)
    // These contain instance methods accessible on the class, but on separate COM interfaces.
    let mut required_interfaces = Vec::new();
    let mut implemented_interfaces = Vec::new();
    let mut seen_implemented = HashSet::new();
    let mut record_implemented = |iface: &InterfaceMeta| {
        let typ = if let Some(piid) = &iface.generic_piid {
            let generic_name = iface.generic_name.clone().unwrap_or_else(|| {
                iface
                    .name
                    .split('_')
                    .next()
                    .unwrap_or(&iface.name)
                    .to_string()
            });
            TypeMeta::Parameterized {
                namespace: iface.namespace.clone(),
                name: generic_name,
                piid: piid.clone(),
                args: iface.generic_args.clone(),
            }
        } else {
            TypeMeta::Interface {
                namespace: iface.namespace.clone(),
                name: iface.name.clone(),
                iid: iface.iid.clone(),
            }
        };
        if seen_implemented.insert(typ.type_identity()) {
            implemented_interfaces.push(typ);
        }
        for req in &iface.implementation_metadata.required_interfaces {
            if seen_implemented.insert(req.type_identity()) {
                implemented_interfaces.push(req.clone());
            }
        }
    };
    if let Some(default) = &default_interface {
        record_implemented(default);
    }
    for (ns, iname) in &required_iface_names {
        if let Some(req_iface) = parse_interface(ctx, ns, iname)? {
            record_implemented(&req_iface);
            if !req_iface.methods.is_empty() {
                push_unique_interface(&mut required_interfaces, req_iface);
            }
        }
    }
    for interface in generic_required_interfaces {
        record_implemented(&interface);
        if !default_interface
            .as_ref()
            .is_some_and(|default| same_interface_identity(default, &interface))
        {
            push_unique_interface(&mut required_interfaces, interface);
        }
    }
    implemented_interfaces.sort_by_key(|typ| typ.type_identity());

    // 2. Find factory/static/default-constructor from class-level attributes
    for attr in def.attributes() {
        let attr_name = attr.ctor().parent().name().to_string();
        if !matches!(
            attr_name.as_str(),
            "ActivatableAttribute"
                | "MarshalingBehaviorAttribute"
                | "StaticAttribute"
                | "ComposableAttribute"
        ) {
            continue;
        }
        let values = attr.value();

        if attr_name == "ActivatableAttribute" {
            match values.first() {
                Some((_, windows_metadata::Value::Utf8(iface_full_name))) => {
                    // Factory interface specified
                    if let Some((ns, n)) = split_full_name(iface_full_name) {
                        if let Some(iface_meta) = parse_interface(ctx, ns, n)? {
                            factory_interfaces.push(iface_meta);
                            push_unique_constructor(
                                &mut constructors,
                                ConstructorMeta {
                                    kind: ConstructorKind::FactoryActivation,
                                    factory_interface: Some(TypeRef {
                                        namespace: ns.to_string(),
                                        name: n.to_string(),
                                        kind: TypeKind::Interface,
                                    }),
                                },
                            );
                        }
                    }
                }
                Some((_, windows_metadata::Value::U32(_)))
                | Some((_, windows_metadata::Value::I32(_))) => {
                    // No factory interface — this is a default (parameterless) constructor
                    has_default_constructor = true;
                    push_unique_constructor(
                        &mut constructors,
                        ConstructorMeta {
                            kind: ConstructorKind::DefaultActivation,
                            factory_interface: None,
                        },
                    );
                }
                // Unknown or malformed activation metadata must fail closed.
                // Inferring a default constructor here makes system-returned
                // classes user-constructible.
                _ => {}
            }
        } else if attr_name == "MarshalingBehaviorAttribute" {
            is_agile = values.first().is_some_and(|(_, value)| {
                matches!(
                    value,
                    windows_metadata::Value::I32(2) | windows_metadata::Value::U32(2)
                )
            });
        } else if attr_name == "StaticAttribute" {
            if let Some((_, windows_metadata::Value::Utf8(iface_full_name))) = values.first() {
                if let Some((ns, n)) = split_full_name(iface_full_name) {
                    if let Some(iface_meta) = parse_interface(ctx, ns, n)? {
                        static_interfaces.push(iface_meta);
                    }
                }
            }
        } else if attr_name == "ComposableAttribute" {
            // Composable: project the exclusive factory as a regular factory.
            if let Some((_, windows_metadata::Value::Utf8(iface_full_name))) = values.first() {
                if let Some((ns, n)) = split_full_name(iface_full_name) {
                    if let Some(iface_meta) = parse_interface(ctx, ns, n)? {
                        factory_interfaces.push(iface_meta);
                        push_unique_constructor(
                            &mut constructors,
                            ConstructorMeta {
                                kind: composable_constructor_kind(
                                    values.get(1).map(|(_, value)| value),
                                ),
                                factory_interface: Some(TypeRef {
                                    namespace: ns.to_string(),
                                    name: n.to_string(),
                                    kind: TypeKind::Interface,
                                }),
                            },
                        );
                    }
                }
            }
        }
    }

    let class_deprecated = extract_deprecated(&def);
    for interface in default_interface
        .iter_mut()
        .chain(required_interfaces.iter_mut())
        .chain(factory_interfaces.iter_mut())
        .chain(static_interfaces.iter_mut())
    {
        let iface_deprecated = interface.deprecated.clone();
        for method in &mut interface.methods {
            method.documented_null_result |= documentation_owners
                .iter()
                .any(|owner| crate::documented_nulls::documents_null_result(owner, method));
            if class_deprecated.is_none() && method.deprecated.is_none() {
                method.deprecated = iface_deprecated.clone();
            }
        }
    }

    Ok(Some(ClassMeta {
        name: name.to_string(),
        namespace: namespace.to_string(),
        full_name,
        base_class,
        ancestor_classes,
        default_interface,
        required_interfaces,
        implemented_interfaces,
        overridable_interfaces,
        factory_interfaces,
        static_interfaces,
        has_default_constructor,
        constructors,
        is_referenced_as_value: false,
        is_sealed,
        is_agile,
        doc: None,
        deprecated: class_deprecated,
    }))
}

fn extract_deprecated<'a>(item: &impl HasAttributes<'a>) -> Option<String> {
    item.find_attribute("DeprecatedAttribute").map(|attr| {
        attr.value()
            .into_iter()
            .next()
            .and_then(|(_, val)| match val {
                windows_metadata::Value::Utf8(s) if !s.is_empty() => Some(s),
                _ => None,
            })
            .unwrap_or_else(|| "Deprecated".to_string())
    })
}

fn push_unique_constructor(constructors: &mut Vec<ConstructorMeta>, constructor: ConstructorMeta) {
    if !constructors.contains(&constructor) {
        constructors.push(constructor);
    }
}

fn composable_constructor_kind(value: Option<&windows_metadata::Value>) -> ConstructorKind {
    let value = match value {
        Some(windows_metadata::Value::I32(value)) => Some(*value),
        Some(windows_metadata::Value::U32(value)) => i32::try_from(*value).ok(),
        Some(windows_metadata::Value::AttributeEnum(_, value)) => Some(*value),
        _ => None,
    };

    match value {
        Some(2) => ConstructorKind::PublicComposition,
        _ => ConstructorKind::ProtectedComposition,
    }
}

fn split_full_name(full_name: &str) -> Option<(&str, &str)> {
    let dot_pos = full_name.rfind('.')?;
    Some((&full_name[..dot_pos], &full_name[dot_pos + 1..]))
}

fn parse_interface(
    ctx: ParseContext<'_>,
    namespace: &str,
    name: &str,
) -> Result<Option<InterfaceMeta>, String> {
    if let Some(caches) = ctx.caches {
        if let Some(cached) = caches
            .borrow()
            .interfaces
            .get(&(namespace.to_string(), name.to_string()))
        {
            return Ok(cached.clone());
        }
    }
    let parsed = match ctx.index.get(namespace, name).next() {
        Some(def) => {
            let iid = extract_iid(&def)?.unwrap_or_default();
            parse_interface_methods(ctx, &def, name, namespace, &iid, &[])?
        }
        None => None,
    };
    if let Some(caches) = ctx.caches {
        caches
            .borrow_mut()
            .interfaces
            .insert((namespace.to_string(), name.to_string()), parsed.clone());
    }
    Ok(parsed)
}

/// The parsed methods that the documentation lists under `namespace.name`:
/// the members of a class's interfaces, or an interface's own members.
#[cfg(test)]
pub(crate) fn documented_owner_methods(
    index: &reader::Index,
    namespace: &str,
    name: &str,
) -> Vec<MethodMeta> {
    let ctx = ParseContext::uncached(index);
    let Some(def) = index.get(namespace, name).next() else {
        return Vec::new();
    };
    if def.extends().is_none() {
        return parse_interface(ctx, namespace, name)
            .expect("valid interface metadata")
            .map(|interface| interface.methods)
            .unwrap_or_default();
    }
    parse_class_from_ctx(ctx, namespace, name)
        .expect("valid class metadata")
        .map(|class| {
            class
                .default_interface
                .into_iter()
                .chain(class.required_interfaces)
                .chain(class.factory_interfaces)
                .chain(class.static_interfaces)
                .flat_map(|interface| interface.methods)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_interface_type(
    ctx: ParseContext<'_>,
    interface_type: &windows_metadata::Type,
) -> Result<Option<InterfaceMeta>, String> {
    let windows_metadata::Type::Name(type_name) = interface_type else {
        return Ok(None);
    };
    if type_name.generics.is_empty() {
        return parse_interface(ctx, &type_name.namespace, &type_name.name);
    }
    if type_name.generics.iter().any(contains_open_generic) {
        return Ok(None);
    }

    let TypeMeta::Parameterized {
        namespace,
        name,
        piid,
        args,
    } = resolve_named_type(
        &type_name.namespace,
        &type_name.name,
        &type_name.generics,
        ctx,
        &[],
    )?
    else {
        return Ok(None);
    };
    if piid.is_empty() || args.iter().any(|arg| !is_resolved_generic_arg(arg)) {
        return Ok(None);
    }
    let concrete_name = make_parameterized_name(&name, &args);
    parse_parameterized_interface(ctx, &namespace, &name, &concrete_name, &piid, &args)
}

fn contains_open_generic(typ: &windows_metadata::Type) -> bool {
    match typ {
        windows_metadata::Type::Generic(_) => true,
        windows_metadata::Type::Name(name) => name.generics.iter().any(contains_open_generic),
        windows_metadata::Type::Array(inner)
        | windows_metadata::Type::ArrayRef(inner)
        | windows_metadata::Type::ConstRef(inner)
        | windows_metadata::Type::PtrMut(inner, _)
        | windows_metadata::Type::PtrConst(inner, _)
        | windows_metadata::Type::ArrayFixed(inner, _) => contains_open_generic(inner),
        _ => false,
    }
}

fn is_resolved_generic_arg(typ: &TypeMeta) -> bool {
    match typ {
        TypeMeta::Interface { iid, .. } | TypeMeta::Delegate { iid, .. } => !iid.is_empty(),
        TypeMeta::RuntimeClass {
            default_interface, ..
        } => default_interface
            .as_deref()
            .is_some_and(is_resolved_generic_arg),
        TypeMeta::Parameterized { piid, args, .. } => {
            !piid.is_empty() && args.iter().all(is_resolved_generic_arg)
        }
        TypeMeta::Array(inner)
        | TypeMeta::AsyncOperation(inner)
        | TypeMeta::AsyncActionWithProgress(inner) => is_resolved_generic_arg(inner),
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            is_resolved_generic_arg(result) && is_resolved_generic_arg(progress)
        }
        TypeMeta::Struct { fields, .. } => fields
            .iter()
            .all(|field| is_resolved_generic_arg(&field.typ)),
        _ => true,
    }
}

/// Parse a parameterized interface definition (e.g. IVector`1) from winmd,
/// substituting generic type parameters with concrete types.
/// Returns an InterfaceMeta with a mangled name like "IVector_String".
fn parse_parameterized_interface(
    ctx: ParseContext<'_>,
    namespace: &str,
    generic_name: &str,
    concrete_name: &str,
    piid: &str,
    generic_args: &[TypeMeta],
) -> Result<Option<InterfaceMeta>, String> {
    let cache_key = ctx.caches.map(|_| {
        (
            namespace.to_string(),
            generic_name.to_string(),
            concrete_name.to_string(),
            piid.to_string(),
            generic_args.to_vec(),
        )
    });
    if let (Some(caches), Some(key)) = (ctx.caches, cache_key.as_ref()) {
        if let Some(cached) = caches.borrow().parameterized_interfaces.get(key) {
            return Ok(cached.clone());
        }
    }
    let trimmed_name = generic_name.split('`').next().unwrap_or(generic_name);
    let def = ctx
        .index
        .get(namespace, trimmed_name)
        .find(|candidate| candidate.generic_params().count() == generic_args.len());
    let parsed = match def {
        Some(def) => {
            match parse_interface_methods(ctx, &def, concrete_name, namespace, piid, generic_args)?
            {
                Some(mut interface) => {
                    interface.generic_name = Some(generic_name.to_string());
                    Some(interface)
                }
                None => None,
            }
        }
        None => None,
    };
    if let (Some(caches), Some(key)) = (ctx.caches, cache_key) {
        caches
            .borrow_mut()
            .parameterized_interfaces
            .insert(key, parsed.clone());
    }
    Ok(parsed)
}

fn interface_meta_type_identity(typ: &TypeMeta) -> Option<(String, String)> {
    match typ {
        TypeMeta::Interface {
            namespace, name, ..
        } => Some((namespace.clone(), name.clone())),
        TypeMeta::Parameterized {
            namespace,
            name,
            args,
            ..
        } => Some((namespace.clone(), make_parameterized_name(name, args))),
        _ => None,
    }
}

fn parse_interface_meta_type(
    ctx: ParseContext<'_>,
    typ: &TypeMeta,
) -> Result<Option<InterfaceMeta>, String> {
    match typ {
        TypeMeta::Interface {
            namespace, name, ..
        } => parse_interface(ctx, namespace, name),
        TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } => {
            let concrete_name = make_parameterized_name(name, args);
            parse_parameterized_interface(ctx, namespace, name, &concrete_name, piid, args)
        }
        _ => Ok(None),
    }
}

fn collect_interface_base_closure(
    ctx: ParseContext<'_>,
    interface: &InterfaceMeta,
    identities: &mut HashSet<(String, String)>,
) -> Result<(), String> {
    for base in &interface.base_interfaces {
        let Some(identity) = interface_meta_type_identity(base) else {
            continue;
        };
        if identities.insert(identity)
            && let Some(base_interface) = parse_interface_meta_type(ctx, base)?
        {
            collect_interface_base_closure(ctx, &base_interface, identities)?;
        }
    }
    Ok(())
}

/// Core interface parsing: extract methods from a TypeDef, optionally substituting generics.
fn parse_interface_methods(
    ctx: ParseContext<'_>,
    def: &reader::TypeDef,
    output_name: &str,
    namespace: &str,
    iid: &str,
    generic_args: &[TypeMeta],
) -> Result<Option<InterfaceMeta>, String> {
    let index = ctx.index;
    let winmd_generics: Vec<windows_metadata::Type> =
        generic_args.iter().map(type_meta_to_winmd_type).collect();
    // The documentation lists interface members under the interface
    // definition, e.g. `Windows.Foundation.Collections.IVector`1`.
    let documentation_owner = format!("{namespace}.{}", def.name());

    let mut methods = Vec::new();
    let mut implementation_metadata = InterfaceImplementationMetadata {
        is_generic_definition: def.generic_params().next().is_some() && generic_args.is_empty(),
        ..Default::default()
    };
    if !def
        .flags()
        .contains(windows_metadata::TypeAttributes::WindowsRuntime)
    {
        implementation_metadata
            .diagnostics
            .push("not a Windows Runtime interface; Classic COM uses a separate planner".into());
    }
    let delegate = is_delegate_definition(def);
    for (i, method) in def.methods().enumerate() {
        if delegate && method.name() == ".ctor" {
            // A CLR delegate constructor identifies the metadata type, but is
            // not a native method and its Object/IntPtr parameters are not ABI inputs.
            methods.push(MethodMeta {
                name: ".ctor".into(),
                raw_name: ".ctor".into(),
                ..Default::default()
            });
            continue;
        }
        if delegate && method.name() != "Invoke" {
            implementation_metadata.diagnostics.push(format!(
                "unexpected WinRT delegate member {}",
                method.name()
            ));
            continue;
        }
        let vtable_index = if delegate { 3 } else { 6 + i };
        if def
            .flags()
            .contains(windows_metadata::TypeAttributes::WindowsRuntime)
        {
            implementation_metadata.diagnostics.extend(
                raw_signature::implementation_diagnostics(&method)
                    .into_iter()
                    .map(|reason| format!("{}: {reason}", method.name())),
            );
        }
        let sig = method.signature(&winmd_generics);
        if sig.flags != windows_metadata::MethodCallAttributes::HASTHIS {
            implementation_metadata.diagnostics.push(format!(
                "{} requires a non-generic instance WinRT calling convention",
                method.name()
            ));
        }
        if method
            .impl_flags()
            .contains(windows_metadata::MethodImplAttributes::PreserveSig)
        {
            implementation_metadata.diagnostics.push(format!(
                "{} has a direct native return rather than the WinRT HRESULT convention",
                method.name()
            ));
        }
        for (position, typ) in sig.types.iter().enumerate() {
            if let Err(reason) =
                validate_implementation_metadata_type(typ, index, generic_args, &mut HashSet::new())
            {
                implementation_metadata.diagnostics.push(format!(
                    "{} parameter {}: {reason}",
                    method.name(),
                    position + 1
                ));
            } else {
                collect_implementation_delegates(
                    typ,
                    ctx,
                    generic_args,
                    &mut implementation_metadata,
                )?;
            }
        }
        if sig.return_type != windows_metadata::Type::Void {
            if let Err(reason) = validate_implementation_metadata_type(
                &sig.return_type,
                index,
                generic_args,
                &mut HashSet::new(),
            ) {
                implementation_metadata
                    .diagnostics
                    .push(format!("{} return: {reason}", method.name()));
            } else {
                collect_implementation_delegates(
                    &sig.return_type,
                    ctx,
                    generic_args,
                    &mut implementation_metadata,
                )?;
            }
        }

        let raw_name = method.name().to_string();
        let overload_name = method.find_attribute("OverloadAttribute").and_then(|a| {
            a.value().into_iter().next().and_then(|(_, v)| match v {
                windows_metadata::Value::Utf8(s) => Some(s),
                _ => None,
            })
        });
        let method_name = overload_name.unwrap_or_else(|| raw_name.clone());

        let mut params = Vec::new();
        let param_defs: Vec<_> = method.params().filter(|p| p.sequence() > 0).collect();
        if param_defs.len() != sig.types.len() {
            implementation_metadata.diagnostics.push(format!(
                "{}: incomplete parameter contracts ({} types, {} parameter records)",
                method.name(),
                sig.types.len(),
                param_defs.len()
            ));
        }
        let mut clr_sig_types: Vec<String> = Vec::new();
        for (j, param_def) in param_defs.iter().enumerate() {
            if j < sig.types.len() {
                clr_sig_types.push(clr_type_name(&sig.types[j]));
                let typ = map_winmd_type_with_generics_ctx(&sig.types[j], ctx, generic_args)?;
                let is_out = param_def
                    .flags()
                    .contains(windows_metadata::ParamAttributes::Out);
                if !is_out && matches!(sig.types[j], windows_metadata::Type::ArrayRef(_)) {
                    implementation_metadata.diagnostics.push(format!(
                        "{} parameter {}: ReceiveArray requires an Out contract",
                        method.name(),
                        param_def.name()
                    ));
                }
                if is_out
                    && param_def
                        .flags()
                        .contains(windows_metadata::ParamAttributes::In)
                {
                    implementation_metadata.diagnostics.push(format!(
                        "{} parameter {}: InOut is not a WinRT implementation contract",
                        method.name(),
                        param_def.name()
                    ));
                }
                let direction = if is_out {
                    if matches!(sig.types[j], windows_metadata::Type::Array(_)) {
                        // [out] Array = FillArray (caller allocates buffer, callee fills)
                        ParamDirection::OutFill
                    } else {
                        ParamDirection::Out
                    }
                } else {
                    ParamDirection::In
                };
                params.push(ParamMeta {
                    name: param_def.name().to_string(),
                    typ,
                    direction,
                });
            }
        }

        let return_type = if sig.return_type == windows_metadata::Type::Void {
            None
        } else {
            Some(map_winmd_type_with_generics_ctx(
                &sig.return_type,
                ctx,
                generic_args,
            )?)
        };

        let raw_signature_key = if clr_sig_types.is_empty() {
            "()".to_string()
        } else {
            format!("({})", clr_sig_types.join(","))
        };

        let element_access = collection_element_access(namespace, def.name(), &raw_name);
        let collection_inputs = collection_input_roles(namespace, def.name(), &raw_name);
        let contract_nullable_outputs =
            collection_nullable_output_indices(namespace, def.name(), &raw_name);
        // The SDK declares bytesWritten as an ordinary out rather than a retval.
        // https://learn.microsoft.com/uwp/api/windows.networking.xboxlive.xboxlivedeviceaddress.getsnapshotasbytes
        let explicit_fill_count = iid.eq_ignore_ascii_case("f5bbd279-3c86-4b57-a31a-b9462408fd01")
            && vtable_index == 10
            && raw_name == "GetSnapshotAsBytes"
            && sig.flags == windows_metadata::MethodCallAttributes::HASTHIS
            && return_type.is_none()
            && matches!(sig.types.as_slice(), [windows_metadata::Type::Array(element), windows_metadata::Type::U32] if **element == windows_metadata::Type::U8)
            && param_defs.len() == 2
            && param_defs
                .iter()
                .all(|p| p.flags() == windows_metadata::ParamAttributes::Out);
        let mut method_meta = MethodMeta {
            explicit_fill_count,
            name: method_name.clone(),
            vtable_index,
            params,
            return_type,
            is_property_getter: method_name.starts_with("get_"),
            is_property_setter: method_name.starts_with("put_"),
            is_event_add: method_name.starts_with("add_"),
            is_event_remove: method_name.starts_with("remove_"),
            raw_name,
            raw_signature_key,
            doc: None,
            deprecated: extract_deprecated(&method),
            param_docs: std::collections::HashMap::new(),
            returns_doc: None,
            documented_null_result: false,
            element_access,
            collection_inputs,
            contract_nullable_outputs,
        };
        method_meta.documented_null_result =
            crate::documented_nulls::documents_null_result(&documentation_owner, &method_meta);
        methods.push(method_meta);
    }

    let (generic_piid, generic_args_vec) = if !generic_args.is_empty() {
        (Some(iid.to_string()), generic_args.to_vec())
    } else {
        (None, Vec::new())
    };
    let mut base_interfaces = Vec::new();
    for interface_impl in def.interface_impls() {
        let interface_type = interface_impl.interface(&winmd_generics);
        let reference = match map_winmd_type_with_generics_ctx(&interface_type, ctx, generic_args)?
        {
            typ @ TypeMeta::Interface { .. } | typ @ TypeMeta::Parameterized { .. } => Some(typ),
            _ => None,
        };
        if let Some(reference) = reference {
            let name = type_meta_short_name(&reference);
            if name != output_name
                && name != "IInspectable"
                && name != "IUnknown"
                && !base_interfaces.contains(&reference)
            {
                base_interfaces.push(reference);
            }
        }
    }
    let closures = base_interfaces
        .iter()
        .map(|base| {
            let mut identities = HashSet::new();
            if let Some(interface) = parse_interface_meta_type(ctx, base)? {
                collect_interface_base_closure(ctx, &interface, &mut identities)?;
            }
            Ok(identities)
        })
        .collect::<Result<Vec<_>, String>>()?;
    base_interfaces = base_interfaces
        .into_iter()
        .enumerate()
        .filter(|(index, base)| {
            let identity = interface_meta_type_identity(base);
            !closures.iter().enumerate().any(|(other, closure)| {
                other != *index && identity.as_ref().is_some_and(|id| closure.contains(id))
            })
        })
        .map(|(_, base)| base)
        .collect();
    let mut pending = std::collections::VecDeque::from_iter(
        def.interface_impls()
            .map(|base| base.interface(&winmd_generics)),
    );
    let mut seen_requirements = HashSet::new();
    let mut ordered_requirements = Vec::new();
    while let Some(required) = pending.pop_front() {
        let windows_metadata::Type::Name(named) = &required else {
            implementation_metadata
                .diagnostics
                .push("unknown required interface contract".into());
            continue;
        };
        let typ = map_winmd_type_with_generics_ctx(&required, ctx, generic_args)?;
        if matches!(&typ, TypeMeta::Interface { iid, .. } if
            iid.eq_ignore_ascii_case("00000000-0000-0000-c000-000000000046")
                || iid.eq_ignore_ascii_case("af86e2e0-b12d-4c6a-9c5a-d7aa65101e90"))
        {
            continue;
        }
        if !seen_requirements.insert(typ.type_identity()) {
            continue;
        }
        ordered_requirements.push(typ.clone());
        implementation_metadata.required_interfaces.push(typ);
        let lookup_name = named.name.split('`').next().unwrap_or(&named.name);
        if let Some(required_def) = index.get(&named.namespace, lookup_name).next() {
            pending.extend(
                required_def
                    .interface_impls()
                    .map(|base| base.interface(&named.generics)),
            );
        } else {
            implementation_metadata.diagnostics.push(format!(
                "required interface {}.{} is not present in loaded metadata",
                named.namespace, named.name
            ));
        }
    }
    implementation_metadata
        .required_interfaces
        .sort_by_key(|typ| typ.type_identity());
    let mut required_interfaces = Vec::new();
    if !implementation_metadata.is_generic_definition {
        for req_typ in &ordered_requirements {
            if let Some(mut req_iface) = parse_interface_meta_type(ctx, req_typ)? {
                if req_iface.namespace == namespace && req_iface.name == output_name {
                    continue;
                }
                req_iface.required_interfaces.clear();
                push_unique_interface(&mut required_interfaces, req_iface);
            }
        }
    }
    Ok(Some(InterfaceMeta {
        name: output_name.to_string(),
        namespace: namespace.to_string(),
        iid: iid.to_string(),
        base_interfaces,
        required_interfaces,
        methods,
        generic_piid,
        generic_name: None,
        generic_args: generic_args_vec,
        implementation_metadata,
        doc: None,
        deprecated: extract_deprecated(def),
    }))
}

fn collect_implementation_delegates(
    typ: &windows_metadata::Type,
    ctx: ParseContext<'_>,
    generic_args: &[TypeMeta],
    output: &mut InterfaceImplementationMetadata,
) -> Result<(), String> {
    use windows_metadata::Type;
    let index = ctx.index;
    match typ {
        Type::Array(inner) | Type::ArrayRef(inner) => {
            collect_implementation_delegates(inner, ctx, generic_args, output)?;
        }
        Type::Name(named) => {
            for argument in &named.generics {
                collect_implementation_delegates(argument, ctx, generic_args, output)?;
            }
            let lookup_name = named.name.split('`').next().unwrap_or(&named.name);
            let Some(def) = index.get(&named.namespace, lookup_name).next() else {
                return Ok(());
            };
            if def
                .extends()
                .is_some_and(|base| base.namespace() == "System" && base.name() == "ValueType")
            {
                for field in def.fields() {
                    collect_implementation_delegates(&field.ty(), ctx, generic_args, output)?;
                }
                return Ok(());
            }
            if !def.extends().is_some_and(|base| {
                base.namespace() == "System"
                    && matches!(base.name(), "Delegate" | "MulticastDelegate")
            }) {
                return Ok(());
            }
            let delegate_type = map_winmd_type_with_generics_ctx(typ, ctx, generic_args)?;
            if output
                .delegates
                .iter()
                .any(|delegate| delegate.typ == delegate_type)
            {
                return Ok(());
            }
            let Some(invoke) = def.methods().find(|method| method.name() == "Invoke") else {
                output.diagnostics.push(format!(
                    "{}.{} has no delegate Invoke contract",
                    named.namespace, named.name
                ));
                return Ok(());
            };
            output.diagnostics.extend(
                raw_signature::implementation_diagnostics(&invoke)
                    .into_iter()
                    .map(|reason| format!("{}.{} Invoke: {reason}", named.namespace, named.name)),
            );
            let signature = invoke.signature(&named.generics);
            if signature.flags != windows_metadata::MethodCallAttributes::HASTHIS
                || invoke
                    .impl_flags()
                    .contains(windows_metadata::MethodImplAttributes::PreserveSig)
            {
                output.diagnostics.push(format!(
                    "{}.{} Invoke has an unsupported native calling convention",
                    named.namespace, named.name
                ));
            }
            let parameter_defs = invoke
                .params()
                .filter(|parameter| parameter.sequence() > 0)
                .collect::<Vec<_>>();
            if parameter_defs.len() != signature.types.len() {
                output.diagnostics.push(format!(
                    "{}.{} has incomplete delegate parameter contracts",
                    named.namespace, named.name
                ));
                return Ok(());
            }
            let params = parameter_defs
                .iter()
                .zip(&signature.types)
                .map(|(parameter, typ)| {
                    let out = parameter
                        .flags()
                        .contains(windows_metadata::ParamAttributes::Out);
                    if (out
                        && parameter
                            .flags()
                            .contains(windows_metadata::ParamAttributes::In))
                        || (!out && matches!(typ, Type::ArrayRef(_)))
                    {
                        output.diagnostics.push(format!(
                            "{}.{} Invoke parameter {} has an unsupported direction contract",
                            named.namespace,
                            named.name,
                            parameter.name()
                        ));
                    }
                    Ok(ParamMeta {
                        name: parameter.name().into(),
                        typ: map_winmd_type_with_generics_ctx(typ, ctx, generic_args)?,
                        direction: if out {
                            if matches!(typ, Type::Array(_)) {
                                ParamDirection::OutFill
                            } else {
                                ParamDirection::Out
                            }
                        } else {
                            ParamDirection::In
                        },
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let return_type = if signature.return_type == Type::Void {
                None
            } else {
                Some(map_winmd_type_with_generics_ctx(
                    &signature.return_type,
                    ctx,
                    generic_args,
                )?)
            };
            output.delegates.push(ImplementationDelegateMeta {
                typ: delegate_type,
                invoke: MethodMeta {
                    name: "Invoke".into(),
                    raw_name: "Invoke".into(),
                    vtable_index: 3,
                    params,
                    return_type,
                    ..Default::default()
                },
            });
            for typ in signature
                .types
                .iter()
                .chain((signature.return_type != Type::Void).then_some(&signature.return_type))
            {
                if let Err(reason) = validate_implementation_metadata_type(
                    typ,
                    index,
                    generic_args,
                    &mut HashSet::new(),
                ) {
                    output.diagnostics.push(format!(
                        "{}.{} Invoke: {reason}",
                        named.namespace, named.name
                    ));
                } else {
                    collect_implementation_delegates(typ, ctx, generic_args, output)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_implementation_metadata_type(
    typ: &windows_metadata::Type,
    index: &reader::Index,
    generic_args: &[TypeMeta],
    visiting: &mut HashSet<(String, String)>,
) -> Result<(), String> {
    use windows_metadata::Type;
    match typ {
        Type::Bool
        | Type::I8
        | Type::U8
        | Type::I16
        | Type::U16
        | Type::I32
        | Type::U32
        | Type::I64
        | Type::U64
        | Type::F32
        | Type::F64
        | Type::Char
        | Type::String
        | Type::Object => Ok(()),
        Type::Generic(position) if (*position as usize) < generic_args.len() => Ok(()),
        Type::Generic(_) => Err("open generic type has no closed ABI".into()),
        Type::Array(element) | Type::ArrayRef(element) => {
            if matches!(element.as_ref(), Type::Array(_) | Type::ArrayRef(_)) {
                return Err("nested arrays are not a WinRT array contract".into());
            }
            validate_implementation_metadata_type(element, index, generic_args, visiting)
        }
        Type::Name(named) => {
            if named.namespace == "System" && named.name == "Guid" {
                return Ok(());
            }
            let lookup_name = named.name.split('`').next().unwrap_or(&named.name);
            let Some(def) = index.get(&named.namespace, lookup_name).next() else {
                return Err(format!(
                    "unresolved type {}.{}",
                    named.namespace, named.name
                ));
            };
            if !def
                .flags()
                .contains(windows_metadata::TypeAttributes::WindowsRuntime)
            {
                return Err(format!(
                    "{}.{} is not a WinRT metadata type",
                    named.namespace, named.name
                ));
            }
            for argument in &named.generics {
                validate_implementation_metadata_type(argument, index, generic_args, visiting)?;
            }
            if def
                .extends()
                .is_some_and(|base| base.namespace() == "System" && base.name() == "ValueType")
            {
                let identity = (named.namespace.clone(), named.name.clone());
                if !visiting.insert(identity.clone()) {
                    return Err(format!(
                        "recursive struct layout {}.{}",
                        named.namespace, named.name
                    ));
                }
                if !def
                    .flags()
                    .contains(windows_metadata::TypeAttributes::SequentialLayout)
                {
                    return Err(format!(
                        "non-sequential struct layout {}.{} is unsupported",
                        named.namespace, named.name
                    ));
                }
                if let Some(layout) = def.class_layout() {
                    if layout.packing_size() != 0 || layout.class_size() != 0 {
                        return Err(format!(
                            "non-default struct layout {}.{} is unsupported",
                            named.namespace, named.name
                        ));
                    }
                }
                for field in def.fields() {
                    raw_signature::validate_implementation_field(&field).map_err(|reason| {
                        format!(
                            "field {}.{}.{}: {reason}",
                            named.namespace,
                            named.name,
                            field.name()
                        )
                    })?;
                    let field_type = field.ty();
                    if matches!(
                        field_type,
                        Type::Array(_) | Type::ArrayRef(_) | Type::ArrayFixed(_, _)
                    ) {
                        return Err(format!(
                            "array field {}.{}.{} has no WinRT value layout",
                            named.namespace,
                            named.name,
                            field.name()
                        ));
                    }
                    validate_implementation_metadata_type(
                        &field_type,
                        index,
                        generic_args,
                        visiting,
                    )
                    .map_err(|reason| format!("field {}: {reason}", field.name()))?;
                }
                visiting.remove(&identity);
            }
            Ok(())
        }
        _ => Err(format!(
            "unsupported native type {typ:?}; it cannot be treated as Object"
        )),
    }
}

/// Produce a .NET-style CLR type name for XML doc signature keys.
/// Examples: `System.Int32`, `System.String`, `Windows.Foundation.Uri`,
/// `System.String[]`, `Windows.Foundation.Collections.IVector`1<System.String>`.
fn clr_type_name(ty: &windows_metadata::Type) -> String {
    match ty {
        windows_metadata::Type::Bool => "System.Boolean".into(),
        windows_metadata::Type::Char => "System.Char".into(),
        windows_metadata::Type::I8 => "System.SByte".into(),
        windows_metadata::Type::U8 => "System.Byte".into(),
        windows_metadata::Type::I16 => "System.Int16".into(),
        windows_metadata::Type::U16 => "System.UInt16".into(),
        windows_metadata::Type::I32 => "System.Int32".into(),
        windows_metadata::Type::U32 => "System.UInt32".into(),
        windows_metadata::Type::I64 => "System.Int64".into(),
        windows_metadata::Type::U64 => "System.UInt64".into(),
        windows_metadata::Type::F32 => "System.Single".into(),
        windows_metadata::Type::F64 => "System.Double".into(),
        windows_metadata::Type::String => "System.String".into(),
        windows_metadata::Type::Object => "System.Object".into(),
        windows_metadata::Type::Array(inner) => format!("{}[]", clr_type_name(inner)),
        windows_metadata::Type::Name(tn) => {
            if tn.namespace == "System" && tn.name == "Guid" {
                "System.Guid".into()
            } else if tn.namespace.is_empty() {
                tn.name.to_string()
            } else {
                format!("{}.{}", tn.namespace, tn.name)
            }
        }
        _ => "System.Object".into(),
    }
}

/// Convert TypeMeta back to windows_metadata::Type (for passing to method.signature()).
fn type_meta_to_winmd_type(typ: &TypeMeta) -> windows_metadata::Type {
    match typ {
        TypeMeta::Bool => windows_metadata::Type::Bool,
        TypeMeta::I8 => windows_metadata::Type::I8,
        TypeMeta::U8 => windows_metadata::Type::U8,
        TypeMeta::I16 => windows_metadata::Type::I16,
        TypeMeta::U16 => windows_metadata::Type::U16,
        TypeMeta::I32 => windows_metadata::Type::I32,
        TypeMeta::U32 => windows_metadata::Type::U32,
        TypeMeta::I64 => windows_metadata::Type::I64,
        TypeMeta::U64 => windows_metadata::Type::U64,
        TypeMeta::F32 => windows_metadata::Type::F32,
        TypeMeta::F64 => windows_metadata::Type::F64,
        TypeMeta::String => windows_metadata::Type::String,
        TypeMeta::Char16 => windows_metadata::Type::Char,
        TypeMeta::Guid => windows_metadata::Type::named("System", "Guid"),
        TypeMeta::Object => windows_metadata::Type::Object,
        TypeMeta::RuntimeClass {
            namespace, name, ..
        }
        | TypeMeta::Interface {
            namespace, name, ..
        }
        | TypeMeta::Enum {
            namespace, name, ..
        }
        | TypeMeta::Struct {
            namespace, name, ..
        } => windows_metadata::Type::named(namespace, name),
        TypeMeta::Parameterized {
            namespace,
            name,
            args,
            ..
        } => windows_metadata::Type::Name(windows_metadata::TypeName {
            namespace: namespace.clone(),
            name: name.clone(),
            generics: args.iter().map(type_meta_to_winmd_type).collect(),
        }),
        TypeMeta::Array(inner) => {
            windows_metadata::Type::Array(Box::new(type_meta_to_winmd_type(inner)))
        }
        TypeMeta::AsyncAction => {
            windows_metadata::Type::named("Windows.Foundation", "IAsyncAction")
        }
        TypeMeta::AsyncOperation(inner) => {
            windows_metadata::Type::Name(windows_metadata::TypeName {
                namespace: "Windows.Foundation".to_string(),
                name: "IAsyncOperation`1".to_string(),
                generics: vec![type_meta_to_winmd_type(inner)],
            })
        }
        TypeMeta::AsyncActionWithProgress(progress) => {
            windows_metadata::Type::Name(windows_metadata::TypeName {
                namespace: "Windows.Foundation".to_string(),
                name: "IAsyncActionWithProgress`1".to_string(),
                generics: vec![type_meta_to_winmd_type(progress)],
            })
        }
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            windows_metadata::Type::Name(windows_metadata::TypeName {
                namespace: "Windows.Foundation".to_string(),
                name: "IAsyncOperationWithProgress`2".to_string(),
                generics: vec![
                    type_meta_to_winmd_type(result),
                    type_meta_to_winmd_type(progress),
                ],
            })
        }
        TypeMeta::Delegate {
            namespace, name, ..
        } => windows_metadata::Type::named(namespace, name),
    }
}

fn format_type_def_name(def: &reader::TypeDef) -> String {
    let namespace = def.namespace();
    if namespace.is_empty() {
        def.name().to_string()
    } else {
        format!("{namespace}.{}", def.name())
    }
}

fn format_winmd_type(typ: &windows_metadata::Type) -> String {
    match typ {
        windows_metadata::Type::Name(tn) => format_winmd_type_name(tn),
        other => format!("{other:?}"),
    }
}

fn format_winmd_type_name(tn: &windows_metadata::TypeName) -> String {
    let base = if tn.namespace.is_empty() {
        tn.name.clone()
    } else {
        format!("{}.{}", tn.namespace, tn.name)
    };
    if tn.generics.is_empty() {
        base
    } else {
        let args = tn
            .generics
            .iter()
            .map(format_winmd_type)
            .collect::<Vec<_>>()
            .join(", ");
        format!("{base}<{args}>")
    }
}

pub(crate) fn parse_guid_attribute_args(
    type_name: &str,
    args: &[(String, windows_metadata::Value)],
) -> Result<String, String> {
    use windows_metadata::Value;

    if args.len() != 11 {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: expected 11 positional arguments, found {}",
            args.len()
        ));
    }

    for (index, (name, _)) in args.iter().enumerate() {
        if !name.is_empty() {
            return Err(format!(
                "malformed GuidAttribute on {type_name}: unexpected named argument `{name}` at index {index}"
            ));
        }
    }

    let expect_u32 = |index: usize| match &args[index].1 {
        Value::U32(value) => Ok(*value),
        other => Err(format!(
            "malformed GuidAttribute on {type_name}: argument {index} expected U32, found {other:?}"
        )),
    };
    let expect_u16 = |index: usize| match &args[index].1 {
        Value::U16(value) => Ok(*value),
        other => Err(format!(
            "malformed GuidAttribute on {type_name}: argument {index} expected U16, found {other:?}"
        )),
    };
    let expect_u8 = |index: usize| match &args[index].1 {
        Value::U8(value) => Ok(*value),
        other => Err(format!(
            "malformed GuidAttribute on {type_name}: argument {index} expected U8, found {other:?}"
        )),
    };

    let a = expect_u32(0)?;
    let b = expect_u16(1)?;
    let c = expect_u16(2)?;
    let d = expect_u8(3)?;
    let e = expect_u8(4)?;
    let f = expect_u8(5)?;
    let g = expect_u8(6)?;
    let h = expect_u8(7)?;
    let i = expect_u8(8)?;
    let j = expect_u8(9)?;
    let k = expect_u8(10)?;

    Ok(format!(
        "{a:08x}-{b:04x}-{c:04x}-{d:02x}{e:02x}-{f:02x}{g:02x}{h:02x}{i:02x}{j:02x}{k:02x}"
    ))
}

fn parse_guid_attribute_blob(type_name: &str, bytes: &[u8]) -> Result<String, String> {
    use windows_metadata::Value;

    if bytes.len() < 2 {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: truncated custom attribute blob ({} bytes, expected 20)",
            bytes.len()
        ));
    }
    let prolog = u16::from_le_bytes([bytes[0], bytes[1]]);
    if prolog != 0x0001 {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: invalid custom attribute prolog 0x{prolog:04x} (expected 0x0001)"
        ));
    }
    if bytes.len() < 20 {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: truncated custom attribute blob ({} bytes, expected 20)",
            bytes.len()
        ));
    }
    let named_arg_count = u16::from_le_bytes([bytes[18], bytes[19]]);
    if named_arg_count != 0 {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: unexpected named arguments ({named_arg_count})"
        ));
    }
    if bytes.len() != 20 {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: unexpected custom attribute blob length {} (expected 20)",
            bytes.len()
        ));
    }

    let args = [
        (
            String::new(),
            Value::U32(u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]])),
        ),
        (
            String::new(),
            Value::U16(u16::from_le_bytes([bytes[6], bytes[7]])),
        ),
        (
            String::new(),
            Value::U16(u16::from_le_bytes([bytes[8], bytes[9]])),
        ),
        (String::new(), Value::U8(bytes[10])),
        (String::new(), Value::U8(bytes[11])),
        (String::new(), Value::U8(bytes[12])),
        (String::new(), Value::U8(bytes[13])),
        (String::new(), Value::U8(bytes[14])),
        (String::new(), Value::U8(bytes[15])),
        (String::new(), Value::U8(bytes[16])),
        (String::new(), Value::U8(bytes[17])),
    ];
    parse_guid_attribute_args(type_name, &args)
}

fn drain_blob(mut blob: reader::Blob<'_>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(blob.len());
    while !blob.is_empty() {
        bytes.push(blob.read_u8());
    }
    bytes
}

fn read_compressed_u32(bytes: &[u8]) -> Result<(usize, usize), ()> {
    let &b0 = bytes.first().ok_or(())?;
    if (b0 & 0x80) == 0 {
        Ok((usize::from(b0), 1))
    } else if (b0 & 0xC0) == 0x80 {
        let &b1 = bytes.get(1).ok_or(())?;
        Ok((((usize::from(b0 & 0x3F)) << 8) | usize::from(b1), 2))
    } else if (b0 & 0xE0) == 0xC0 {
        let tail = bytes.get(1..4).ok_or(())?;
        Ok((
            ((usize::from(b0 & 0x1F)) << 24)
                | (usize::from(tail[0]) << 16)
                | (usize::from(tail[1]) << 8)
                | usize::from(tail[2]),
            4,
        ))
    } else {
        Err(())
    }
}

fn parse_guid_ctor_signature_blob(type_name: &str, bytes: &[u8]) -> Result<(), String> {
    const CALLCONV_HASTHIS: u8 = 0x20;
    const ELEMENT_TYPE_VOID: u8 = 0x01;
    const ELEMENT_TYPE_U1: u8 = 0x05;
    const ELEMENT_TYPE_U2: u8 = 0x07;
    const ELEMENT_TYPE_U4: u8 = 0x09;

    let &flags = bytes.first().ok_or_else(|| {
        format!("malformed GuidAttribute on {type_name}: truncated constructor signature")
    })?;
    if flags != CALLCONV_HASTHIS {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: invalid constructor calling convention 0x{flags:02x}"
        ));
    }
    let (param_count, count_len) = read_compressed_u32(&bytes[1..]).map_err(|()| {
        format!(
            "malformed GuidAttribute on {type_name}: truncated or invalid constructor parameter count"
        )
    })?;
    let cursor = 1 + count_len;
    let &return_type = bytes.get(cursor).ok_or_else(|| {
        format!("malformed GuidAttribute on {type_name}: truncated constructor return type")
    })?;
    if return_type != ELEMENT_TYPE_VOID {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: invalid constructor return type 0x{return_type:02x}"
        ));
    }
    if param_count != 11 {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: expected 11 positional arguments, found {param_count}"
        ));
    }
    let param_bytes = &bytes[cursor + 1..];
    let expected_types: [(&str, u8); 11] = [
        ("U32", ELEMENT_TYPE_U4),
        ("U16", ELEMENT_TYPE_U2),
        ("U16", ELEMENT_TYPE_U2),
        ("U8", ELEMENT_TYPE_U1),
        ("U8", ELEMENT_TYPE_U1),
        ("U8", ELEMENT_TYPE_U1),
        ("U8", ELEMENT_TYPE_U1),
        ("U8", ELEMENT_TYPE_U1),
        ("U8", ELEMENT_TYPE_U1),
        ("U8", ELEMENT_TYPE_U1),
        ("U8", ELEMENT_TYPE_U1),
    ];
    for (index, &(expected_label, expected_byte)) in expected_types.iter().enumerate() {
        let &actual_byte = param_bytes.get(index).ok_or_else(|| {
            format!(
                "malformed GuidAttribute on {type_name}: truncated constructor signature at argument {index}"
            )
        })?;
        if actual_byte != expected_byte {
            return Err(format!(
                "malformed GuidAttribute on {type_name}: argument {index} expected {expected_label}, found element type 0x{actual_byte:02x}"
            ));
        }
    }
    if param_bytes.len() != expected_types.len() {
        return Err(format!(
            "malformed GuidAttribute on {type_name}: trailing bytes in constructor signature ({} extra byte(s))",
            param_bytes.len() - expected_types.len()
        ));
    }
    Ok(())
}

fn parse_guid_attribute(type_name: &str, attr: &reader::Attribute) -> Result<String, String> {
    let ctor_sig_bytes = match attr.ctor() {
        reader::AttributeType::MethodDef(method) => drain_blob(method.blob(4)),
        reader::AttributeType::MemberRef(member) => drain_blob(member.blob(2)),
    };
    parse_guid_ctor_signature_blob(type_name, &ctor_sig_bytes)?;

    let bytes = drain_blob(attr.blob(2));
    parse_guid_attribute_blob(type_name, &bytes)
}

pub(crate) fn extract_iid(def: &reader::TypeDef) -> Result<Option<String>, String> {
    let type_name = format_type_def_name(def);
    let mut resolved: Option<String> = None;
    for attr in def.attributes() {
        if attr.ctor().parent().name() != "GuidAttribute" {
            continue;
        }
        let iid = parse_guid_attribute(&type_name, &attr)?;
        if let Some(existing) = &resolved {
            if existing != &iid {
                return Err(format!(
                    "malformed GuidAttribute on {type_name}: conflicting values `{existing}` and `{iid}`"
                ));
            }
        } else {
            resolved = Some(iid);
        }
    }
    Ok(resolved)
}

pub(crate) fn lookup_exact_type_def<'a>(
    index: &'a reader::Index,
    tn: &windows_metadata::TypeName,
) -> Option<reader::TypeDef<'a>> {
    let lookup_name = tn.name.split('`').next().unwrap_or(&tn.name);
    index.get(&tn.namespace, lookup_name).find(|candidate| {
        candidate.name() == tn.name && candidate.generic_params().count() == tn.generics.len()
    })
}

pub(crate) fn resolve_default_interface_def<'a>(
    index: &'a reader::Index,
    def: &reader::TypeDef<'a>,
) -> Result<Option<(windows_metadata::TypeName, reader::TypeDef<'a>, String)>, String> {
    let Some(tn) = find_default_interface_name(def)? else {
        return Ok(None);
    };
    let owner = format_type_def_name(def);
    let Some(target_def) = lookup_exact_type_def(index, &tn) else {
        return Err(format!(
            "malformed DefaultAttribute on {owner}: default interface `{}` not found in loaded metadata",
            format_winmd_type_name(&tn)
        ));
    };
    if target_def.extends().is_some()
        || !target_def
            .flags()
            .contains(windows_metadata::TypeAttributes::Interface)
    {
        return Err(format!(
            "malformed DefaultAttribute on {owner}: `{}` is not an interface",
            format_winmd_type_name(&tn)
        ));
    }
    let Some(iid) = extract_iid(&target_def)? else {
        return Err(format!(
            "malformed DefaultAttribute on {owner}: default interface `{}` is missing GuidAttribute",
            format_winmd_type_name(&tn)
        ));
    };
    if iid.is_empty() {
        return Err(format!(
            "malformed DefaultAttribute on {owner}: default interface `{}` has empty IID",
            format_winmd_type_name(&tn)
        ));
    }
    Ok(Some((tn, target_def, iid)))
}

fn select_unique_default_interface<T, K, D>(
    owner: &str,
    candidates: impl IntoIterator<Item = Result<T, String>>,
    key: impl Fn(&T) -> K,
    display: impl Fn(&T) -> D,
) -> Result<Option<T>, String>
where
    K: PartialEq,
    D: std::fmt::Display,
{
    let mut chosen: Option<(T, K)> = None;
    for candidate in candidates {
        let item = candidate?;
        let item_key = key(&item);
        match &chosen {
            None => chosen = Some((item, item_key)),
            Some((_, existing_key)) if existing_key == &item_key => {}
            Some((existing, _)) => {
                return Err(format!(
                    "conflicting DefaultAttribute interfaces on {owner}: `{}` and `{}`",
                    display(existing),
                    display(&item)
                ));
            }
        }
    }
    Ok(chosen.map(|(item, _)| item))
}

fn validate_closed_interface_type(
    owner: &str,
    context: &str,
    iface_ty: windows_metadata::Type,
) -> Result<windows_metadata::TypeName, String> {
    match iface_ty {
        windows_metadata::Type::Name(tn) => {
            if tn.name.is_empty() {
                Err(format!(
                    "malformed {context} on {owner}: empty interface name"
                ))
            } else if tn.generics.iter().any(contains_open_generic) {
                Err(format!(
                    "malformed {context} on {owner}: interface `{}` contains open generic arguments",
                    format_winmd_type_name(&tn)
                ))
            } else {
                Ok(tn)
            }
        }
        other => Err(format!(
            "malformed {context} on {owner}: expected named interface, found {other:?}"
        )),
    }
}

fn decode_closed_typespec_named_ref(
    owner: &str,
    context: &str,
    row: reader::Row<'_>,
    bytes: &[u8],
    cursor: &mut usize,
) -> Result<(String, String), String> {
    let tail = bytes.get(*cursor..).ok_or_else(|| {
        format!(
            "malformed {context} on {owner}: truncated TypeDefOrRef in interface TypeSpec signature"
        )
    })?;
    let (code, len) = read_compressed_u32(tail).map_err(|()| {
        format!(
            "malformed {context} on {owner}: invalid compressed TypeDefOrRef in interface TypeSpec signature"
        )
    })?;
    *cursor += len;
    let tag = code & 0x3;
    let rid = code >> 2;
    if tag > 1 || rid == 0 {
        return Err(format!(
            "malformed {context} on {owner}: invalid TypeDefOrRef coded index 0x{code:x} in interface TypeSpec signature"
        ));
    }
    match <reader::TypeDefOrRef as reader::Decode>::decode(row.index, row.file, code) {
        reader::TypeDefOrRef::TypeDef(d) => Ok((d.namespace().to_string(), d.name().to_string())),
        reader::TypeDefOrRef::TypeRef(r) => Ok((r.namespace().to_string(), r.name().to_string())),
        reader::TypeDefOrRef::TypeSpec(_) => Err(format!(
            "malformed {context} on {owner}: nested TypeSpec reference in interface TypeSpec signature"
        )),
    }
}

fn decode_closed_typespec_type_code(
    owner: &str,
    context: &str,
    row: reader::Row<'_>,
    bytes: &[u8],
    cursor: &mut usize,
    depth: usize,
) -> Result<windows_metadata::Type, String> {
    if depth > 64 {
        return Err(format!(
            "malformed {context} on {owner}: interface TypeSpec nesting exceeds maximum depth"
        ));
    }
    let &tag = bytes.get(*cursor).ok_or_else(|| {
        format!("malformed {context} on {owner}: truncated interface TypeSpec signature")
    })?;
    *cursor += 1;
    match tag {
        0x02 => Ok(windows_metadata::Type::Bool),
        0x03 => Ok(windows_metadata::Type::Char),
        0x04 => Ok(windows_metadata::Type::I8),
        0x05 => Ok(windows_metadata::Type::U8),
        0x06 => Ok(windows_metadata::Type::I16),
        0x07 => Ok(windows_metadata::Type::U16),
        0x08 => Ok(windows_metadata::Type::I32),
        0x09 => Ok(windows_metadata::Type::U32),
        0x0A => Ok(windows_metadata::Type::I64),
        0x0B => Ok(windows_metadata::Type::U64),
        0x0C => Ok(windows_metadata::Type::F32),
        0x0D => Ok(windows_metadata::Type::F64),
        0x0E => Ok(windows_metadata::Type::String),
        0x18 => Ok(windows_metadata::Type::ISize),
        0x19 => Ok(windows_metadata::Type::USize),
        0x1C => Ok(windows_metadata::Type::Object),
        0x11 | 0x12 => {
            let (namespace, name) =
                decode_closed_typespec_named_ref(owner, context, row, bytes, cursor)?;
            Ok(windows_metadata::Type::Name(windows_metadata::TypeName {
                namespace,
                name,
                generics: Vec::new(),
            }))
        }
        0x15 => {
            let &kind = bytes.get(*cursor).ok_or_else(|| {
                format!(
                    "malformed {context} on {owner}: truncated GENERICINST in interface TypeSpec signature"
                )
            })?;
            *cursor += 1;
            if !matches!(kind, 0x11 | 0x12) {
                return Err(format!(
                    "malformed {context} on {owner}: invalid GENERICINST kind 0x{kind:02x} in interface TypeSpec signature"
                ));
            }
            let (namespace, name) =
                decode_closed_typespec_named_ref(owner, context, row, bytes, cursor)?;
            let tail = bytes.get(*cursor..).ok_or_else(|| {
                format!(
                    "malformed {context} on {owner}: truncated GENERICINST arity in interface TypeSpec signature"
                )
            })?;
            let (arg_count, len) = read_compressed_u32(tail).map_err(|()| {
                format!(
                    "malformed {context} on {owner}: invalid compressed GENERICINST arity in interface TypeSpec signature"
                )
            })?;
            *cursor += len;
            let mut generics =
                Vec::with_capacity(arg_count.min(bytes.len().saturating_sub(*cursor)));
            for _ in 0..arg_count {
                generics.push(decode_closed_typespec_type_code(
                    owner,
                    context,
                    row,
                    bytes,
                    cursor,
                    depth + 1,
                )?);
            }
            Ok(windows_metadata::Type::Name(windows_metadata::TypeName {
                namespace,
                name,
                generics,
            }))
        }
        0x13 => Err(format!(
            "malformed {context} on {owner}: interface TypeSpec contains open generic type parameter (VAR)"
        )),
        0x1E => Err(format!(
            "malformed {context} on {owner}: interface TypeSpec contains unsupported method generic parameter (MVAR)"
        )),
        0x1D => Err(format!(
            "malformed {context} on {owner}: interface TypeSpec contains unsupported SZARRAY element type"
        )),
        0x14 => Err(format!(
            "malformed {context} on {owner}: interface TypeSpec contains unsupported ARRAY element type"
        )),
        0x0F => Err(format!(
            "malformed {context} on {owner}: interface TypeSpec contains unsupported PTR element type"
        )),
        0x10 => Err(format!(
            "malformed {context} on {owner}: interface TypeSpec contains unsupported BYREF element type"
        )),
        other => Err(format!(
            "malformed {context} on {owner}: interface TypeSpec contains unsupported element type 0x{other:02x}"
        )),
    }
}

fn decode_closed_typespec_blob(
    owner: &str,
    context: &str,
    ts: &reader::TypeSpec<'_>,
    bytes: &[u8],
) -> Result<windows_metadata::Type, String> {
    if bytes.is_empty() {
        return Err(format!(
            "malformed {context} on {owner}: empty interface TypeSpec signature"
        ));
    }
    let mut cursor = 0usize;
    let ty = decode_closed_typespec_type_code(owner, context, ts.to_row(), bytes, &mut cursor, 0)?;
    if cursor != bytes.len() {
        return Err(format!(
            "malformed {context} on {owner}: trailing bytes in interface TypeSpec signature"
        ));
    }
    Ok(ty)
}

fn decode_closed_interface_impl(
    owner: &str,
    context: &str,
    iface_impl: &reader::InterfaceImpl<'_>,
) -> Result<windows_metadata::TypeName, String> {
    let code = iface_impl.usize(1);
    let tag = code & 0x3;
    let rid = code >> 2;
    if tag > 2 || rid == 0 {
        return Err(format!(
            "malformed {context} on {owner}: invalid InterfaceImpl.Interface coded index 0x{code:x}"
        ));
    }
    let ty = match iface_impl.decode::<reader::TypeDefOrRef>(1) {
        reader::TypeDefOrRef::TypeDef(d) => {
            windows_metadata::Type::Name(windows_metadata::TypeName {
                namespace: d.namespace().to_string(),
                name: d.name().to_string(),
                generics: Vec::new(),
            })
        }
        reader::TypeDefOrRef::TypeRef(r) => {
            windows_metadata::Type::Name(windows_metadata::TypeName {
                namespace: r.namespace().to_string(),
                name: r.name().to_string(),
                generics: Vec::new(),
            })
        }
        reader::TypeDefOrRef::TypeSpec(ts) => {
            let bytes = drain_blob(ts.blob(0));
            decode_closed_typespec_blob(owner, context, &ts, &bytes)?
        }
    };
    validate_closed_interface_type(owner, context, ty)
}

pub(crate) fn find_default_interface_name(
    def: &reader::TypeDef,
) -> Result<Option<windows_metadata::TypeName>, String> {
    let owner = format_type_def_name(def);
    let candidates = def
        .interface_impls()
        .filter(|iface_impl| iface_impl.has_attribute("DefaultAttribute"))
        .map(|iface_impl| decode_closed_interface_impl(&owner, "DefaultAttribute", &iface_impl));
    select_unique_default_interface(&owner, candidates, Clone::clone, format_winmd_type_name)
}

fn is_valid_default_interface_type(typ: &TypeMeta) -> bool {
    matches!(
        typ,
        TypeMeta::Interface { .. }
            | TypeMeta::Parameterized { .. }
            | TypeMeta::AsyncAction
            | TypeMeta::AsyncActionWithProgress(_)
            | TypeMeta::AsyncOperation(_)
            | TypeMeta::AsyncOperationWithProgress(_, _)
    )
}

fn resolve_default_interface_type_from_name(
    owner: &str,
    tn: &windows_metadata::TypeName,
    ctx: ParseContext<'_>,
) -> Result<TypeMeta, String> {
    let resolved = resolve_named_type(&tn.namespace, &tn.name, &tn.generics, ctx, &[])?;
    if !is_valid_default_interface_type(&resolved) {
        return Err(format!(
            "malformed DefaultAttribute on {owner}: `{}` resolved to non-interface type {resolved:?}",
            format_winmd_type_name(tn)
        ));
    }
    match &resolved {
        TypeMeta::Interface { iid, .. } if iid.is_empty() => {
            return Err(format!(
                "malformed DefaultAttribute on {owner}: default interface `{}` has empty IID",
                format_winmd_type_name(tn)
            ));
        }
        TypeMeta::Parameterized { piid, .. } if piid.is_empty() => {
            return Err(format!(
                "malformed DefaultAttribute on {owner}: default interface `{}` has empty PIID",
                format_winmd_type_name(tn)
            ));
        }
        _ => {}
    }
    if !is_resolved_generic_arg(&resolved) {
        return Err(format!(
            "malformed DefaultAttribute on {owner}: default interface `{}` contains unresolved generic argument(s)",
            format_winmd_type_name(tn)
        ));
    }
    Ok(resolved)
}

fn find_default_interface_type(
    def: &reader::TypeDef,
    ctx: ParseContext<'_>,
) -> Result<Option<TypeMeta>, String> {
    let owner = format_type_def_name(def);
    let Some((tn, _, _)) = resolve_default_interface_def(ctx.index, def)? else {
        return Ok(None);
    };
    resolve_default_interface_type_from_name(&owner, &tn, ctx).map(Some)
}

fn parse_default_interface(
    ctx: ParseContext<'_>,
    def: &reader::TypeDef,
) -> Result<Option<InterfaceMeta>, String> {
    let owner = format_type_def_name(def);
    let Some((tn, _, _)) = resolve_default_interface_def(ctx.index, def)? else {
        return Ok(None);
    };
    let default_type = resolve_default_interface_type_from_name(&owner, &tn, ctx)?;
    let iface_ty = windows_metadata::Type::Name(tn.clone());
    if let Some(iface_meta) = parse_interface_type(ctx, &iface_ty)? {
        if iface_meta.iid.is_empty() && iface_meta.generic_piid.as_deref().is_none_or(str::is_empty)
        {
            return Err(format!(
                "malformed DefaultAttribute on {owner}: default interface `{}` has empty IID",
                format_winmd_type_name(&tn)
            ));
        }
        return Ok(Some(iface_meta));
    }
    if default_type.is_async() {
        // Generic async interfaces (e.g. IAsyncOperation<T>) lower to TypeMeta::Async*
        // rather than TypeMeta::Parameterized, so they have no standalone InterfaceMeta.
        return Ok(None);
    }
    Err(format!(
        "malformed DefaultAttribute on {owner}: default interface `{}` could not be resolved",
        format_winmd_type_name(&tn)
    ))
}

fn parse_enum_def(def: &reader::TypeDef) -> TypeMeta {
    let underlying = match def
        .fields()
        .find(|field| field.name() == "value__")
        .map(|field| field.ty())
    {
        Some(windows_metadata::Type::I32) => TypeMeta::I32,
        Some(windows_metadata::Type::U32) => TypeMeta::U32,
        other => panic!(
            "WinRT enum {}.{} requires an Int32 or UInt32 value__ field, found {other:?}",
            def.namespace(),
            def.name()
        ),
    };
    let mut members = Vec::new();
    for field in def.fields() {
        let name = field.name().to_string();
        if name == "value__" {
            continue; // Skip the underlying value field
        }
        // Enum fields have constant values
        if let Some(constant) = field.constant() {
            let value = match constant.value() {
                windows_metadata::Value::I32(v) => v,
                windows_metadata::Value::U32(v) => v as i32,
                other => panic!(
                    "WinRT enum {}.{} member {name} has a non-32-bit constant: {other:?}",
                    def.namespace(),
                    def.name()
                ),
            };
            members.push(EnumMember {
                name,
                value,
                doc: None,
            });
        }
    }
    TypeMeta::Enum {
        namespace: def.namespace().to_string(),
        name: def.name().to_string(),
        underlying: Box::new(underlying),
        members,
        is_flags: def.has_attribute("FlagsAttribute"),
        doc: None,
        deprecated: extract_deprecated(def),
    }
}

fn map_winmd_type(ty: &windows_metadata::Type, ctx: ParseContext<'_>) -> Result<TypeMeta, String> {
    map_winmd_type_with_generics_ctx(ty, ctx, &[])
}

pub(crate) fn map_winmd_type_with_generics(
    ty: &windows_metadata::Type,
    index: &reader::Index,
    generic_args: &[TypeMeta],
) -> Result<TypeMeta, String> {
    map_winmd_type_with_generics_ctx(ty, ParseContext::uncached(index), generic_args)
}

fn map_winmd_type_with_generics_ctx(
    ty: &windows_metadata::Type,
    ctx: ParseContext<'_>,
    generic_args: &[TypeMeta],
) -> Result<TypeMeta, String> {
    use windows_metadata::Type;
    Ok(match ty {
        Type::Void => TypeMeta::Object,
        Type::Bool => TypeMeta::Bool,
        Type::I8 => TypeMeta::I8,
        Type::U8 => TypeMeta::U8,
        Type::I16 => TypeMeta::I16,
        Type::U16 => TypeMeta::U16,
        Type::I32 => TypeMeta::I32,
        Type::U32 => TypeMeta::U32,
        Type::I64 => TypeMeta::I64,
        Type::U64 => TypeMeta::U64,
        Type::F32 => TypeMeta::F32,
        Type::F64 => TypeMeta::F64,
        Type::Char => TypeMeta::Char16,
        Type::String => TypeMeta::String,
        Type::Object => TypeMeta::Object,

        Type::Generic(n) => {
            if (*n as usize) < generic_args.len() {
                generic_args[*n as usize].clone()
            } else {
                TypeMeta::Object
            }
        }

        Type::Name(tn) => {
            resolve_named_type(&tn.namespace, &tn.name, &tn.generics, ctx, generic_args)?
        }

        Type::Array(inner) | Type::ArrayRef(inner) => TypeMeta::Array(Box::new(
            map_winmd_type_with_generics_ctx(inner, ctx, generic_args)?,
        )),

        _ => TypeMeta::Object,
    })
}

fn resolve_named_type(
    namespace: &str,
    name: &str,
    generics: &[windows_metadata::Type],
    ctx: ParseContext<'_>,
    outer_generic_args: &[TypeMeta],
) -> Result<TypeMeta, String> {
    let index = ctx.index;
    // System.Guid — not in Windows.winmd, handle as primitive
    if namespace == "System" && name == "Guid" {
        return Ok(TypeMeta::Guid);
    }

    // Well-known async types
    if namespace == "Windows.Foundation" {
        match name {
            "IAsyncAction" => return Ok(TypeMeta::AsyncAction),
            "IAsyncOperation`1" if generics.len() == 1 => {
                return Ok(TypeMeta::AsyncOperation(Box::new(
                    map_winmd_type_with_generics_ctx(&generics[0], ctx, outer_generic_args)?,
                )));
            }
            "IAsyncActionWithProgress`1" if generics.len() == 1 => {
                return Ok(TypeMeta::AsyncActionWithProgress(Box::new(
                    map_winmd_type_with_generics_ctx(&generics[0], ctx, outer_generic_args)?,
                )));
            }
            "IAsyncOperationWithProgress`2" if generics.len() == 2 => {
                return Ok(TypeMeta::AsyncOperationWithProgress(
                    Box::new(map_winmd_type_with_generics_ctx(
                        &generics[0],
                        ctx,
                        outer_generic_args,
                    )?),
                    Box::new(map_winmd_type_with_generics_ctx(
                        &generics[1],
                        ctx,
                        outer_generic_args,
                    )?),
                ));
            }
            _ => {}
        }
    }

    // Parameterized interface (generics non-empty)
    if !generics.is_empty() {
        // Strip arity suffix (e.g. IVectorView`1 -> IVectorView) for winmd lookup
        let lookup_name = name.split('`').next().unwrap_or(name);
        let piid = if let Some(caches) = ctx.caches {
            let key = (namespace.to_string(), name.to_string());
            if let Some(cached) = caches.borrow().piids.get(&key) {
                cached.clone()
            } else {
                let resolved = match index
                    .get(namespace, lookup_name)
                    .find(|candidate| candidate.generic_params().count() == generics.len())
                {
                    Some(d) => extract_iid(&d)?.unwrap_or_default(),
                    None => {
                        eprintln!(
                            "warning: parameterized type {}.{} not found in loaded winmd files (cannot resolve PIID)",
                            namespace, name
                        );
                        String::new()
                    }
                };
                caches.borrow_mut().piids.insert(key, resolved.clone());
                resolved
            }
        } else {
            match index
                .get(namespace, lookup_name)
                .find(|candidate| candidate.generic_params().count() == generics.len())
            {
                Some(d) => extract_iid(&d)?.unwrap_or_default(),
                None => {
                    eprintln!(
                        "warning: parameterized type {}.{} not found in loaded winmd files (cannot resolve PIID)",
                        namespace, name
                    );
                    String::new()
                }
            }
        };
        let args = generics
            .iter()
            .map(|generic| map_winmd_type_with_generics_ctx(generic, ctx, outer_generic_args))
            .collect::<Result<Vec<_>, String>>()?;
        return Ok(TypeMeta::Parameterized {
            namespace: namespace.to_string(),
            name: name.to_string(),
            piid,
            args,
        });
    }

    if let Some(caches) = ctx.caches {
        if let Some(cached) = caches
            .borrow()
            .named_types
            .get(&(namespace.to_string(), name.to_string()))
        {
            return Ok(cached.clone());
        }
    }

    let resolved = match index.get(namespace, name).next() {
        None => {
            eprintln!(
                "warning: type {}.{} not found in loaded winmd files (using empty IID)",
                namespace, name
            );
            TypeMeta::Interface {
                namespace: namespace.to_string(),
                name: name.to_string(),
                iid: String::new(),
            }
        }
        Some(def) => {
            if let Some(extends) = def.extends() {
                if extends.namespace() == "System" && extends.name() == "ValueType" {
                    parse_struct_def(ctx, &def)?
                } else if extends.namespace() == "System" && extends.name() == "Enum" {
                    parse_enum_def(&def)
                } else {
                    // Any WinRT class extends System.Object directly, or extends another
                    // WinRT class (WinUI XAML: Button -> ButtonBase -> ... -> DependencyObject).
                    // Only structs/enums/delegates hit the branches above; everything else
                    // with an Extends is a runtime class.
                    let is_delegate = matches!(
                        (extends.namespace(), extends.name()),
                        ("System", "Delegate") | ("System", "MulticastDelegate")
                    );
                    if is_delegate {
                        TypeMeta::Delegate {
                            namespace: namespace.to_string(),
                            name: name.to_string(),
                            iid: extract_iid(&def)?.unwrap_or_default(),
                        }
                    } else {
                        let default_interface = find_default_interface_type(&def, ctx)?;
                        if let Some(default_type) = default_interface.as_ref() {
                            if default_type.is_async() {
                                default_type.clone()
                            } else {
                                TypeMeta::RuntimeClass {
                                    namespace: namespace.to_string(),
                                    name: name.to_string(),
                                    default_interface: default_interface.map(Box::new),
                                }
                            }
                        } else {
                            TypeMeta::RuntimeClass {
                                namespace: namespace.to_string(),
                                name: name.to_string(),
                                default_interface: None,
                            }
                        }
                    }
                }
            } else {
                let iid = extract_iid(&def)?.unwrap_or_default();
                TypeMeta::Interface {
                    namespace: namespace.to_string(),
                    name: name.to_string(),
                    iid,
                }
            }
        }
    };

    if let Some(caches) = ctx.caches {
        caches
            .borrow_mut()
            .named_types
            .insert((namespace.to_string(), name.to_string()), resolved.clone());
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implementation_metadata_does_not_erase_unknown_native_shapes_into_object() {
        use windows_metadata::Type;
        let index = reader::Index::new(Vec::new());
        for typ in [
            Type::Generic(0),
            Type::PtrMut(Box::new(Type::I32), 1),
            Type::PtrConst(Box::new(Type::Void), 1),
            Type::ArrayFixed(Box::new(Type::U8), 4),
            Type::Array(Box::new(Type::Array(Box::new(Type::I32)))),
        ] {
            assert!(
                validate_implementation_metadata_type(&typ, &index, &[], &mut HashSet::new())
                    .is_err(),
                "{typ:?}"
            );
        }
        assert!(
            validate_implementation_metadata_type(&Type::Object, &index, &[], &mut HashSet::new())
                .is_ok()
        );
        assert!(
            validate_implementation_metadata_type(
                &Type::Generic(0),
                &index,
                &[TypeMeta::I32],
                &mut HashSet::new()
            )
            .is_ok()
        );
    }

    #[test]
    fn make_parameterized_name_single_arg() {
        let name = make_parameterized_name("IVector`1", &[TypeMeta::String]);
        assert_eq!(name, "IVector_String");
    }

    #[test]
    fn make_parameterized_name_two_args() {
        let name = make_parameterized_name("IMap`2", &[TypeMeta::String, TypeMeta::Object]);
        assert_eq!(name, "IMap_String_Object");
    }

    #[test]
    fn make_parameterized_name_nested() {
        let inner = TypeMeta::Parameterized {
            namespace: "C".into(),
            name: "IVector`1".into(),
            piid: "".into(),
            args: vec![TypeMeta::I32],
        };
        let name = make_parameterized_name("IIterable`1", &[inner]);
        assert_eq!(name, "IIterable_IVector_Int32");
    }

    #[test]
    fn dependency_identity_preserves_namespace_inside_closed_generics() {
        let point = |namespace: &str| TypeMeta::Struct {
            namespace: namespace.into(),
            name: "Point".into(),
            fields: vec![],
        };
        let closed = |argument| TypeMeta::Parameterized {
            namespace: "Example.Collections".into(),
            name: "IBox`1".into(),
            piid: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".into(),
            args: vec![argument],
        };
        let left = closed(point("Example.Left"));
        let right = closed(point("Example.Right"));

        let projected_name = |typ: &TypeMeta| match typ {
            TypeMeta::Parameterized { name, args, .. } => make_parameterized_name(name, args),
            _ => unreachable!(),
        };
        assert_eq!(projected_name(&left), projected_name(&right));
        assert_ne!(left.type_identity(), right.type_identity());
    }

    #[test]
    fn dependency_collection_keeps_same_short_named_references() {
        let left = TypeMeta::Interface {
            namespace: "Example.Left".into(),
            name: "IValue".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
        };
        let right = TypeMeta::Interface {
            namespace: "Example.Right".into(),
            name: "IValue".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
        };
        let known = HashSet::from([left.type_identity()]);
        let method = MethodMeta {
            params: vec![ParamMeta {
                name: "value".into(),
                typ: right,
                direction: ParamDirection::In,
            }],
            ..Default::default()
        };
        let mut named = Vec::new();
        let mut parameterized = Vec::new();

        collect_all_refs_from_methods(&[method], &known, &mut named, &mut parameterized, true);

        assert_eq!(named.len(), 1);
        assert_eq!(named[0].namespace, "Example.Right");
        assert!(parameterized.is_empty());
    }

    #[test]
    fn instantiated_interface_identity_includes_generic_arguments() {
        let interface = |arg| InterfaceMeta {
            name: "ISameShortName".into(),
            namespace: "N".into(),
            iid: "generic-piid".into(),
            generic_piid: Some("generic-piid".into()),
            generic_args: vec![arg],
            ..Default::default()
        };
        let mut interfaces = Vec::new();
        push_unique_interface(&mut interfaces, interface(TypeMeta::U32));
        push_unique_interface(&mut interfaces, interface(TypeMeta::U64));
        push_unique_interface(&mut interfaces, interface(TypeMeta::U32));
        assert_eq!(interfaces.len(), 2);
    }

    #[test]
    fn parameterized_dependency_identity_includes_argument_namespace() {
        let key = |namespace: &str| {
            TypeMeta::Parameterized {
                namespace: WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
                name: "IVector".into(),
                piid: PIID_IVECTOR.into(),
                args: vec![TypeMeta::RuntimeClass {
                    namespace: namespace.into(),
                    name: "PointerPoint".into(),
                    default_interface: None,
                }],
            }
            .type_identity()
        };

        assert_ne!(key("Windows.UI.Input"), key("Microsoft.UI.Input"));
    }

    #[test]
    fn class_all_interfaces_iterates_all() {
        let mk_iface = |n: &str| InterfaceMeta {
            name: n.into(),
            namespace: "N".into(),
            iid: "".into(),
            methods: vec![],
            generic_piid: None,
            generic_args: vec![],
            ..Default::default()
        };
        let class = ClassMeta {
            name: "C".into(),
            namespace: "N".into(),
            full_name: "N.C".into(),
            default_interface: Some(mk_iface("IDef")),
            factory_interfaces: vec![mk_iface("IFact")],
            static_interfaces: vec![mk_iface("IStat")],
            required_interfaces: vec![mk_iface("IReq")],
            has_default_constructor: false,
            ..Default::default()
        };
        let names: Vec<&str> = class.all_interfaces().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["IDef", "IFact", "IStat", "IReq"]);
    }

    #[test]
    fn class_all_interfaces_handles_no_default() {
        let class = ClassMeta {
            name: "C".into(),
            namespace: "N".into(),
            full_name: "N.C".into(),
            default_interface: None,
            factory_interfaces: vec![],
            static_interfaces: vec![],
            required_interfaces: vec![],
            has_default_constructor: false,
            ..Default::default()
        };
        assert_eq!(class.all_interfaces().count(), 0);
    }

    #[test]
    fn expand_winmd_paths_empty() {
        assert_eq!(expand_winmd_paths(""), "");
    }

    #[test]
    fn split_full_name_works() {
        assert_eq!(
            split_full_name("Windows.Foundation.Uri"),
            Some(("Windows.Foundation", "Uri"))
        );
        assert_eq!(split_full_name("NoNamespace"), None);
    }

    const WINDOWS_WINMD: &str =
        r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";

    #[test]
    fn test_parse_uri_class() {
        let class = parse_class(WINDOWS_WINMD, "Windows.Foundation", "Uri")
            .unwrap()
            .unwrap();
        assert_eq!(class.name, "Uri");
        assert_eq!(class.namespace, "Windows.Foundation");
        assert!(class.default_interface.is_some());
        assert!(!class.factory_interfaces.is_empty());
        assert!(class.constructors.iter().any(|constructor| {
            constructor.kind == ConstructorKind::FactoryActivation
                && constructor
                    .factory_interface
                    .as_ref()
                    .is_some_and(|interface| interface.name == "IUriRuntimeClassFactory")
        }));
    }

    #[test]
    fn test_uri_vtable_indices() {
        let class = parse_class(WINDOWS_WINMD, "Windows.Foundation", "Uri")
            .unwrap()
            .unwrap();
        let default_iface = class.default_interface.as_ref().unwrap();
        let scheme = default_iface
            .methods
            .iter()
            .find(|m| m.name == "get_SchemeName")
            .unwrap();
        assert!(scheme.is_property_getter);
        let port = default_iface
            .methods
            .iter()
            .find(|m| m.name == "get_Port")
            .unwrap();
        assert_eq!(port.return_type, Some(TypeMeta::I32));
    }

    #[test]
    fn test_uri_iid_not_empty() {
        let class = parse_class(WINDOWS_WINMD, "Windows.Foundation", "Uri")
            .unwrap()
            .unwrap();
        let default_iface = class.default_interface.as_ref().unwrap();
        assert!(!default_iface.iid.is_empty());
    }

    #[test]
    fn test_raw_name_and_signature_key_populated() {
        let class = parse_class(WINDOWS_WINMD, "Windows.Foundation", "Uri")
            .unwrap()
            .unwrap();
        let factory = class
            .factory_interfaces
            .iter()
            .find(|i| i.name == "IUriRuntimeClassFactory")
            .expect("Uri factory interface");
        // CreateUri is overloaded; the two-arg form is renamed by OverloadAttribute.
        let create = factory
            .methods
            .iter()
            .find(|m| m.raw_name == "CreateUri" && m.params.len() == 1)
            .unwrap();
        assert_eq!(create.raw_name, "CreateUri");
        assert_eq!(create.raw_signature_key, "(System.String)");
        // Return type is out param in winmd, so in-params alone determines the key.
        let create2 = factory
            .methods
            .iter()
            .find(|m| m.raw_name == "CreateWithRelativeUri")
            .unwrap();
        assert_eq!(create2.raw_name, "CreateWithRelativeUri");
        assert_eq!(create2.raw_signature_key, "(System.String,System.String)");

        // Zero-arg methods -> "()"
        let default = class.default_interface.as_ref().unwrap();
        let get_host = default
            .methods
            .iter()
            .find(|m| m.raw_name == "get_Host")
            .unwrap();
        assert_eq!(get_host.raw_signature_key, "()");
    }

    #[test]
    fn test_httpclient_has_default_constructor() {
        let class = parse_class(WINDOWS_WINMD, "Windows.Web.Http", "HttpClient")
            .unwrap()
            .unwrap();
        assert!(
            class.has_default_constructor,
            "HttpClient should have a default constructor"
        );
        assert!(class.constructors.iter().any(|constructor| {
            constructor.kind == ConstructorKind::DefaultActivation
                && constructor.factory_interface.is_none()
        }));
    }

    #[test]
    fn test_system_returned_class_has_no_constructor() {
        let class = parse_class(WINDOWS_WINMD, "Windows.System", "User")
            .unwrap()
            .unwrap();
        assert!(class.constructors.is_empty());
        assert!(!class.static_interfaces.is_empty());
        assert!(
            !class.required_interfaces.is_empty(),
            "versioned User interfaces must remain available"
        );

        let context = crate::codegen::python::PythonProjectionContext::standalone(
            std::iter::once(TypeIdentity::named(
                TypeIdentityKind::Class,
                class.namespace.clone(),
                class.name.clone(),
            ))
            .chain(class.all_interfaces().map(InterfaceMeta::type_identity)),
        )
        .unwrap();
        let py = crate::codegen::winrt::python::generate_class(&context, &class, &HashSet::new());
        let pyi =
            crate::codegen::python_stub::generate_class_stub(&context, &class, &HashSet::new());
        assert!(py.contains("class User(_RuntimeClassBase):"));
        assert!(!py.contains("def __init__("));
        assert!(pyi.contains("def __init__(self, _not_constructible: NoReturn) -> None: ..."));
    }

    #[test]
    fn test_composition_visibility_values() {
        assert_eq!(
            composable_constructor_kind(Some(&windows_metadata::Value::I32(2))),
            ConstructorKind::PublicComposition
        );
        assert_eq!(
            composable_constructor_kind(Some(&windows_metadata::Value::I32(1))),
            ConstructorKind::ProtectedComposition
        );
        assert_eq!(
            composable_constructor_kind(None),
            ConstructorKind::ProtectedComposition
        );
    }

    #[test]
    fn test_winui_composition_visibility_when_metadata_is_available() {
        let Some(winui_winmd) = find_winui_winmd() else {
            eprintln!("WinUI metadata not installed; skipping composition metadata test");
            return;
        };
        let winmd_paths = format!("{};{}", WINDOWS_WINMD, winui_winmd.display());

        let stack_panel = parse_class(&winmd_paths, "Microsoft.UI.Xaml.Controls", "StackPanel")
            .unwrap()
            .unwrap();
        assert!(stack_panel.is_agile);
        assert!(stack_panel.constructors.iter().any(|constructor| {
            constructor.kind == ConstructorKind::PublicComposition && constructor.is_public()
        }));
        let stack_factory = stack_panel
            .factory_interfaces
            .iter()
            .find(|interface| interface.name == "IStackPanelFactory")
            .unwrap();
        let create = stack_factory
            .methods
            .iter()
            .find(|method| method.name == "CreateInstance")
            .unwrap();
        assert_eq!(
            create
                .params
                .iter()
                .map(|param| (param.name.as_str(), &param.direction))
                .collect::<Vec<_>>(),
            vec![
                ("baseInterface", &ParamDirection::In),
                ("innerInterface", &ParamDirection::Out),
            ]
        );
        assert!(matches!(
            create.return_type,
            Some(TypeMeta::RuntimeClass { ref name, .. }) if name == "StackPanel"
        ));
        assert!(
            stack_panel
                .overridable_interfaces
                .iter()
                .any(|interface| interface.name == "IUIElementOverrides")
        );
        let framework_overrides = stack_panel
            .overridable_interfaces
            .iter()
            .find(|interface| interface.name == "IFrameworkElementOverrides")
            .unwrap();
        assert_eq!(
            framework_overrides.iid,
            "ffc6fd98-f38c-5904-9ce4-97a3427cf4ba"
        );
        assert_eq!(
            framework_overrides
                .methods
                .iter()
                .map(|method| (method.name.as_str(), method.vtable_index))
                .collect::<Vec<_>>(),
            vec![
                ("MeasureOverride", 6),
                ("ArrangeOverride", 7),
                ("OnApplyTemplate", 8),
                ("GoToElementStateCore", 9),
            ]
        );
        let on_apply_template = &framework_overrides.methods[2];
        assert!(on_apply_template.params.is_empty());
        assert!(on_apply_template.return_type.is_none());
        assert_eq!(
            stack_panel
                .overridable_interfaces
                .iter()
                .find(|interface| interface.name == "IUIElementOverrides")
                .unwrap()
                .iid,
            "9034f41e-ab7b-59e7-8168-50de6b689dde"
        );

        let automation_peer = parse_class(
            &winmd_paths,
            "Microsoft.UI.Xaml.Automation.Peers",
            "AutomationPeer",
        )
        .unwrap()
        .unwrap();
        assert!(automation_peer.constructors.iter().any(|constructor| {
            constructor.kind == ConstructorKind::ProtectedComposition && !constructor.is_public()
        }));
        assert!(
            automation_peer
                .overridable_interfaces
                .iter()
                .any(|interface| interface.name == "IAutomationPeerOverrides")
        );
        let context = crate::codegen::python::PythonProjectionContext::standalone(
            std::iter::once(TypeIdentity::named(
                TypeIdentityKind::Class,
                automation_peer.namespace.clone(),
                automation_peer.name.clone(),
            ))
            .chain(
                automation_peer
                    .all_interfaces()
                    .map(InterfaceMeta::type_identity),
            ),
        )
        .unwrap();
        let py = crate::codegen::winrt::python::generate_class(
            &context,
            &automation_peer,
            &HashSet::new(),
        );
        let pyi = crate::codegen::python_stub::generate_class_stub(
            &context,
            &automation_peer,
            &HashSet::new(),
        );
        assert!(py.contains("class AutomationPeer(_RuntimeClassBase):"));
        let class_body = py.split("class AutomationPeer(").nth(1).unwrap();
        assert!(class_body.contains("def __init__("));
        assert!(class_body.contains(
            "cannot be constructed directly; subclass it to use its protected constructor"
        ));
        assert!(class_body.contains("invoke_composed_with_plan("));
        assert!(pyi.contains("Protected composable constructor"));
        assert!(pyi.contains("def __init__(self) -> None: ..."));
    }

    #[test]
    fn test_winui_parameterized_default_interface_when_metadata_is_available() {
        let Some(winui_winmd) = find_winui_winmd() else {
            eprintln!("WinUI metadata not installed; skipping collection metadata test");
            return;
        };
        let winmd_paths = format!("{};{}", WINDOWS_WINMD, winui_winmd.display());
        let collection = parse_class(
            &winmd_paths,
            "Microsoft.UI.Xaml.Controls",
            "RowDefinitionCollection",
        )
        .unwrap()
        .unwrap();
        let interface = collection.default_interface.as_ref().unwrap();
        assert_eq!(interface.name, "IVector_RowDefinition");
        assert!(interface.generic_piid.is_some());
        assert!(
            interface
                .methods
                .iter()
                .any(|method| method.name == "Append")
        );

        let ui_elements = parse_class(
            &winmd_paths,
            "Microsoft.UI.Xaml.Controls",
            "UIElementCollection",
        )
        .unwrap()
        .unwrap();
        let default_interface = ui_elements.default_interface.as_ref().unwrap();
        assert_eq!(default_interface.name, "IVector_UIElement");
        assert!(default_interface.generic_piid.is_some());
        assert!(
            ui_elements
                .required_interfaces
                .iter()
                .any(|interface| interface.name == "IUIElementCollection")
        );
    }

    fn find_winui_winmd() -> Option<std::path::PathBuf> {
        if let Some(path) = std::env::var_os("DYNWINRT_WINUI_WINMD") {
            let path = std::path::PathBuf::from(path);
            if path.is_file() {
                return Some(path);
            }
        }

        let packages = std::path::PathBuf::from(std::env::var_os("USERPROFILE")?)
            .join(".winapp")
            .join("packages");
        let mut candidates: Vec<_> = std::fs::read_dir(packages)
            .ok()?
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("Microsoft.WindowsAppSDK.WinUI.")
            })
            .map(|entry| {
                entry
                    .path()
                    .join("metadata")
                    .join("Microsoft.UI.Xaml.winmd")
            })
            .filter(|path| path.is_file())
            .collect();
        candidates.sort();
        candidates.pop()
    }

    #[test]
    fn test_httpclient_overloads_disambiguated() {
        let class = parse_class(WINDOWS_WINMD, "Windows.Web.Http", "HttpClient")
            .unwrap()
            .unwrap();
        let default_iface = class.default_interface.as_ref().unwrap();
        let names: Vec<&str> = default_iface
            .methods
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        // Should have GetWithOptionAsync, not duplicate GetAsync
        assert!(names.contains(&"GetWithOptionAsync"));
        assert!(names.contains(&"SendRequestWithOptionAsync"));
    }

    #[test]
    fn test_datawriter_store_async_maps_to_async_operation() {
        let class = parse_class(WINDOWS_WINMD, "Windows.Storage.Streams", "DataWriter")
            .unwrap()
            .unwrap();
        let default_iface = class.default_interface.as_ref().unwrap();
        let store_async = default_iface
            .methods
            .iter()
            .find(|m| m.name == "StoreAsync")
            .unwrap();
        assert_eq!(
            store_async.return_type,
            Some(TypeMeta::AsyncOperation(Box::new(TypeMeta::U32)))
        );
    }

    #[test]
    fn test_datareader_load_async_maps_to_async_operation() {
        let class = parse_class(WINDOWS_WINMD, "Windows.Storage.Streams", "DataReader")
            .unwrap()
            .unwrap();
        let default_iface = class.default_interface.as_ref().unwrap();
        let load_async = default_iface
            .methods
            .iter()
            .find(|m| m.name == "LoadAsync")
            .unwrap();
        assert_eq!(
            load_async.return_type,
            Some(TypeMeta::AsyncOperation(Box::new(TypeMeta::U32)))
        );
    }
}

#[cfg(test)]
mod iface_tests {
    use std::collections::HashSet;

    use crate::types::TypeMeta;
    use windows_metadata::reader;
    const WINDOWS_WINMD: &str =
        r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";

    #[test]
    fn debug_ihttpcontent() {
        let index = reader::Index::read(WINDOWS_WINMD).unwrap();
        let def = index.expect("Windows.Web.Http", "IHttpContent");
        // skip category
        println!(
            "IID: {}",
            super::extract_iid(&def).unwrap().unwrap_or_default()
        );
        for (i, m) in def.methods().enumerate() {
            println!("  [{}] {}", i, m.name());
        }
    }

    #[test]
    fn debug_ivectorview_lookup() {
        let index = reader::Index::read(WINDOWS_WINMD).unwrap();
        // winmd stores parameterized types without arity suffix
        let without_arity = index
            .get("Windows.Foundation.Collections", "IVectorView")
            .next();
        assert!(
            without_arity.is_some(),
            "IVectorView should be found in Windows.winmd"
        );
        // with arity suffix is NOT found
        let with_arity = index
            .get("Windows.Foundation.Collections", "IVectorView`1")
            .next();
        assert!(
            with_arity.is_none(),
            "IVectorView`1 should NOT be found (winmd uses name without arity)"
        );
    }

    #[test]
    fn all_well_known_piids_found_in_winmd() {
        let index = reader::Index::read(WINDOWS_WINMD).unwrap();
        let cases = [
            ("Windows.Foundation", "IReference"),
            ("Windows.Foundation", "TypedEventHandler"),
            ("Windows.Foundation", "EventHandler"),
            ("Windows.Foundation.Collections", "IIterable"),
            ("Windows.Foundation.Collections", "IIterator"),
            ("Windows.Foundation.Collections", "IVectorView"),
            ("Windows.Foundation.Collections", "IVector"),
            ("Windows.Foundation.Collections", "IMapView"),
            ("Windows.Foundation.Collections", "IMap"),
            ("Windows.Foundation.Collections", "IKeyValuePair"),
            ("Windows.Foundation.Collections", "IObservableVector"),
            ("Windows.Foundation.Collections", "IObservableMap"),
        ];
        for (ns, name) in &cases {
            let def = index.get(ns, name).next();
            assert!(
                def.is_some(),
                "{}.{} should be found in Windows.winmd",
                ns,
                name
            );
            let iid = super::extract_iid(&def.unwrap())
                .unwrap()
                .unwrap_or_default();
            assert!(
                !iid.is_empty(),
                "{}.{} should have a GuidAttribute (PIID)",
                ns,
                name
            );
        }
    }

    #[test]
    fn unresolved_parameterized_interface_types_fail_closed() {
        let index = reader::Index::read(WINDOWS_WINMD).unwrap();
        let ctx = super::ParseContext::uncached(&index);
        let open_vector = windows_metadata::Type::Name(windows_metadata::TypeName {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVector`1".into(),
            generics: vec![windows_metadata::Type::Generic(0)],
        });
        assert!(
            super::parse_interface_type(ctx, &open_vector)
                .unwrap()
                .is_none()
        );

        let unresolved_arg = windows_metadata::Type::Name(windows_metadata::TypeName {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVector`1".into(),
            generics: vec![windows_metadata::Type::named("Missing.Metadata", "Unknown")],
        });
        assert!(
            super::parse_interface_type(ctx, &unresolved_arg)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn metadata_session_memoizes_and_matches_uncached_parsing() {
        let session = super::MetadataSession::open(WINDOWS_WINMD).expect("Windows.winmd");
        let uri_first = session
            .parse_class("Windows.Foundation", "Uri")
            .unwrap()
            .expect("Uri class");
        let uri_second = session
            .parse_class("Windows.Foundation", "Uri")
            .unwrap()
            .expect("Uri class");
        assert_eq!(uri_first.full_name, uri_second.full_name);
        assert_eq!(
            uri_first.required_interfaces.len(),
            uri_second.required_interfaces.len()
        );
        assert!(session.is_runtime_class("Windows.Foundation", "Uri"));
        assert!(!session.is_runtime_class("Windows.Foundation", "IStringable"));
        assert!(!session.caches.borrow().interfaces.is_empty());
        assert!(!session.caches.borrow().named_types.is_empty());
    }

    #[test]
    fn observable_vector_discovers_mutable_vector_dependency() {
        let interface = super::InterfaceMeta {
            name: "IObservableVector_ICommandBarElement".into(),
            namespace: "Windows.Foundation.Collections".into(),
            generic_piid: Some(super::PIID_IOBSERVABLE_VECTOR.into()),
            generic_args: vec![TypeMeta::Interface {
                namespace: "Microsoft.UI.Xaml.Controls".into(),
                name: "ICommandBarElement".into(),
                iid: "f8eb20b4-373e-5327-9942-66a1ea21f5f9".into(),
            }],
            ..Default::default()
        };
        let mut named = Vec::new();
        let mut parameterized = Vec::new();

        super::collect_all_refs_from_interfaces(
            &[interface],
            &HashSet::new(),
            &mut named,
            &mut parameterized,
            false,
            true,
        );

        assert!(named.is_empty());
        assert_eq!(parameterized.len(), 1);
        assert!(matches!(
            &parameterized[0],
            TypeMeta::Parameterized {
                namespace,
                name,
                piid,
                args,
            } if namespace == super::WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
                && name == "IVector"
                && piid == super::PIID_IVECTOR
                && args == &vec![TypeMeta::Interface {
                    namespace: "Microsoft.UI.Xaml.Controls".into(),
                    name: "ICommandBarElement".into(),
                    iid: "f8eb20b4-373e-5327-9942-66a1ea21f5f9".into(),
                }]
        ));
    }

    #[test]
    fn observable_vector_dependency_is_resolved_for_emission() {
        let observable = super::InterfaceMeta {
            name: "IObservableVector_String".into(),
            namespace: "Windows.Foundation.Collections".into(),
            generic_piid: Some(super::PIID_IOBSERVABLE_VECTOR.into()),
            generic_args: vec![TypeMeta::String],
            ..Default::default()
        };

        let dependencies =
            super::resolve_dependencies(WINDOWS_WINMD, &[], &[observable], &[]).unwrap();

        assert!(
            dependencies
                .interfaces
                .iter()
                .any(|interface| interface.name == "IVector_String")
        );
    }

    #[test]
    fn method_signature_type_names_raw_scan_matches_reference_decoder_on_windows_winmd() {
        fn collect_ref(typ: &windows_metadata::Type, names: &mut HashSet<(String, String)>) {
            match typ {
                windows_metadata::Type::Name(name) => {
                    names.insert((name.namespace.clone(), name.name.clone()));
                    for generic in &name.generics {
                        collect_ref(generic, names);
                    }
                }
                windows_metadata::Type::Array(inner)
                | windows_metadata::Type::ArrayRef(inner)
                | windows_metadata::Type::ConstRef(inner)
                | windows_metadata::Type::PtrMut(inner, _)
                | windows_metadata::Type::PtrConst(inner, _)
                | windows_metadata::Type::ArrayFixed(inner, _) => collect_ref(inner, names),
                _ => {}
            }
        }

        let session = super::MetadataSession::open(WINDOWS_WINMD).expect("Windows.winmd");
        let fast = session
            .method_signature_type_names()
            .expect("raw blob scan");

        let mut reference = HashSet::new();
        for def in session.index().all() {
            if !def
                .flags()
                .contains(windows_metadata::TypeAttributes::WindowsRuntime)
            {
                continue;
            }
            let generics: Vec<_> = def
                .generic_params()
                .enumerate()
                .map(|(index, _)| windows_metadata::Type::Generic(index as u16))
                .collect();
            for method in def.methods() {
                let signature = method.signature(&generics);
                collect_ref(&signature.return_type, &mut reference);
                for typ in &signature.types {
                    collect_ref(typ, &mut reference);
                }
            }
        }

        assert_eq!(fast, &reference);
        assert!(fast.contains(&("Windows.Foundation".to_string(), "Uri".to_string())));
    }

    #[test]
    fn method_signature_type_names_raw_scan_handles_generics_arrays_and_specs() {
        use windows_metadata::{
            MethodAttributes, MethodCallAttributes, Signature, Type, TypeAttributes, writer,
        };

        let mut file = writer::File::new("RawSigScan.winmd");
        let obj = file.TypeRef("System", "Object");
        let iface = file.TypeDef(
            "Tests.Sig",
            "ISampler`1",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Abstract
                | TypeAttributes::Interface
                | TypeAttributes::WindowsRuntime,
        );
        file.GenericParam(
            "T",
            writer::TypeOrMethodDef::TypeDef(iface),
            0,
            Default::default(),
        );

        let item = Type::named("Tests.Sig", "SampleItem");
        let nested = Type::Name(windows_metadata::TypeName {
            namespace: "Windows.Foundation.Collections".into(),
            name: "IVector`1".into(),
            generics: vec![item.clone()],
        });
        file.MethodDef(
            "Collect",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: nested.clone(),
                types: vec![
                    Type::Generic(0),
                    Type::Array(Box::new(Type::named("Tests.Sig", "ArrayElement"))),
                    Type::ArrayRef(Box::new(Type::named("Tests.Sig", "OutElement"))),
                    Type::ConstRef(Box::new(Type::named("Tests.Sig", "ConstElement"))),
                ],
            },
            MethodAttributes::Public | MethodAttributes::Abstract,
            Default::default(),
        );

        let _non_winrt = file.TypeDef(
            "Tests.Sig",
            "IgnoredClrType",
            writer::TypeDefOrRef::TypeRef(obj),
            TypeAttributes::Public,
        );
        file.MethodDef(
            "Ignored",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::named("Tests.Sig", "MustNotAppear"),
                types: vec![],
            },
            MethodAttributes::Public,
            Default::default(),
        );

        let index = reader::Index::new(vec![reader::File::new(file.into_stream()).unwrap()]);
        let session = super::MetadataSession::from_index(index);
        let found = session.method_signature_type_names().unwrap();
        assert!(found.contains(&("Windows.Foundation.Collections".into(), "IVector`1".into())));
        assert!(found.contains(&("Tests.Sig".into(), "SampleItem".into())));
        assert!(found.contains(&("Tests.Sig".into(), "ArrayElement".into())));
        assert!(found.contains(&("Tests.Sig".into(), "OutElement".into())));
        assert!(found.contains(&("Tests.Sig".into(), "ConstElement".into())));
        assert!(!found.contains(&("Tests.Sig".into(), "MustNotAppear".into())));
    }

    #[test]
    fn parse_guid_attribute_args_accepts_valid_tuple() {
        use windows_metadata::Value;

        let args = vec![
            (String::new(), Value::U32(0x0123_4567)),
            (String::new(), Value::U16(0x89ab)),
            (String::new(), Value::U16(0xcdef)),
            (String::new(), Value::U8(0x01)),
            (String::new(), Value::U8(0x23)),
            (String::new(), Value::U8(0x45)),
            (String::new(), Value::U8(0x67)),
            (String::new(), Value::U8(0x89)),
            (String::new(), Value::U8(0xab)),
            (String::new(), Value::U8(0xcd)),
            (String::new(), Value::U8(0xef)),
        ];

        assert_eq!(
            super::parse_guid_attribute_args("Tests.IValid", &args).unwrap(),
            "01234567-89ab-cdef-0123-456789abcdef"
        );
    }

    #[test]
    fn parse_guid_attribute_args_rejects_wrong_arity() {
        use windows_metadata::Value;

        let mut short = vec![
            (String::new(), Value::U32(1)),
            (String::new(), Value::U16(2)),
            (String::new(), Value::U16(3)),
        ];
        for b in 0..7u8 {
            short.push((String::new(), Value::U8(b)));
        }
        let short_err = super::parse_guid_attribute_args("Tests.IShort", &short).unwrap_err();
        assert!(short_err.contains("Tests.IShort"), "{short_err}");
        assert!(
            short_err.contains("expected 11 positional arguments"),
            "{short_err}"
        );
        assert!(short_err.contains("found 10"), "{short_err}");

        let mut long = short;
        long.push((String::new(), Value::U8(7)));
        long.push((String::new(), Value::U8(8)));
        let long_err = super::parse_guid_attribute_args("Tests.ILong", &long).unwrap_err();
        assert!(long_err.contains("Tests.ILong"), "{long_err}");
        assert!(
            long_err.contains("expected 11 positional arguments"),
            "{long_err}"
        );
        assert!(long_err.contains("found 12"), "{long_err}");
    }

    #[test]
    fn parse_guid_attribute_args_rejects_wrong_variant_at_each_slot() {
        use windows_metadata::Value;

        let valid = || {
            vec![
                (String::new(), Value::U32(0x1111_2222)),
                (String::new(), Value::U16(0x3333)),
                (String::new(), Value::U16(0x4444)),
                (String::new(), Value::U8(0x55)),
                (String::new(), Value::U8(0x66)),
                (String::new(), Value::U8(0x77)),
                (String::new(), Value::U8(0x88)),
                (String::new(), Value::U8(0x99)),
                (String::new(), Value::U8(0xaa)),
                (String::new(), Value::U8(0xbb)),
                (String::new(), Value::U8(0xcc)),
            ]
        };

        let cases = [
            (0usize, Value::I32(1), "U32", "I32"),
            (1usize, Value::U32(2), "U16", "U32"),
            (2usize, Value::I16(3), "U16", "I16"),
            (3usize, Value::U16(4), "U8", "U16"),
            (10usize, Value::Utf8("bad".into()), "U8", "Utf8"),
        ];

        for (index, bad_value, expected, found) in cases {
            let mut args = valid();
            args[index].1 = bad_value;
            let error = super::parse_guid_attribute_args("Tests.IBadTypes", &args).unwrap_err();
            assert!(error.contains("Tests.IBadTypes"), "{error}");
            assert!(error.contains(&format!("argument {index}")), "{error}");
            assert!(error.contains(&format!("expected {expected}")), "{error}");
            assert!(error.contains(found), "{error}");
        }
    }

    #[test]
    fn extract_iid_validates_missing_duplicate_conflicting_and_malformed_attributes() {
        use windows_metadata::{
            MethodAttributes, MethodCallAttributes, Signature, Type, TypeAttributes, Value, writer,
        };

        let mut file = writer::File::new("GuidValidation.winmd");
        let guid_attr = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
        let valid_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![
                    Type::U32,
                    Type::U16,
                    Type::U16,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                ],
            },
            writer::MemberRefParent::TypeRef(guid_attr),
        );
        let extra_arg_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![
                    Type::U32,
                    Type::U16,
                    Type::U16,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                ],
            },
            writer::MemberRefParent::TypeRef(guid_attr),
        );
        let guid_values = |a: u32| -> Vec<(String, Value)> {
            vec![
                (String::new(), Value::U32(a)),
                (String::new(), Value::U16(0x1111)),
                (String::new(), Value::U16(0x2222)),
                (String::new(), Value::U8(0x33)),
                (String::new(), Value::U8(0x44)),
                (String::new(), Value::U8(0x55)),
                (String::new(), Value::U8(0x66)),
                (String::new(), Value::U8(0x77)),
                (String::new(), Value::U8(0x88)),
                (String::new(), Value::U8(0x99)),
                (String::new(), Value::U8(0xaa)),
            ]
        };

        let iface_flags = TypeAttributes::Public
            | TypeAttributes::Abstract
            | TypeAttributes::Interface
            | TypeAttributes::WindowsRuntime;
        let _no_guid = file.TypeDef(
            "Tests.Guid",
            "INoGuid",
            writer::TypeDefOrRef::default(),
            iface_flags,
        );

        let same_dup = file.TypeDef(
            "Tests.Guid",
            "ISameDuplicate",
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(same_dup),
            writer::AttributeType::MemberRef(valid_ctor),
            &guid_values(0xaaaa_0001),
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(same_dup),
            writer::AttributeType::MemberRef(valid_ctor),
            &guid_values(0xaaaa_0001),
        );

        let conflicting = file.TypeDef(
            "Tests.Guid",
            "IConflicting",
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(conflicting),
            writer::AttributeType::MemberRef(valid_ctor),
            &guid_values(0xaaaa_0001),
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(conflicting),
            writer::AttributeType::MemberRef(valid_ctor),
            &guid_values(0xbbbb_0002),
        );

        let trailing_malformed = file.TypeDef(
            "Tests.Guid",
            "ITrailingMalformed",
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(trailing_malformed),
            writer::AttributeType::MemberRef(valid_ctor),
            &guid_values(0xaaaa_0001),
        );
        let mut twelve_args = guid_values(0xaaaa_0001);
        twelve_args.push((String::new(), Value::U8(0xbb)));
        file.Attribute(
            writer::HasAttribute::TypeDef(trailing_malformed),
            writer::AttributeType::MemberRef(extra_arg_ctor),
            &twelve_args,
        );

        let multicast = file.TypeRef("System", "MulticastDelegate");
        let conflicting_delegate = file.TypeDef(
            "Tests.Guid",
            "ConflictingHandler",
            writer::TypeDefOrRef::TypeRef(multicast),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        file.MethodDef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![Type::Object, Type::ISize],
            },
            MethodAttributes::Public | MethodAttributes::SpecialName,
            Default::default(),
        );
        file.MethodDef(
            "Invoke",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![],
            },
            MethodAttributes::Public | MethodAttributes::Virtual,
            Default::default(),
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(conflicting_delegate),
            writer::AttributeType::MemberRef(valid_ctor),
            &guid_values(0xcccc_0003),
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(conflicting_delegate),
            writer::AttributeType::MemberRef(valid_ctor),
            &guid_values(0xdddd_0004),
        );

        let index = reader::Index::new(vec![reader::File::new(file.into_stream()).unwrap()]);
        assert_eq!(
            super::extract_iid(&index.expect("Tests.Guid", "INoGuid")).unwrap(),
            None
        );
        assert_eq!(
            super::extract_iid(&index.expect("Tests.Guid", "ISameDuplicate")).unwrap(),
            Some("aaaa0001-1111-2222-3344-5566778899aa".to_string())
        );

        let conflict_err =
            super::extract_iid(&index.expect("Tests.Guid", "IConflicting")).unwrap_err();
        assert!(
            conflict_err.contains("Tests.Guid.IConflicting"),
            "{conflict_err}"
        );
        assert!(conflict_err.contains("conflicting"), "{conflict_err}");
        assert!(
            conflict_err.contains("aaaa0001-1111-2222-3344-5566778899aa"),
            "{conflict_err}"
        );
        assert!(
            conflict_err.contains("bbbb0002-1111-2222-3344-5566778899aa"),
            "{conflict_err}"
        );

        let trailing_err =
            super::extract_iid(&index.expect("Tests.Guid", "ITrailingMalformed")).unwrap_err();
        assert!(
            trailing_err.contains("Tests.Guid.ITrailingMalformed"),
            "{trailing_err}"
        );
        assert!(
            trailing_err.contains("expected 11 positional arguments"),
            "{trailing_err}"
        );

        let session = super::MetadataSession::from_index(index);
        let delegate_err = session
            .parse_delegate("Tests.Guid", "ConflictingHandler")
            .unwrap_err();
        assert!(
            delegate_err.contains("malformed GuidAttribute"),
            "{delegate_err}"
        );
        assert!(delegate_err.contains("conflicting"), "{delegate_err}");
    }

    #[test]
    fn guid_attribute_rejects_named_arguments_and_corrupted_blobs() {
        use windows_metadata::{
            MethodCallAttributes, Signature, Type, TypeAttributes, Value, writer,
        };

        // 1. Direct parse_guid_attribute_args with 10 positional + 1 named U8 must fail.
        let ten_pos_one_named = vec![
            (String::new(), Value::U32(0x0123_4567)),
            (String::new(), Value::U16(0x89ab)),
            (String::new(), Value::U16(0xcdef)),
            (String::new(), Value::U8(0x01)),
            (String::new(), Value::U8(0x23)),
            (String::new(), Value::U8(0x45)),
            (String::new(), Value::U8(0x67)),
            (String::new(), Value::U8(0x89)),
            (String::new(), Value::U8(0xab)),
            (String::new(), Value::U8(0xcd)),
            ("Extra".to_string(), Value::U8(0xef)),
        ];
        let named_err =
            super::parse_guid_attribute_args("Tests.INamedArg", &ten_pos_one_named).unwrap_err();
        assert!(named_err.contains("Tests.INamedArg"), "{named_err}");
        assert!(named_err.contains("named argument"), "{named_err}");
        assert!(named_err.contains("Extra"), "{named_err}");

        // 2. Truncated blob, wrong prolog, and non-zero named-arg count fail without panicking.
        let truncated_err =
            super::parse_guid_attribute_blob("Tests.ITruncated", &[0x01, 0x00, 0xaa]).unwrap_err();
        assert!(
            truncated_err.contains("Tests.ITruncated"),
            "{truncated_err}"
        );
        assert!(truncated_err.contains("truncated"), "{truncated_err}");

        let mut bad_prolog = [0u8; 20];
        bad_prolog[0] = 0x02;
        let bad_prolog_err =
            super::parse_guid_attribute_blob("Tests.IBadProlog", &bad_prolog).unwrap_err();
        assert!(
            bad_prolog_err.contains("Tests.IBadProlog"),
            "{bad_prolog_err}"
        );
        assert!(bad_prolog_err.contains("prolog"), "{bad_prolog_err}");

        let mut named_blob = vec![0u8; 20];
        named_blob[0] = 0x01;
        named_blob[18] = 0x01;
        let named_blob_err =
            super::parse_guid_attribute_blob("Tests.INamedBlob", &named_blob).unwrap_err();
        assert!(
            named_blob_err.contains("Tests.INamedBlob"),
            "{named_blob_err}"
        );
        assert!(
            named_blob_err.contains("named arguments"),
            "{named_blob_err}"
        );

        // 3. Synthetic WinMD with 10 positional ctor args + 1 named U8 field, and 11 positional + 1 named U8.
        let mut file = writer::File::new("NamedGuidArgs.winmd");
        let guid_attr = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
        let ten_arg_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![
                    Type::U32,
                    Type::U16,
                    Type::U16,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                ],
            },
            writer::MemberRefParent::TypeRef(guid_attr),
        );
        let eleven_arg_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![
                    Type::U32,
                    Type::U16,
                    Type::U16,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                ],
            },
            writer::MemberRefParent::TypeRef(guid_attr),
        );
        let iface_flags = TypeAttributes::Public
            | TypeAttributes::Abstract
            | TypeAttributes::Interface
            | TypeAttributes::WindowsRuntime;
        let ten_plus_named = file.TypeDef(
            "Tests.NamedGuid",
            "ITenPlusNamed",
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(ten_plus_named),
            writer::AttributeType::MemberRef(ten_arg_ctor),
            &ten_pos_one_named,
        );

        let eleven_plus_named = file.TypeDef(
            "Tests.NamedGuid",
            "IElevenPlusNamed",
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        let eleven_and_named = vec![
            (String::new(), Value::U32(0x0123_4567)),
            (String::new(), Value::U16(0x89ab)),
            (String::new(), Value::U16(0xcdef)),
            (String::new(), Value::U8(0x01)),
            (String::new(), Value::U8(0x23)),
            (String::new(), Value::U8(0x45)),
            (String::new(), Value::U8(0x67)),
            (String::new(), Value::U8(0x89)),
            (String::new(), Value::U8(0xab)),
            (String::new(), Value::U8(0xcd)),
            (String::new(), Value::U8(0xef)),
            ("Extra".to_string(), Value::U8(0x01)),
        ];
        file.Attribute(
            writer::HasAttribute::TypeDef(eleven_plus_named),
            writer::AttributeType::MemberRef(eleven_arg_ctor),
            &eleven_and_named,
        );

        let index = reader::Index::new(vec![reader::File::new(file.into_stream()).unwrap()]);
        let err10 =
            super::extract_iid(&index.expect("Tests.NamedGuid", "ITenPlusNamed")).unwrap_err();
        assert!(err10.contains("Tests.NamedGuid.ITenPlusNamed"), "{err10}");
        assert!(
            err10.contains("expected 11 positional arguments"),
            "{err10}"
        );

        let err11 =
            super::extract_iid(&index.expect("Tests.NamedGuid", "IElevenPlusNamed")).unwrap_err();
        assert!(
            err11.contains("Tests.NamedGuid.IElevenPlusNamed"),
            "{err11}"
        );
        assert!(err11.contains("named arguments"), "{err11}");

        // 4. Truncated ctor signature blob claiming 12 params with only 11 param bytes,
        //    and truncated ctor signature claiming 11 params with only 8 param bytes.
        let trunc12_err = super::parse_guid_ctor_signature_blob(
            "Tests.ITrunc12",
            &[
                0x20, 0x0C, 0x01, 0x09, 0x07, 0x07, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05,
            ],
        )
        .unwrap_err();
        assert!(trunc12_err.contains("Tests.ITrunc12"), "{trunc12_err}");
        assert!(
            trunc12_err.contains("expected 11 positional arguments, found 12"),
            "{trunc12_err}"
        );

        let trunc11_err = super::parse_guid_ctor_signature_blob(
            "Tests.ITrunc11",
            &[
                0x20, 0x0B, 0x01, 0x09, 0x07, 0x07, 0x05, 0x05, 0x05, 0x05, 0x05,
            ],
        )
        .unwrap_err();
        assert!(trunc11_err.contains("Tests.ITrunc11"), "{trunc11_err}");
        assert!(
            trunc11_err.contains("truncated constructor signature at argument 8"),
            "{trunc11_err}"
        );

        // 5. Real patched WinMD with a truncated GuidAttribute ctor signature (param_count=12,
        //    11 param bytes) must return Err cleanly without panicking in Blob::read_method_signature.
        let mut patched_file = writer::File::new("TruncatedCtorSig.winmd");
        let patched_guid = patched_file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
        let patched_ctor = patched_file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![
                    Type::U32,
                    Type::U16,
                    Type::U16,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                ],
            },
            writer::MemberRefParent::TypeRef(patched_guid),
        );
        let patched_iface = patched_file.TypeDef(
            "Tests.Corrupt",
            "ITruncatedCtorSig",
            writer::TypeDefOrRef::default(),
            iface_flags,
        );
        patched_file.Attribute(
            writer::HasAttribute::TypeDef(patched_iface),
            writer::AttributeType::MemberRef(patched_ctor),
            &[
                (String::new(), Value::U32(0xdead_beef)),
                (String::new(), Value::U16(0x1111)),
                (String::new(), Value::U16(0x2222)),
                (String::new(), Value::U8(0x33)),
                (String::new(), Value::U8(0x44)),
                (String::new(), Value::U8(0x55)),
                (String::new(), Value::U8(0x66)),
                (String::new(), Value::U8(0x77)),
                (String::new(), Value::U8(0x88)),
                (String::new(), Value::U8(0x99)),
                (String::new(), Value::U8(0xaa)),
            ],
        );
        let valid_bytes = patched_file.into_stream();
        let sig_pattern: [u8; 15] = [
            0x0E, 0x20, 0x0B, 0x01, 0x09, 0x07, 0x07, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05,
            0x05,
        ];
        let sig_pos = valid_bytes
            .windows(sig_pattern.len())
            .position(|window| window == sig_pattern)
            .expect("locate GuidAttribute ctor signature blob");
        let mut trunc_ctor_bytes = valid_bytes.clone();
        trunc_ctor_bytes[sig_pos + 2] = 0x0C; // Claim 12 params with only 11 param bytes.
        crate::win32_metadata::validate_winmd_bytes(&trunc_ctor_bytes).unwrap();
        let trunc_index = reader::Index::new(vec![reader::File::new(trunc_ctor_bytes).unwrap()]);
        let patched_err =
            super::extract_iid(&trunc_index.expect("Tests.Corrupt", "ITruncatedCtorSig"))
                .unwrap_err();
        assert!(
            patched_err.contains("Tests.Corrupt.ITruncatedCtorSig"),
            "{patched_err}"
        );
        assert!(
            patched_err.contains("expected 11 positional arguments, found 12"),
            "{patched_err}"
        );

        // 6. Real patched WinMD with a reserved #Blob compressed-length prefix (0xE0)
        //    must be rejected cleanly by WinMD preflight before File::blob() can panic.
        let val_pattern: [u8; 21] = [
            0x14, 0x01, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x11, 0x11, 0x22, 0x22, 0x33, 0x44, 0x55,
            0x66, 0x77, 0x88, 0x99, 0xaa, 0x00, 0x00,
        ];
        let val_pos = valid_bytes
            .windows(val_pattern.len())
            .position(|window| window == val_pattern)
            .expect("locate GuidAttribute value blob");
        let mut reserved_len_bytes = valid_bytes;
        reserved_len_bytes[val_pos] = 0xE0;
        let reserved_err =
            crate::win32_metadata::validate_winmd_bytes(&reserved_len_bytes).unwrap_err();
        assert!(reserved_err.contains("#Blob"), "{reserved_err}");
        assert!(
            reserved_err.contains("compressed length prefix"),
            "{reserved_err}"
        );
    }

    #[test]
    fn select_unique_default_interface_handles_zero_one_identical_and_conflicting() {
        let none: Result<Option<&str>, String> =
            super::select_unique_default_interface("Tests.StaticOnly", [], |v| *v, |v| *v);
        assert_eq!(none.unwrap(), None);

        let single = super::select_unique_default_interface(
            "Tests.Single",
            [Ok("Tests.IFoo")],
            |v| *v,
            |v| *v,
        );
        assert_eq!(single.unwrap(), Some("Tests.IFoo"));

        let identical = super::select_unique_default_interface(
            "Tests.Identical",
            [Ok("Tests.IFoo"), Ok("Tests.IFoo")],
            |v| *v,
            |v| *v,
        );
        assert_eq!(identical.unwrap(), Some("Tests.IFoo"));

        let conflict = super::select_unique_default_interface(
            "Tests.Conflict",
            [Ok("Tests.IFoo"), Ok("Tests.IBar")],
            |v| *v,
            |v| *v,
        )
        .unwrap_err();
        assert!(conflict.contains("Tests.Conflict"), "{conflict}");
        assert!(conflict.contains("Tests.IFoo"), "{conflict}");
        assert!(conflict.contains("Tests.IBar"), "{conflict}");

        let malformed_second = super::select_unique_default_interface(
            "Tests.MalformedSecond",
            [Ok("Tests.IFoo"), Err("non-named default".to_string())],
            |v| *v,
            |v| *v,
        )
        .unwrap_err();
        assert_eq!(malformed_second, "non-named default");
    }

    #[test]
    fn default_interface_lookup_validates_zero_single_identical_conflicting_and_malformed_targets()
    {
        use windows_metadata::{
            MethodCallAttributes, Signature, Type, TypeAttributes, Value, writer,
        };

        let mut file = writer::File::new("DefaultAttrValidation.winmd");
        let object = file.TypeRef("System", "Object");
        let value_type = file.TypeRef("System", "ValueType");
        let guid_attr = file.TypeRef("Windows.Foundation.Metadata", "GuidAttribute");
        let guid_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![
                    Type::U32,
                    Type::U16,
                    Type::U16,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                    Type::U8,
                ],
            },
            writer::MemberRefParent::TypeRef(guid_attr),
        );
        let default_attr = file.TypeRef("Windows.Foundation.Metadata", "DefaultAttribute");
        let default_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![],
            },
            writer::MemberRefParent::TypeRef(default_attr),
        );

        let add_iface = |file: &mut writer::File, name: &str, id: u32| {
            let def = file.TypeDef(
                "Tests.Def",
                name,
                writer::TypeDefOrRef::default(),
                TypeAttributes::Public
                    | TypeAttributes::Abstract
                    | TypeAttributes::Interface
                    | TypeAttributes::WindowsRuntime,
            );
            file.Attribute(
                writer::HasAttribute::TypeDef(def),
                writer::AttributeType::MemberRef(guid_ctor),
                &[
                    (String::new(), Value::U32(id)),
                    (String::new(), Value::U16(0x1000)),
                    (String::new(), Value::U16(0x2000)),
                    (String::new(), Value::U8(1)),
                    (String::new(), Value::U8(2)),
                    (String::new(), Value::U8(3)),
                    (String::new(), Value::U8(4)),
                    (String::new(), Value::U8(5)),
                    (String::new(), Value::U8(6)),
                    (String::new(), Value::U8(7)),
                    (String::new(), Value::U8(8)),
                ],
            );
        };
        add_iface(&mut file, "IFirst", 0x0000_0001);
        add_iface(&mut file, "ISecond", 0x0000_0002);
        let _not_iface = file.TypeDef(
            "Tests.Def",
            "NotAnInterface",
            writer::TypeDefOrRef::TypeRef(value_type),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let _unattributed_iface = file.TypeDef(
            "Tests.Def",
            "IUnattributed",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Abstract
                | TypeAttributes::Interface
                | TypeAttributes::WindowsRuntime,
        );

        let class_flags =
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime;
        let mark_default = |file: &mut writer::File, class: writer::TypeDef, typ: &Type| {
            let implementation = file.InterfaceImpl(class, typ);
            file.Attribute(
                writer::HasAttribute::InterfaceImpl(implementation),
                writer::AttributeType::MemberRef(default_ctor),
                &[],
            );
        };

        let _zero = file.TypeDef(
            "Tests.Def",
            "ZeroDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );

        let single = file.TypeDef(
            "Tests.Def",
            "SingleDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        mark_default(&mut file, single, &Type::named("Tests.Def", "IFirst"));

        let identical = file.TypeDef(
            "Tests.Def",
            "IdenticalDuplicateDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        mark_default(&mut file, identical, &Type::named("Tests.Def", "IFirst"));
        mark_default(&mut file, identical, &Type::named("Tests.Def", "IFirst"));

        let conflicting = file.TypeDef(
            "Tests.Def",
            "ConflictingDefaults",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        mark_default(&mut file, conflicting, &Type::named("Tests.Def", "IFirst"));
        mark_default(&mut file, conflicting, &Type::named("Tests.Def", "ISecond"));

        let non_named_err = super::validate_closed_interface_type(
            "Tests.Def.NonNamedDefault",
            "DefaultAttribute",
            Type::I32,
        )
        .unwrap_err();
        assert!(
            non_named_err.contains("Tests.Def.NonNamedDefault"),
            "{non_named_err}"
        );
        assert!(
            non_named_err.contains("expected named interface"),
            "{non_named_err}"
        );

        let open_generic = file.TypeDef(
            "Tests.Def",
            "OpenGenericDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        file.GenericParam(
            "T",
            writer::TypeOrMethodDef::TypeDef(open_generic),
            0,
            Default::default(),
        );
        mark_default(
            &mut file,
            open_generic,
            &Type::Name(windows_metadata::TypeName {
                namespace: "Tests.Def".into(),
                name: "IGeneric`1".into(),
                generics: vec![Type::Generic(0)],
            }),
        );

        let missing = file.TypeDef(
            "Tests.Def",
            "MissingDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        mark_default(&mut file, missing, &Type::named("Tests.Def", "IMissing"));

        let non_iface = file.TypeDef(
            "Tests.Def",
            "StructDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        mark_default(
            &mut file,
            non_iface,
            &Type::named("Tests.Def", "NotAnInterface"),
        );

        let unattributed_default = file.TypeDef(
            "Tests.Def",
            "UnattributedDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        mark_default(
            &mut file,
            unattributed_default,
            &Type::named("Tests.Def", "IUnattributed"),
        );

        let async_op_iface = file.TypeDef(
            "Windows.Foundation",
            "IAsyncOperation`1",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Abstract
                | TypeAttributes::Interface
                | TypeAttributes::WindowsRuntime,
        );
        file.GenericParam(
            "TResult",
            writer::TypeOrMethodDef::TypeDef(async_op_iface),
            0,
            Default::default(),
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(async_op_iface),
            writer::AttributeType::MemberRef(guid_ctor),
            &[
                (String::new(), Value::U32(0x9fc2_b0bb)),
                (String::new(), Value::U16(0x4446)),
                (String::new(), Value::U16(0x44cb)),
                (String::new(), Value::U8(0xaa)),
                (String::new(), Value::U8(0x33)),
                (String::new(), Value::U8(0x28)),
                (String::new(), Value::U8(0x52)),
                (String::new(), Value::U8(0xa9)),
                (String::new(), Value::U8(0xb1)),
                (String::new(), Value::U8(0x04)),
                (String::new(), Value::U8(0x51)),
            ],
        );
        let vector_iface = file.TypeDef(
            "Windows.Foundation.Collections",
            "IVector`1",
            writer::TypeDefOrRef::default(),
            TypeAttributes::Public
                | TypeAttributes::Abstract
                | TypeAttributes::Interface
                | TypeAttributes::WindowsRuntime,
        );
        file.GenericParam(
            "T",
            writer::TypeOrMethodDef::TypeDef(vector_iface),
            0,
            Default::default(),
        );
        file.Attribute(
            writer::HasAttribute::TypeDef(vector_iface),
            writer::AttributeType::MemberRef(guid_ctor),
            &[
                (String::new(), Value::U32(0x9133_37e9)),
                (String::new(), Value::U16(0x11a1)),
                (String::new(), Value::U16(0x4345)),
                (String::new(), Value::U8(0xa3)),
                (String::new(), Value::U8(0xa2)),
                (String::new(), Value::U8(0x4e)),
                (String::new(), Value::U8(0x7f)),
                (String::new(), Value::U8(0x95)),
                (String::new(), Value::U8(0x77)),
                (String::new(), Value::U8(0x30)),
                (String::new(), Value::U8(0x17)),
            ],
        );

        let broken_async_default = file.TypeDef(
            "Tests.Def",
            "BrokenAsyncDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        mark_default(
            &mut file,
            broken_async_default,
            &Type::Name(windows_metadata::TypeName {
                namespace: "Windows.Foundation".into(),
                name: "IAsyncOperation`1".into(),
                generics: vec![Type::named("Tests.Def", "IMissingArg")],
            }),
        );

        let broken_vector_default = file.TypeDef(
            "Tests.Def",
            "BrokenVectorDefault",
            writer::TypeDefOrRef::TypeRef(object),
            class_flags,
        );
        mark_default(
            &mut file,
            broken_vector_default,
            &Type::Name(windows_metadata::TypeName {
                namespace: "Windows.Foundation.Collections".into(),
                name: "IVector`1".into(),
                generics: vec![Type::named("Tests.Def", "IMissingArg")],
            }),
        );

        let _child_of_missing = file.TypeDef(
            "Tests.Def",
            "ChildOfMissingDefault",
            writer::TypeDefOrRef::TypeDef(missing),
            class_flags,
        );
        let _child_of_unattributed = file.TypeDef(
            "Tests.Def",
            "ChildOfUnattributedDefault",
            writer::TypeDefOrRef::TypeDef(unattributed_default),
            class_flags,
        );
        let _child_of_broken_async = file.TypeDef(
            "Tests.Def",
            "ChildOfBrokenAsyncDefault",
            writer::TypeDefOrRef::TypeDef(broken_async_default),
            class_flags,
        );

        let index = reader::Index::new(vec![reader::File::new(file.into_stream()).unwrap()]);
        let ctx = super::ParseContext::uncached(&index);

        let zero_def = index.expect("Tests.Def", "ZeroDefault");
        assert!(
            super::find_default_interface_type(&zero_def, ctx)
                .unwrap()
                .is_none()
        );
        assert!(
            super::parse_default_interface(ctx, &zero_def)
                .unwrap()
                .is_none()
        );

        let single_def = index.expect("Tests.Def", "SingleDefault");
        assert!(matches!(
            super::find_default_interface_type(&single_def, ctx).unwrap(),
            Some(TypeMeta::Interface { ref name, .. }) if name == "IFirst"
        ));
        assert_eq!(
            super::parse_default_interface(ctx, &single_def)
                .unwrap()
                .unwrap()
                .name,
            "IFirst"
        );

        let identical_def = index.expect("Tests.Def", "IdenticalDuplicateDefault");
        assert!(matches!(
            super::find_default_interface_type(&identical_def, ctx).unwrap(),
            Some(TypeMeta::Interface { ref name, .. }) if name == "IFirst"
        ));
        assert_eq!(
            super::parse_default_interface(ctx, &identical_def)
                .unwrap()
                .unwrap()
                .name,
            "IFirst"
        );

        let conflicting_def = index.expect("Tests.Def", "ConflictingDefaults");
        for err in [
            super::find_default_interface_type(&conflicting_def, ctx).unwrap_err(),
            super::parse_default_interface(ctx, &conflicting_def).unwrap_err(),
        ] {
            assert!(err.contains("Tests.Def.ConflictingDefaults"), "{err}");
            assert!(err.contains("Tests.Def.IFirst"), "{err}");
            assert!(err.contains("Tests.Def.ISecond"), "{err}");
        }

        let open_generic_def = index.expect("Tests.Def", "OpenGenericDefault");
        for err in [
            super::find_default_interface_type(&open_generic_def, ctx).unwrap_err(),
            super::parse_default_interface(ctx, &open_generic_def).unwrap_err(),
        ] {
            assert!(err.contains("Tests.Def.OpenGenericDefault"), "{err}");
            assert!(err.contains("open generic"), "{err}");
        }

        let missing_def = index.expect("Tests.Def", "MissingDefault");
        for err in [
            super::find_default_interface_type(&missing_def, ctx).unwrap_err(),
            super::parse_default_interface(ctx, &missing_def).unwrap_err(),
        ] {
            assert!(err.contains("Tests.Def.MissingDefault"), "{err}");
            assert!(err.contains("Tests.Def.IMissing"), "{err}");
        }

        let non_iface_def = index.expect("Tests.Def", "StructDefault");
        for err in [
            super::find_default_interface_type(&non_iface_def, ctx).unwrap_err(),
            super::parse_default_interface(ctx, &non_iface_def).unwrap_err(),
        ] {
            assert!(err.contains("Tests.Def.StructDefault"), "{err}");
            assert!(err.contains("Tests.Def.NotAnInterface"), "{err}");
            assert!(err.contains("not an interface"), "{err}");
        }

        let unattributed_def = index.expect("Tests.Def", "UnattributedDefault");
        for err in [
            super::find_default_interface_type(&unattributed_def, ctx).unwrap_err(),
            super::parse_default_interface(ctx, &unattributed_def).unwrap_err(),
        ] {
            assert!(err.contains("Tests.Def.UnattributedDefault"), "{err}");
            assert!(err.contains("Tests.Def.IUnattributed"), "{err}");
            assert!(err.contains("missing GuidAttribute"), "{err}");
        }

        let broken_async_def = index.expect("Tests.Def", "BrokenAsyncDefault");
        for err in [
            super::find_default_interface_type(&broken_async_def, ctx).unwrap_err(),
            super::parse_default_interface(ctx, &broken_async_def).unwrap_err(),
        ] {
            assert!(err.contains("Tests.Def.BrokenAsyncDefault"), "{err}");
            assert!(err.contains("unresolved generic argument"), "{err}");
        }

        let broken_vector_def = index.expect("Tests.Def", "BrokenVectorDefault");
        for err in [
            super::find_default_interface_type(&broken_vector_def, ctx).unwrap_err(),
            super::parse_default_interface(ctx, &broken_vector_def).unwrap_err(),
        ] {
            assert!(err.contains("Tests.Def.BrokenVectorDefault"), "{err}");
            assert!(err.contains("unresolved generic argument"), "{err}");
        }

        let child_missing_err =
            super::parse_class_from_ctx(ctx, "Tests.Def", "ChildOfMissingDefault").unwrap_err();
        assert!(
            child_missing_err.contains("Tests.Def.MissingDefault")
                && child_missing_err.contains("Tests.Def.IMissing"),
            "{child_missing_err}"
        );

        let child_unattr_err =
            super::parse_class_from_ctx(ctx, "Tests.Def", "ChildOfUnattributedDefault")
                .unwrap_err();
        assert!(
            child_unattr_err.contains("Tests.Def.UnattributedDefault")
                && child_unattr_err.contains("Tests.Def.IUnattributed")
                && child_unattr_err.contains("missing GuidAttribute"),
            "{child_unattr_err}"
        );

        let child_async_err =
            super::parse_class_from_ctx(ctx, "Tests.Def", "ChildOfBrokenAsyncDefault").unwrap_err();
        assert!(
            child_async_err.contains("Tests.Def.BrokenAsyncDefault")
                && child_async_err.contains("unresolved generic argument"),
            "{child_async_err}"
        );
    }

    #[test]
    fn corrupt_typespec_and_interface_impl_preflight_rejects_without_panic() {
        use windows_metadata::{MethodCallAttributes, Signature, Type, TypeAttributes, writer};

        let mut file = writer::File::new("CorruptTypeSpecUnit.winmd");
        let object = file.TypeRef("System", "Object");
        let default_attr = file.TypeRef("Windows.Foundation.Metadata", "DefaultAttribute");
        let default_ctor = file.MemberRef(
            ".ctor",
            &Signature {
                flags: MethodCallAttributes::HASTHIS,
                return_type: Type::Void,
                types: vec![],
            },
            writer::MemberRefParent::TypeRef(default_attr),
        );
        let class = file.TypeDef(
            "Tests.CorruptSpec",
            "BadClass",
            writer::TypeDefOrRef::TypeRef(object),
            TypeAttributes::Public | TypeAttributes::WindowsRuntime,
        );
        let impl_row = file.InterfaceImpl(
            class,
            &Type::Name(windows_metadata::TypeName {
                namespace: "Windows.Foundation.Collections".into(),
                name: "IVector`1".into(),
                generics: vec![Type::named("Tests.CorruptSpec", "DummyArg")],
            }),
        );
        file.Attribute(
            writer::HasAttribute::InterfaceImpl(impl_row),
            writer::AttributeType::MemberRef(default_ctor),
            &[],
        );
        let _child = file.TypeDef(
            "Tests.CorruptSpec",
            "DerivedChild",
            writer::TypeDefOrRef::TypeDef(class),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        let valid_bytes = file.into_stream();
        crate::win32_metadata::validate_winmd_bytes(&valid_bytes).unwrap();

        // Original GENERICINST for `IVector<DummyArg>` is
        // `[0x06, 0x15, 0x12, <IVector1_tok>, 0x01, 0x11, <DummyArg_tok>]`.
        let sig_pos = valid_bytes
            .windows(7)
            .position(|w| {
                w[0] == 0x06 && w[1] == 0x15 && w[2] == 0x12 && w[4] == 0x01 && w[5] == 0x11
            })
            .expect("locate TypeSpec GENERICINST blob");

        // 1. Truncated TypeSpec.Signature blob: `[0x15, 0x12]` (truncated GENERICINST).
        let mut truncated = valid_bytes.clone();
        truncated[sig_pos] = 0x02;
        let trunc_err = crate::win32_metadata::validate_winmd_bytes(&truncated).unwrap_err();
        assert!(trunc_err.contains("TypeSpec.Signature"), "{trunc_err}");
        assert!(trunc_err.contains("truncated"), "{trunc_err}");

        // 2. Empty TypeSpec.Signature blob (`[]`).
        let mut empty = valid_bytes.clone();
        empty[sig_pos] = 0x00;
        let empty_err = crate::win32_metadata::validate_winmd_bytes(&empty).unwrap_err();
        assert!(
            empty_err.contains("empty TypeSpec.Signature"),
            "{empty_err}"
        );

        // 3. Trailing byte in TypeSpec.Signature blob (`[0x08, 0x08]`: valid I4 followed by extra I4).
        let mut trailing = valid_bytes.clone();
        trailing[sig_pos] = 0x02;
        trailing[sig_pos + 1] = 0x08;
        trailing[sig_pos + 2] = 0x08;
        let trailing_err = crate::win32_metadata::validate_winmd_bytes(&trailing).unwrap_err();
        assert!(
            trailing_err.contains("trailing bytes in TypeSpec.Signature"),
            "{trailing_err}"
        );

        // 4. Tags that `Blob::read_type_code` panics on (`SZARRAY`, `MVAR`, `PTR`, `BYREF`, `CMOD_OPT`)
        //    must be rejected by BOTH `validate_winmd_bytes` AND direct `find_default_interface_name`.
        for (label, replacement, expected_direct) in [
            ("SZARRAY", &[0x02u8, 0x1D, 0x08][..], "SZARRAY"),
            ("MVAR", &[0x02u8, 0x1E, 0x00][..], "MVAR"),
            ("PTR", &[0x02u8, 0x0F, 0x08][..], "PTR"),
            ("BYREF", &[0x02u8, 0x10, 0x08][..], "BYREF"),
            ("CMOD_OPT", &[0x03u8, 0x20, 0x05, 0x08][..], "0x20"),
        ] {
            let mut patched = valid_bytes.clone();
            patched[sig_pos..sig_pos + replacement.len()].copy_from_slice(replacement);
            let preflight_err = crate::win32_metadata::validate_winmd_bytes(&patched).unwrap_err();
            assert!(
                preflight_err.contains("unsupported element type")
                    && preflight_err.contains("TypeSpec.Signature"),
                "{label}: {preflight_err}"
            );
            // Also exercise `find_default_interface_name` directly (without preflight) to verify
            // our bounded decoder never panics even on raw reader::Index inputs.
            let raw_index = reader::Index::new(vec![reader::File::new(patched).unwrap()]);
            let bad_def = raw_index.expect("Tests.CorruptSpec", "BadClass");
            let direct_err = super::find_default_interface_name(&bad_def).unwrap_err();
            assert!(
                direct_err.contains("Tests.CorruptSpec.BadClass")
                    && direct_err.contains(expected_direct),
                "{label}: {direct_err}"
            );
        }

        // 5. Out-of-range `ELEMENT_TYPE_VAR(99)` inside `[Default] IVector<VAR(99)>` on a
        //    non-generic runtime class passes `validate_winmd_bytes` (VAR is valid on generic
        //    definitions) and must be rejected cleanly both directly AND when inherited by a
        //    derived child class without indexing `generics[99]`.
        let mut var99 = valid_bytes.clone();
        var99[sig_pos + 5] = 0x13;
        var99[sig_pos + 6] = 0x63;
        crate::win32_metadata::validate_winmd_bytes(&var99).unwrap();
        let var99_index = reader::Index::new(vec![reader::File::new(var99).unwrap()]);
        let var99_def = var99_index.expect("Tests.CorruptSpec", "BadClass");
        let var99_err = super::find_default_interface_name(&var99_def).unwrap_err();
        assert!(
            var99_err.contains("Tests.CorruptSpec.BadClass")
                && var99_err.contains("open generic")
                && var99_err.contains("VAR"),
            "{var99_err}"
        );
        let child_err = super::parse_class_from_ctx(
            super::ParseContext::uncached(&var99_index),
            "Tests.CorruptSpec",
            "DerivedChild",
        )
        .unwrap_err();
        assert!(
            child_err.contains("Tests.CorruptSpec.BadClass")
                && child_err.contains("open generic")
                && child_err.contains("VAR"),
            "{child_err}"
        );

        // 5b. `ELEMENT_TYPE_ARRAY` constraints matching `windows-metadata`'s `Blob::read_type_code`
        //     (`rank == 1`, `num_sizes == 1`, `num_lo_bounds <= 1`, `lo_bound == 0`).
        for (label, replacement, expected) in [
            (
                "ARRAY rank=2",
                &[0x05u8, 0x14, 0x08, 0x02, 0x01, 0x04, 0x00][..],
                "ARRAY rank 2",
            ),
            (
                "ARRAY num_sizes=0",
                &[0x04u8, 0x14, 0x08, 0x01, 0x00, 0x00][..],
                "ARRAY num_sizes 0",
            ),
            (
                "ARRAY num_lo_bounds=2",
                &[0x06u8, 0x14, 0x08, 0x01, 0x01, 0x04, 0x02][..],
                "ARRAY num_lo_bounds 2",
            ),
            (
                "ARRAY truncated lo_bound",
                &[0x06u8, 0x14, 0x08, 0x01, 0x01, 0x04, 0x01][..],
                "truncated",
            ),
        ] {
            let mut patched = valid_bytes.clone();
            patched[sig_pos..sig_pos + replacement.len()].copy_from_slice(replacement);
            let err = crate::win32_metadata::validate_winmd_bytes(&patched).unwrap_err();
            assert!(err.contains(expected), "{label}: {err}");
        }
        // Valid fixed array shape (`[0x14, 0x08 (I4), rank=1, num_sizes=1, size=4, num_lo_bounds=0]`)
        // passes preflight cleanly; `lo_bound == 1` (7-byte blob) is rejected cleanly.
        let mut valid_array = valid_bytes.clone();
        valid_array[sig_pos..sig_pos + 7]
            .copy_from_slice(&[0x06, 0x14, 0x08, 0x01, 0x01, 0x04, 0x00]);
        crate::win32_metadata::validate_winmd_bytes(&valid_array).unwrap();
        let mut array_file = writer::File::new("ArrayLoBound.winmd");
        let array_obj = array_file.TypeRef("System", "Object");
        let array_class = array_file.TypeDef(
            "Tests.CorruptSpec",
            "ArrayHolder",
            writer::TypeDefOrRef::TypeRef(array_obj),
            TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::WindowsRuntime,
        );
        array_file.InterfaceImpl(
            array_class,
            &Type::Name(windows_metadata::TypeName {
                namespace: "Windows.Foundation.Collections".into(),
                name: "IMap`2".into(),
                generics: vec![
                    Type::named("Tests.CorruptSpec", "DummyArg"),
                    Type::named("Tests.CorruptSpec", "DummyArg"),
                ],
            }),
        );
        let array_bytes = array_file.into_stream();
        let array_sig_pos = array_bytes
            .windows(9)
            .position(|w| {
                w[0] == 0x08
                    && w[1] == 0x15
                    && w[2] == 0x12
                    && w[4] == 0x02
                    && w[5] == 0x11
                    && w[7] == 0x11
            })
            .expect("locate 8-byte TypeSpec GENERICINST blob");
        let mut bad_lo_bound = array_bytes.clone();
        bad_lo_bound[array_sig_pos..array_sig_pos + 8]
            .copy_from_slice(&[0x07, 0x14, 0x08, 0x01, 0x01, 0x04, 0x01, 0x01]);
        let lo_bound_err = crate::win32_metadata::validate_winmd_bytes(&bad_lo_bound).unwrap_err();
        assert!(lo_bound_err.contains("ARRAY lo_bound 1"), "{lo_bound_err}");
        let mut ok_lo_bound = array_bytes;
        ok_lo_bound[array_sig_pos..array_sig_pos + 8]
            .copy_from_slice(&[0x07, 0x14, 0x08, 0x01, 0x01, 0x04, 0x01, 0x00]);
        crate::win32_metadata::validate_winmd_bytes(&ok_lo_bound).unwrap();

        // 6. Invalid / out-of-bounds InterfaceImpl.Interface coded index (`0xFFFF`, tag 3)
        //    and out-of-bounds TypeSpec RID (`(2 << 2) | 2 = 0x000A`).
        let bsjb = valid_bytes
            .windows(4)
            .position(|w| w == b"BSJB")
            .expect("locate BSJB");
        let version_len =
            u32::from_le_bytes(valid_bytes[bsjb + 12..bsjb + 16].try_into().unwrap()) as usize;
        let stream_count = u16::from_le_bytes(
            valid_bytes[bsjb + 18 + version_len..bsjb + 20 + version_len]
                .try_into()
                .unwrap(),
        ) as usize;
        let mut cursor = bsjb + 20 + version_len;
        let mut tables_off = 0usize;
        let mut tables_len = 0usize;
        for _ in 0..stream_count {
            let off =
                u32::from_le_bytes(valid_bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(valid_bytes[cursor + 4..cursor + 8].try_into().unwrap())
                as usize;
            let name_start = cursor + 8;
            let nul = valid_bytes[name_start..]
                .iter()
                .position(|&b| b == 0)
                .unwrap();
            if &valid_bytes[name_start..name_start + nul] == b"#~" {
                tables_off = bsjb + off;
                tables_len = len;
                break;
            }
            cursor = name_start + ((nul + 4) & !3);
        }
        let row_pos = valid_bytes[tables_off..tables_off + tables_len]
            .windows(4)
            .position(|w| w == [0x02, 0x00, 0x06, 0x00])
            .expect("locate InterfaceImpl row");

        for bad_code in [0xFFFFu16, 0x000Au16, 0x0000u16] {
            let mut bad_iface = valid_bytes.clone();
            bad_iface[tables_off + row_pos + 2..tables_off + row_pos + 4]
                .copy_from_slice(&bad_code.to_le_bytes());
            let err = crate::win32_metadata::validate_winmd_bytes(&bad_iface).unwrap_err();
            assert!(err.contains("InterfaceImpl.Interface"), "{err}");
            assert!(err.contains("TypeDefOrRef"), "{err}");
        }

        let mut bad_class = valid_bytes;
        bad_class[tables_off + row_pos..tables_off + row_pos + 2]
            .copy_from_slice(&0x0000u16.to_le_bytes());
        let class_err = crate::win32_metadata::validate_winmd_bytes(&bad_class).unwrap_err();
        assert!(class_err.contains("InterfaceImpl.Class"), "{class_err}");
    }

    #[test]
    fn sdk_void_fills_with_u32_outputs_have_a_reviewed_count_contract() {
        use windows_metadata::{ParamAttributes, Type};
        let session = super::MetadataSession::try_open(&crate::test_metadata::windows_winmd())
            .unwrap()
            .unwrap();
        let mut matches = Vec::new();
        for def in session.index().all() {
            if !def
                .flags()
                .contains(windows_metadata::TypeAttributes::Interface)
            {
                continue;
            }
            let generics: Vec<_> = def
                .generic_params()
                .enumerate()
                .map(|(i, _)| Type::Generic(i as u16))
                .collect();
            for method in def.methods() {
                let sig = method.signature(&generics);
                if sig.return_type != Type::Void {
                    continue;
                }
                let outputs: Vec<_> = method
                    .params()
                    .filter(|p| p.sequence() > 0)
                    .zip(&sig.types)
                    .filter(|(p, _)| p.flags().contains(ParamAttributes::Out))
                    .map(|(_, t)| t)
                    .collect();
                if outputs.iter().any(|t| matches!(t, Type::Array(_)))
                    && outputs.contains(&&Type::U32)
                {
                    let iface = super::parse_interface(session.ctx(), def.namespace(), def.name())
                        .unwrap()
                        .unwrap();
                    let parsed = iface
                        .methods
                        .iter()
                        .find(|m| m.raw_name == method.name())
                        .unwrap();
                    matches.push((
                        format!("{}.{}.{}", def.namespace(), def.name(), method.name()),
                        parsed.explicit_fill_count,
                    ));
                }
            }
        }
        assert_eq!(
            matches,
            [(
                "Windows.Networking.XboxLive.IXboxLiveDeviceAddress.GetSnapshotAsBytes".to_string(),
                true
            )]
        );
    }

    #[test]
    fn windows_sdk_all_typedefs_pass_strict_iid_and_default_interface_validation() {
        let winmd = crate::test_metadata::windows_winmd();
        let session = super::MetadataSession::try_open(&winmd)
            .expect("pinned Windows.winmd preflight")
            .expect("pinned Windows.winmd");
        let index = session.index();
        let ctx = session.ctx();
        let mut checked = 0usize;
        let mut default_count = 0usize;
        for def in index.all() {
            super::extract_iid(&def).unwrap_or_else(|error| {
                panic!("strict GuidAttribute check failed on pinned Windows.winmd: {error}")
            });
            if super::resolve_default_interface_def(index, &def)
                .unwrap_or_else(|error| {
                    panic!(
                        "strict DefaultAttribute target check failed on pinned Windows.winmd: {error}"
                    )
                })
                .is_some()
            {
                let resolved_type = super::find_default_interface_type(&def, ctx)
                    .unwrap_or_else(|error| {
                        panic!("find_default_interface_type failed on pinned Windows.winmd: {error}")
                    });
                assert!(resolved_type.is_some());
                let _ = super::parse_default_interface(ctx, &def).unwrap_or_else(|error| {
                    panic!("parse_default_interface failed on pinned Windows.winmd: {error}")
                });
                default_count += 1;
            }
            checked += 1;
        }
        assert!(
            checked > 1000,
            "expected pinned Windows.winmd TypeDefs, found {checked}"
        );
        assert!(
            default_count > 500,
            "expected resolved default interfaces in pinned Windows.winmd, found {default_count}"
        );
    }
}
