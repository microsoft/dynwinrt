// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Projected IR types for JS/DTS code generation.
//!
//! The projection layer converts `ClassMeta`/`InterfaceMeta`/`TypeMeta` (raw
//! winmd metadata) into these semantic types. All projection decisions —
//! naming, type mapping, async detection, event pairing, import classification
//! — happen during projection. The renderers (`render_js`, `render_dts`) are
//! purely mechanical formatters that consume these types.

use std::collections::{BTreeMap, BTreeSet};

/// How a method invocation is expressed at runtime.
pub enum InvokeExpr {
    /// Normal: `iface_var.method(vtable_idx).invoke(obj_expr, [args])`
    VtableInvoke {
        iface_var: String,
        vtable_index: usize,
        obj_expr: String,
        args: Vec<String>,
    },
    /// Factory: `Class.f_IFactory(factory => method.invoke(factory, args))`
    FactoryInvoke {
        class_name: String,
        factory_accessor: String,
        vtable_index: usize,
        args: Vec<String>,
    },
    /// Activation: `Class._defaultActivationFactory(factory => method.invoke(factory, []))`
    ActivationInvoke { class_full_name: String },
    /// Custom body (e.g. IClosable delegation, Symbol.iterator, collection helpers)
    CustomBody(Vec<String>),
}

/// Async behavior of a method.
#[derive(Clone)]
pub enum AsyncKind {
    None,
    /// IAsyncAction → `Promise<void>`
    Action,
    /// IAsyncOperation<T> → `Promise<T>`; String = TS inner type
    Operation(String),
    /// IAsyncActionWithProgress<P> — String = TS progress type
    ActionWithProgress(String),
    /// IAsyncOperationWithProgress<T,P> — (result_type, progress_type)
    OperationWithProgress(String, String),
}

/// Coarse element category for JS array/vector overloads so plain JS arrays
/// can be matched against `BoxableObject` peers (e.g. `putList(string[])` vs
/// `putList(Object)` receiving `[true]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsArrayElementKind {
    String,
    Guid,
    Boolean,
    Number,
    BigInt,
    Struct,
    Reference,
    Any,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsArgumentKind {
    String,
    Number,
    BigInt {
        unsigned: bool,
    },
    Boolean,
    ByteArray,
    /// A scalar WinRT array that also accepts a specific JS TypedArray
    /// (e.g. `"Int32Array"`, `"Float32Array"`, `"BigInt64Array"`).
    TypedArray(&'static str),
    Array(JsArrayElementKind),
    Delegate,
    /// A known projected class or interface wrapper supporting `instanceof`
    /// and optional QueryInterface fallback when an implementing/derived WinRT object is passed.
    NamedObject {
        name: String,
        iid_expr: Option<String>,
    },
    /// WinRT `Windows.Storage.Streams.IBuffer` input: accepts `IBuffer`, `Buffer`,
    /// QI-compatible objects, and `Uint8Array` (including Node `Buffer`).
    Buffer {
        wrapper: Option<String>,
        iid_expr: Option<String>,
    },
    /// A WinRT Map / MapView (accepts JS `Map`, the projected wrapper, or QI-compatible objects).
    Map {
        wrapper: Option<String>,
        iid_expr: Option<String>,
    },
    /// A WinRT `IIterable<IKeyValuePair<K, V>>` (accepts JS `Map`, `Array`, wrapper, or QI-compatible objects).
    IterableMap {
        wrapper: Option<String>,
        iid_expr: Option<String>,
    },
    /// A WinRT Vector / VectorView / Iterable (accepts JS `Array`, the projected wrapper, or QI-compatible objects).
    Vector {
        wrapper: Option<String>,
        iid_expr: Option<String>,
        element: JsArrayElementKind,
    },
    /// A nullable `IReference<T>` (accepts inner `T`, `null`, its `IReference_*` wrapper,
    /// or a QI-compatible `DynWinRtValue`).
    Reference {
        inner: Box<JsArgumentKind>,
        wrapper: Option<String>,
        iid_expr: Option<String>,
    },
    /// A plain JS struct object with its camelCase field names.
    Struct(Vec<String>),
    /// Unknown/external RuntimeClass or Interface (strictly COM object / null).
    Object,
    /// WinRT `Object` (`IInspectable`) accepting `WinRtAutoBoxable` (wide catch-all, lowest specificity).
    BoxableObject,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteViewKind {
    IBuffer,
    MemoryBuffer,
    MemoryBufferReference,
}

/// A projected member that appears in the class body.
#[derive(Clone)]
pub enum ProjectedMember {
    Constructor(ProjectedConstructor),
    /// JS-only static native-wrapping factory (`_fromNative`, `_fromNativeExact`, `_fromNativeBorrowed`).
    FromNative {
        name: String,
        obj_expr: String,
    },
    Property(ProjectedProperty),
    Method(ProjectedMethod),
    Event(ProjectedEvent),
    Symbol(ProjectedSymbol),
    /// `.as<T>()` generic cast
    AsCast,
    /// `.close()` from the projected IClosable interface.
    Close {
        interface_name: String,
    },
    /// `.withByteView<T>(callback)` scoped zero-copy byte view on `IBuffer` / `Buffer` / `IMemoryBuffer` / `IMemoryBufferReference`.
    WithByteView(ByteViewKind),
}

#[derive(Clone)]
pub struct ProjectedParam {
    pub name: String,
    pub ts_type: String,
    pub optional: bool,
    /// If this param is a delegate, stores info for auto-wrapping in JS
    pub delegate_wrap: Option<DelegateWrapInfo>,
}

#[derive(Clone)]
pub struct DelegateWrapInfo {
    pub delegate_name: String,
    pub callable_type: String,
    pub callback_type: String,
    pub create_function: String,
}

#[derive(Clone)]
pub struct ProjectedConstructor {
    /// Public TypeScript constructor overloads. Empty means no public constructor.
    pub overloads: Vec<Vec<ProjectedParam>>,
    /// Protected TypeScript constructor overloads (when a composable class has
    /// protected composable constructors and no public constructors).
    pub protected_overloads: Vec<Vec<ProjectedParam>>,
    /// Lines for the constructor body (JS only)
    pub body_lines: Vec<String>,
}

#[derive(Clone)]
pub struct ProjectedProperty {
    pub name: String,
    pub ts_type: String,
    pub setter_ts_type: Option<String>,
    pub readonly: bool,
    pub is_static: bool,
    pub doc: Option<DocInfo>,
    /// Full expression for getter return value (e.g. `_IFoo.method(6).invoke(this._obj, []).toString()`)
    pub getter_expr: String,
    pub getter_reader: Option<&'static str>,
    /// Full invocation line for setter (e.g. `_IFoo.method(7).invoke(this._obj, [DynWinRtValue.hstring(value)]);`)
    pub setter_line: Option<String>,
    /// Temporary required-interface IID cast around the getter body.
    pub getter_cast_iid: Option<String>,
    /// Temporary required-interface IID cast around the setter body.
    pub setter_cast_iid: Option<String>,
}

#[derive(Clone)]
pub struct ProjectedMethod {
    pub name: String,
    pub doc: Option<DocInfo>,
    pub params: Vec<ProjectedParam>,
    pub argument_kinds: Vec<Option<JsArgumentKind>>,
    pub return_type: String,
    pub async_kind: AsyncKind,
    pub is_static: bool,
    /// Raw invoke expression producing DynWinRtValue (used by async scaffolding)
    pub invoke_expr: String,
    /// For sync non-void: full return expression including conversion
    pub sync_return_expr: Option<String>,
    /// For async: expression to convert `_v` into the user-facing type
    pub async_convert_v: Option<String>,
    /// For WithProgress: expression to convert progress `_p` into the user-facing type
    pub progress_convert: Option<String>,
    /// True if the method has no return value (not async)
    pub is_void: bool,
    /// For array out params: pre-computed return expression
    pub array_return_expr: Option<String>,
    /// Delegate params that need wrapping in JS before invoke: (param_name, delegate_name)
    pub delegate_wraps: Vec<(String, String)>,
    /// If true, the method is emitted in JS but hidden from DTS declarations
    pub js_only: bool,
    /// Original method name before OverloadAttribute rename (camelCase).
    /// When set, this method is part of an overload group and should be
    /// merged with other methods sharing the same `overload_of` name.
    pub overload_of: Option<String>,
    /// Temporary required-interface IID cast around the native invocation.
    pub target_cast_iid: Option<String>,
}

impl ProjectedMethod {
    /// Canonical overload deduplication key ignoring parameter names so
    /// identical signatures differing only in parameter naming do not duplicate.
    pub fn overload_signature_key(&self) -> String {
        let params = self
            .params
            .iter()
            .map(|p| format!("{}:{}", p.ts_type, p.optional))
            .collect::<Vec<_>>()
            .join(",");
        format!("{}|{}|{}", self.is_static, self.name, params)
    }
}

#[derive(Clone)]
pub struct ProjectedEvent {
    pub subscribe_name: String,
    pub unsubscribe_name: String,
    pub callback_type: String,
    pub callable_type: Option<String>,
    pub is_static: bool,
    pub doc: Option<DocInfo>,
    // JS body details
    pub delegate_create: Option<String>,
    pub legacy_callback: Option<LegacyEventCallback>,
    pub add_iface_var: String,
    pub add_vtable_index: usize,
    pub add_obj_expr: String,
    pub remove_vtable_index: Option<usize>,
    pub remove_iface_var: String,
    pub remove_obj_expr: String,
    /// Temporary required-interface IID cast around subscribe/unsubscribe calls.
    pub cast_iid: Option<String>,
}

#[derive(Clone)]
pub struct LegacyEventCallback {
    pub delegate_name: String,
    pub callback: String,
    pub runtime_guard: Option<String>,
}

#[derive(Clone)]
pub enum SymbolKind {
    ToString {
        iface_name: String,
    },
    ToPrimitive,
    ToStringTag {
        tag: String,
    },
    Iterator {
        element_type: String,
        body_lines: Vec<String>,
    },
    CollectionLength,
    CollectionAt {
        element_type: String,
    },
    CollectionToArray {
        element_type: String,
    },
    IteratorNext {
        element_type: String,
    },
    MapIterator {
        key_type: String,
        value_type: String,
        object_values: bool,
    },
    MapEntries {
        key_type: String,
        value_type: String,
        iter_helper: String,
        key_convert: String,
        value_convert: String,
    },
    MapKeys {
        key_type: String,
        iter_helper: String,
        key_convert: String,
    },
    MapValues {
        value_type: String,
        iter_helper: String,
        value_convert: String,
    },
    MapForEach {
        key_type: String,
        value_type: String,
    },
}

#[derive(Clone)]
pub struct ProjectedSymbol {
    pub kind: SymbolKind,
    pub doc: Option<String>,
}

#[derive(Clone)]
pub struct DocInfo {
    pub summary: Option<String>,
    pub deprecated: Option<String>,
    pub returns: Option<String>,
    pub params: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct ProjectedImport {
    pub symbols: Vec<String>,
    pub from: String,
    /// true = JS only (IID_*, PARAM_TYPES), not in DTS
    pub runtime_only: bool,
    /// true = DTS only (type aliases), not in JS
    pub dts_only: bool,
    /// true = the dynwinrt runtime package (`@microsoft/dynwinrt` or the
    /// `--import-name` override); prevents ESM->CJS conversion from
    /// misclassifying it as a sibling module.
    pub is_runtime_package: bool,
}

/// Disposition of a required interface.
pub enum RequiredIfaceDisposition {
    /// Imported from its own generated file
    Imported,
    /// Inline wrapper class generated within this file
    InlineWrapper,
}

pub struct ProjectedRequiredIface {
    pub name: String,
    pub iid: String,
    pub disposition: RequiredIfaceDisposition,
    pub members: Vec<ProjectedMember>,
    pub registration: Option<String>,
    pub has_static_from: bool,
    pub has_parameterized_cast: bool,
    /// Whether this required interface is `Windows.Foundation.IClosable`.
    pub is_closable: bool,
}

pub struct ProjectedStruct {
    pub name: String,
    pub requires_struct_fields: bool,
    pub fields: Vec<(String, String)>,
    pub unpack_params: &'static str,
    pub unpack_body: Vec<String>,
    pub pack_body: Vec<String>,
    pub type_expr: String,
    pub namespace: String,
}

pub struct ProjectedEnum {
    pub name: String,
    pub is_flags: bool,
    pub doc: Option<DocInfo>,
    pub members: Vec<ProjectedEnumMember>,
    /// Lazy `T.enumType(...)` body emitted inside internal `_enumType_<Name>(T)`.
    pub type_expr: String,
}

pub struct ProjectedEnumMember {
    pub name: String,
    pub value: i64,
    pub doc: Option<String>,
}

#[derive(Clone)]
pub struct ProjectedOverridableMethod {
    pub interface_iid: String,
    pub vtable_index: usize,
    pub name: String,
    pub js_body: String,
    pub dts_signature: String,
}

#[derive(Clone)]
pub struct ProjectedComposableSupport {
    /// Lazy private-slot base method tables (`let __base_IFoo; const __getBase_IFoo = ...`)
    pub base_slot_tables: Vec<String>,
    /// Support code (e.g. embedded delegate wrappers for overridable interfaces)
    pub support_code: String,
    /// Declarations (e.g. embedded delegate types in `.d.ts`)
    pub declarations: String,
    /// Override spec and all-override-name tables emitted at module scope (JS only)
    pub override_tables: String,
    /// Base methods emitted on the class prototype (`protected` in `.d.ts`)
    pub base_methods: Vec<ProjectedOverridableMethod>,
    /// Emit `dispose(): void` on the class (composable, non-IClosable, non-colliding)
    pub emit_dispose_method: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedRuntimeClassRegistration {
    pub full_name: String,
    pub ancestor_classes: Vec<String>,
}

#[derive(Clone)]
pub struct ProjectedWritableProp {
    pub name: String,
    pub ts_type: String,
    pub doc: Option<DocInfo>,
}

#[derive(Clone)]
pub struct ProjectedWritableProps {
    /// Allocated export name for the companion interface (e.g. `TextBlockWritableProps`).
    pub name: String,
    /// Optional generated base class companion type to extend (e.g. `FrameworkElementWritableProps`).
    pub extends: Option<String>,
    /// Property names inherited from `extends` that are shadowed on this class
    /// (with a different setter type or hidden by a readonly/non-property member)
    /// and therefore omitted from the base interface via `Omit<Base, ...>`.
    pub omit_from_extends: Vec<String>,
    /// Writable instance properties declared directly on this interface body.
    pub props: Vec<ProjectedWritableProp>,
}

pub struct ProjectedClass {
    pub name: String,
    pub doc: Option<DocInfo>,
    pub members: Vec<ProjectedMember>,
    pub required_ifaces: Vec<ProjectedRequiredIface>,
    /// Static factory/static interface accessor methods (JS only)
    pub static_accessors: Vec<String>,
    /// Module-local slot caches initialized after the class declaration.
    pub factory_bindings: Vec<String>,
    /// Whether this class implements `Windows.Foundation.IClosable`.
    pub is_closable: bool,
    /// Composable subclassing and `[Overridable]` support (`None` for non-composable classes).
    pub composable: Option<ProjectedComposableSupport>,
    /// On-demand runtime-class self-registration metadata (`None` in eager mode or for non-projectable classes).
    pub runtime_class_registration: Option<ProjectedRuntimeClassRegistration>,
    /// Additive `.d.ts` companion interface describing writable instance properties
    /// (`None` for static-only classes).
    pub writable_props: Option<ProjectedWritableProps>,
    /// Standalone shared required interfaces whose QI-casting prototype members
    /// are installed via `installInterfaceMixin(this.prototype, _castProto_IFoo(), ...)`
    /// in exact `required_interfaces` priority order.
    pub shared_mixins: Vec<String>,
    /// Indices into `members` omitted from JS class body emission because they
    /// are provided by `shared_mixins` (still emitted in `.d.ts`).
    pub mixin_delegated_members: std::collections::HashSet<usize>,
}

pub struct DirectClosableDispose {
    pub iid_const: String,
    pub reg_var: String,
    pub vtable_index: usize,
}

pub struct ProjectedIface {
    pub name: String,
    pub doc: Option<DocInfo>,
    pub iid_const: Option<ProjectedIidConst>,
    pub has_static_from: bool,
    pub has_parameterized_cast: bool,
    pub members: Vec<ProjectedMember>,
    /// Optional QI-casting prototype members exported as internal `_castProto_<Name>()`
    /// for standalone non-delegate, non-parameterized interfaces.
    pub shared_mixin_members: Vec<ProjectedMember>,
    pub is_delegate: bool,
    /// Whether this interface is or flattens `Windows.Foundation.IClosable`.
    pub is_closable: bool,
    /// When a flattened `IClosable` is shadowed by an own `close` member,
    /// `[Symbol.dispose]()` dispatches directly to canonical `IClosable::Close`.
    pub direct_closable_dispose: Option<DirectClosableDispose>,
    pub(crate) implementation: super::super::shared::implementation::ImplementationProjection,
}

pub struct ProjectedIidConst {
    pub name: String,
    pub rhs_expr: String,
    pub ts_type: String,
    /// Whether the IID should be `export const` (standalone interfaces) vs private `const` (class-owned)
    pub exported: bool,
}

pub struct ProjectedDelegate {
    pub name: String,
    pub iid_rhs: String,
    pub iid_ts_type: String,
    pub has_param_types: bool,
    pub param_types_expr: String,
    pub param_types_ts_type: String,
    /// Callback type signature for .d.ts, e.g. `(stream: StreamedFileDataRequest) => void`
    pub callback_type: Option<String>,
    pub runtime_helpers: Vec<String>,
    pub(crate) projection: super::super::shared::implementation::ImplementationProjection,
}

#[derive(Clone, Debug)]
pub struct ProjectedRegistration {
    /// Local method-handle accessor name (e.g. `"_mIFrameworkElement"`).
    pub accessor_name: String,
    /// When `Some(module_name)`, delegates to the exported `_m<Name>` accessor
    /// from standalone `./<module_name>.js`.
    pub shared_from_module: Option<String>,
    /// True when this module owns and exports `accessor_name` as its own
    /// standalone interface registration (never pruned).
    pub exported: bool,
    /// Inline registration JS code (non-empty when `shared_from_module` is `None`).
    pub inline_code: String,
}

/// A complete projected file ready for rendering.
pub struct ProjectedFile {
    pub name: String,
    pub flags_helper: String,
    pub imports: Vec<ProjectedImport>,
    /// IID constants (rendered as `const` in JS, `declare const` in DTS)
    pub iid_consts: Vec<ProjectedIidConst>,
    /// Interface registration blocks (JS only)
    pub registrations: Vec<ProjectedRegistration>,
    pub structs: Vec<ProjectedStruct>,
    pub classes: Vec<ProjectedClass>,
    pub enums: Vec<ProjectedEnum>,
    pub ifaces: Vec<ProjectedIface>,
    pub delegates: Vec<ProjectedDelegate>,
    /// Whether the file needs the _unwrap helper
    pub needs_unwrap_helper: bool,
    /// Whether the file needs the IActivationFactory registration (JS only)
    pub needs_activation_factory: bool,
}

impl ProjectedFile {
    pub fn public_type_exports(&self) -> BTreeSet<String> {
        let mut exports = self
            .ifaces
            .iter()
            .flat_map(|iface| iface.implementation.exports.iter().cloned())
            .collect::<BTreeSet<_>>();
        for class in &self.classes {
            if let Some(ref writable_props) = class.writable_props {
                exports.insert(writable_props.name.clone());
            }
        }
        for delegate in &self.delegates {
            exports.extend(
                delegate
                    .projection
                    .exports
                    .iter()
                    .filter(|name| !delegate.runtime_helpers.contains(name))
                    .cloned(),
            );
        }
        if self.classes.is_empty()
            && self.ifaces.is_empty()
            && self.enums.is_empty()
            && self.delegates.is_empty()
        {
            for structure in &self.structs {
                exports.insert(structure.name.clone());
            }
        }
        exports
    }

    pub fn public_exports(&self) -> BTreeSet<String> {
        let mut exports = BTreeSet::new();
        exports.extend(self.classes.iter().map(|class| class.name.clone()));
        exports.extend(self.classes.iter().flat_map(|class| {
            class
                .required_ifaces
                .iter()
                .map(|interface| interface.name.clone())
        }));
        exports.extend(self.enums.iter().map(|en| en.name.clone()));
        exports.extend(
            self.ifaces
                .iter()
                .filter(|iface| !iface.is_delegate)
                .map(|iface| iface.name.clone()),
        );
        for structure in &self.structs {
            exports.insert(format!("pack{}", structure.name));
            exports.insert(format!("unpack{}", structure.name));
        }
        exports.extend(
            self.delegates
                .iter()
                .flat_map(|delegate| delegate.runtime_helpers.iter().cloned()),
        );
        exports
    }

    pub fn internal_exports(&self) -> BTreeSet<String> {
        let mut exports = self
            .iid_consts
            .iter()
            .filter(|constant| constant.exported)
            .map(|constant| constant.name.clone())
            .collect::<BTreeSet<_>>();
        for reg in &self.registrations {
            if reg.exported {
                exports.insert(reg.accessor_name.clone());
            }
        }
        for iface in &self.ifaces {
            if !iface.shared_mixin_members.is_empty() {
                exports.insert(super::signature::interface_mixin_export_name(&iface.name));
            }
        }
        for en in &self.enums {
            exports.insert(super::signature::enum_type_export_name(&en.name));
        }
        for structure in &self.structs {
            exports.insert(format!("{}_Type", structure.name));
        }
        for delegate in &self.delegates {
            exports.insert(format!("IID_{}", delegate.name));
            if delegate.has_param_types {
                exports.insert(format!("{}_PARAM_TYPES", delegate.name));
            }
        }
        exports
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedImport {
    pub source: String,
    pub symbols: BTreeSet<String>,
    pub runtime_only: bool,
    pub dts_only: bool,
    pub is_runtime_package: bool,
    pub canonical_dependency: Option<String>,
}

#[derive(Clone, Debug)]
pub struct GeneratedModule {
    pub canonical_module: String,
    pub package_subpath: String,
    pub javascript: Option<String>,
    pub declarations: Option<String>,
    pub imports: Vec<PlannedImport>,
    pub public_exports: BTreeSet<String>,
    pub public_type_exports: BTreeSet<String>,
    pub primary_export: Option<String>,
    pub primary_exports: BTreeSet<String>,
    pub primary_type_exports: BTreeSet<String>,
    pub internal_exports: BTreeSet<String>,
    pub compatibility_aliases: BTreeSet<String>,
}

impl GeneratedModule {
    pub fn retained(canonical_module: impl Into<String>) -> Self {
        let canonical_module = canonical_module.into();
        Self {
            package_subpath: canonical_module.clone(),
            canonical_module,
            javascript: None,
            declarations: None,
            imports: Vec::new(),
            public_exports: BTreeSet::new(),
            public_type_exports: BTreeSet::new(),
            primary_export: None,
            primary_exports: BTreeSet::new(),
            primary_type_exports: BTreeSet::new(),
            internal_exports: BTreeSet::new(),
            compatibility_aliases: BTreeSet::new(),
        }
    }
}

#[derive(Default)]
pub struct GenerationPlan {
    pub modules: BTreeMap<String, GeneratedModule>,
}

impl GenerationPlan {
    pub fn insert(&mut self, module: GeneratedModule) -> Result<(), String> {
        if let Some(previous) = self.modules.get(&module.canonical_module)
            && previous.javascript.is_some()
            && (previous.javascript != module.javascript
                || previous.declarations != module.declarations
                || previous.public_exports != module.public_exports
                || previous.public_type_exports != module.public_type_exports
                || previous.internal_exports != module.internal_exports)
        {
            return Err(format!(
                "conflicting generated content for JavaScript canonical module `{}`",
                module.canonical_module
            ));
        }
        self.modules.insert(module.canonical_module.clone(), module);
        Ok(())
    }

    pub fn package_subpaths(&self) -> BTreeSet<String> {
        self.modules
            .values()
            .map(|module| module.package_subpath.clone())
            .collect()
    }

    pub fn render_root_index(&self) -> String {
        let mut output = String::from("// Generated by dynwinrt-codegen \u{2014} do not edit\n");
        let mut primary_owners = BTreeMap::new();
        let mut primary_type_owners = BTreeMap::new();
        for module in self.modules.values() {
            if let Some(name) = &module.primary_export {
                primary_owners.insert(name.clone(), module.canonical_module.clone());
            }
            for name in &module.primary_exports {
                primary_owners.insert(name.clone(), module.canonical_module.clone());
            }
            for name in &module.primary_type_exports {
                primary_type_owners.insert(name.clone(), module.canonical_module.clone());
            }
        }
        let mut seen = BTreeSet::new();
        let mut seen_types = BTreeSet::new();
        let modules = self
            .modules
            .values()
            .filter(|module| {
                module.canonical_module != "lifetime"
                    && module.canonical_module != "_runtime_classes"
            })
            .chain(self.modules.get("_runtime_classes"))
            .chain(self.modules.get("lifetime"));
        for module in modules {
            let exports = module
                .public_exports
                .iter()
                .filter(|name| {
                    primary_owners
                        .get(*name)
                        .is_none_or(|owner| owner == &module.canonical_module)
                        && seen.insert((*name).clone())
                })
                .cloned()
                .collect::<Vec<_>>();
            if !exports.is_empty() {
                output.push_str(&format!(
                    "export {{ {} }} from './{}.js';\n",
                    exports.join(", "),
                    module.canonical_module
                ));
            }
            let type_exports = module
                .public_type_exports
                .iter()
                .filter(|name| {
                    primary_type_owners
                        .get(*name)
                        .is_none_or(|owner| owner == &module.canonical_module)
                        && seen_types.insert((*name).clone())
                })
                .cloned()
                .collect::<Vec<_>>();
            if !type_exports.is_empty() {
                output.push_str(&format!(
                    "export type {{ {} }} from './{}.js';\n",
                    type_exports.join(", "),
                    module.canonical_module
                ));
            }
        }
        output
    }

    pub fn validate_dependencies(&self) -> Result<(), String> {
        for module in self.modules.values() {
            for import in &module.imports {
                if let Some(dependency) = &import.canonical_dependency
                    && !self.modules.contains_key(dependency)
                {
                    return Err(format!(
                        "JavaScript module `{}` requires missing canonical module `{dependency}`",
                        module.canonical_module
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod generation_plan_tests {
    use super::*;

    #[test]
    fn root_index_uses_structured_public_exports_only() {
        let mut plan = GenerationPlan::default();
        let mut module = GeneratedModule::retained("windows/foundation/Uri");
        module
            .public_exports
            .extend(["Uri".into(), "packPoint".into()]);
        module.internal_exports.insert("IID_Uri".into());
        module.primary_export = Some("Uri".into());
        plan.insert(module).unwrap();

        assert_eq!(
            plan.render_root_index(),
            "// Generated by dynwinrt-codegen — do not edit\n\
             export { Uri, packPoint } from './windows/foundation/Uri.js';\n"
        );
    }

    #[test]
    fn required_missing_canonical_dependencies_fail_closed() {
        let mut plan = GenerationPlan::default();
        let mut module = GeneratedModule::retained("contoso/Widget");
        module.imports.push(PlannedImport {
            source: "../shared/Missing.js".into(),
            symbols: ["Missing".into()].into_iter().collect(),
            runtime_only: false,
            dts_only: false,
            is_runtime_package: false,
            canonical_dependency: Some("shared/Missing".into()),
        });
        plan.insert(module).unwrap();

        assert_eq!(
            plan.validate_dependencies().unwrap_err(),
            "JavaScript module `contoso/Widget` requires missing canonical module `shared/Missing`"
        );
    }

    #[test]
    fn root_index_preserves_lifetime_as_the_final_module() {
        let mut plan = GenerationPlan::default();
        let mut lifetime = GeneratedModule::retained("lifetime");
        lifetime.public_exports.insert("projectAs".into());
        plan.insert(lifetime).unwrap();
        let mut module = GeneratedModule::retained("windows/foundation/Uri");
        module.public_exports.insert("Uri".into());
        plan.insert(module).unwrap();

        assert_eq!(
            plan.render_root_index(),
            "// Generated by dynwinrt-codegen — do not edit\n\
             export { Uri } from './windows/foundation/Uri.js';\n\
             export { projectAs } from './lifetime.js';\n"
        );
    }
}
