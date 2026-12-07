// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript projection of validated reverse-call contracts.

use std::collections::HashSet;

use crate::codegen::winrt::shared::implementation::{
    DelegateRuntime, ImplementationAbi, ImplementationHandlerKind, ImplementationMethod,
    ImplementationProjection, ImplementationType, WinRtImplementationPlan, delegate_runtime,
    project_delegate as delegate_contract, project_implementation,
    project_overridable_interface as shared_overridable_interface, validate_type,
};
use crate::codegen::winrt::shared::imports::{NO_DEFERRED, ireference_inner_type};
use crate::meta::{InterfaceMeta, MethodMeta, ParamDirection};
use crate::types::TypeMeta;

use super::JavaScriptProjectionContext;
use super::naming::{capitalize, to_camel_case};
use super::signature::{
    convert_return, is_unsigned_flags, normalize_unsigned_flags, ts_dynwinrt_type,
};

const VALUE_HELPERS: &[(&str, &str)] = &[
    (
        "__implementationCheck(",
        r#"
function __implementationCheck(value, valid, label) {
    if (!valid) throw new TypeError(`${label}: invalid implementation result`);
    return value;
}"#,
    ),
    (
        "__implementationField(",
        r#"
function __implementationField(value, name, label) {
    if (value === null || typeof value !== 'object') throw new TypeError(`${label}: expected a named result object`);
    const field = Object.getOwnPropertyDescriptor(value, name);
    if (!field || !Object.hasOwn(field, 'value')) throw new TypeError(`${label}: missing data field ${name}`);
    return field.value;
}"#,
    ),
    (
        "__implementationArray(",
        r#"
function __implementationArray(value, label, bytes = false, capacity = undefined) {
    if (!Array.isArray(value) && !(bytes && value instanceof Uint8Array)) throw new TypeError(`${label}: expected an array`);
    if (capacity !== undefined && value.length !== capacity) throw new RangeError(`${label}: FillArray result must match capacity ${capacity}`);
    return Array.from(value);
}"#,
    ),
    (
        "__implementationReference(",
        r#"
function __implementationReference(value, label) {
    if (value === null) return DynWinRtValue.nullValue();
    const raw = value instanceof DynWinRtValue ? value : value?._obj;
    if (!(raw instanceof DynWinRtValue)) throw new TypeError(`${label}: expected a managed WinRT value or null`);
    return raw;
}"#,
    ),
    (
        "__implementationSync(",
        r#"
function __implementationSync(value, label) {
    if (value !== null && (typeof value === 'object' || typeof value === 'function')) {
        if (require('node:util').types.isPromise(value)) {
            Promise.prototype.then.call(value, undefined, () => {});
        } else if (typeof value.then !== 'function') {
            return value;
        }
        throw new TypeError(`${label}: implementation callbacks must return synchronously, not a Promise or thenable`);
    }
    return value;
}"#,
    ),
];

const HANDLER_HELPER: &str = r#"
function __implementationHandler(handlers, name, label) {
    if (handlers === null || (typeof handlers !== 'object' && typeof handlers !== 'function')) throw new TypeError(`${label}: expected a handler object`);
    let owner = handlers;
    while (owner && owner !== Object.prototype && owner !== Function.prototype) {
        const property = Object.getOwnPropertyDescriptor(owner, name);
        if (property) {
            const callback = property.value;
            if (typeof callback !== 'function') throw new TypeError(`${label}: missing synchronous handler ${name} (accessors are not handlers)`);
            if (Object.prototype.toString.call(callback) === '[object AsyncFunction]' || Object.prototype.toString.call(callback) === '[object AsyncGeneratorFunction]') {
                throw new TypeError(`${label}.${name}: async handlers are not supported`);
            }
            return callback.bind(handlers);
        }
        owner = Object.getPrototypeOf(owner);
    }
    throw new TypeError(`${label}: missing synchronous handler ${name}`);
}
"#;

const REQUIRE_ARRAYS: &str = r#"
function __requireDelegateArrays() {
    if (typeof DynWinRtValue.prototype.arrayValues !== 'function') throw new TypeError('Reference array handoff requires a matching dynwinrt runtime with arrayValues()');
}"#;

const REQUIRE_STRUCTS: &str = r#"
function __requireDelegateStructs() {
    if (typeof DynWinRtStruct.prototype.release !== 'function') throw new TypeError('Reference struct handoff requires a matching dynwinrt runtime with DynWinRtStruct.release()');
}"#;

const OWNED_HANDOFF: &str = r#"
function __projectDelegateValues(raw, ownedSlots, arraySlots, project) {
    const values = raw.slice();
    const owners = new Set();
    const own = (value, read, adopt = true) => {
        owners.add(value);
        const item = read(value);
        const owner = adopt ? (item instanceof DynWinRtValue ? item : item?._obj) : undefined;
        if (owner !== value) {
            if (owner instanceof DynWinRtValue) owners.add(owner);
            value.release();
            owners.delete(value);
        }
        return item;
    };
    try {
        for (const slot of ownedSlots) owners.add(raw[slot]);
        for (const slot of arraySlots) {
            const elements = raw[slot].arrayValues();
            for (const element of elements) owners.add(element);
            values[slot] = elements;
        }
        return project(values, own);
    } catch (error) {
        for (const value of owners) value.release();
        throw error;
    } finally {
        for (const slot of arraySlots) raw[slot].release();
    }
}"#;

fn managed_array(typ: &ImplementationType) -> bool {
    matches!(&typ.abi, ImplementationAbi::Array(element) if element.carries_references())
}

fn managed_struct(typ: &ImplementationType) -> bool {
    matches!(&typ.abi, ImplementationAbi::Struct(_)) && typ.carries_references()
}

fn has_managed_struct(typ: &ImplementationType) -> bool {
    match &typ.abi {
        ImplementationAbi::Struct(_) => typ.carries_references(),
        ImplementationAbi::Array(element) => has_managed_struct(element),
        _ => false,
    }
}

fn project_values(
    values: &str,
    owned_slots: &[usize],
    array_slots: &[usize],
    expr: String,
) -> String {
    if owned_slots.is_empty() && array_slots.is_empty() {
        expr
    } else {
        format!(
            "__projectDelegateValues({values}, {owned_slots:?}, {array_slots:?}, ({values}, own) => ({expr}))"
        )
    }
}

fn uses_array_handoff(method: &ImplementationMethod) -> bool {
    method.parameters.iter().any(|p| managed_array(&p.typ))
        || method.return_type.as_ref().is_some_and(managed_array)
}

fn writes_struct_outputs(method: &ImplementationMethod) -> bool {
    method
        .parameters
        .iter()
        .any(|p| p.output_index.is_some() && has_managed_struct(&p.typ))
        || method.return_type.as_ref().is_some_and(has_managed_struct)
}

fn writes_struct_inputs(method: &ImplementationMethod) -> bool {
    method
        .parameters
        .iter()
        .any(|p| p.input_index.is_some() && has_managed_struct(&p.typ))
}

fn quote(value: &str) -> String {
    serde_json::to_string(value).expect("string serialization")
}

pub(crate) fn overridable_method_name(method: &MethodMeta) -> String {
    if method.is_property_getter {
        format!(
            "get{}",
            capitalize(method.name.strip_prefix("get_").unwrap_or(&method.name))
        )
    } else if method.is_property_setter {
        format!(
            "set{}",
            capitalize(method.name.strip_prefix("put_").unwrap_or(&method.name))
        )
    } else if method.is_event_add {
        format!(
            "add{}",
            capitalize(method.name.strip_prefix("add_").unwrap_or(&method.name))
        )
    } else if method.is_event_remove {
        format!(
            "remove{}",
            capitalize(method.name.strip_prefix("remove_").unwrap_or(&method.name))
        )
    } else {
        to_camel_case(&method.name)
    }
}

fn handler_name(method: &ImplementationMethod) -> String {
    let (prefix, raw) = match method.handler_kind {
        ImplementationHandlerKind::Method => return to_camel_case(&method.name),
        ImplementationHandlerKind::Getter => ("get", "get_"),
        ImplementationHandlerKind::Setter => ("set", "put_"),
        ImplementationHandlerKind::Add => ("add", "add_"),
        ImplementationHandlerKind::Remove => ("remove", "remove_"),
    };
    format!(
        "{prefix}{}",
        capitalize(method.name.strip_prefix(raw).unwrap_or(&method.name))
    )
}

fn input_name(name: &str, index: usize, fill: bool) -> String {
    let name = if name.is_empty() {
        format!("arg{index}")
    } else {
        to_camel_case(name)
    };
    if fill {
        format!("{name}Capacity")
    } else {
        name
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadSite {
    CallbackArgument,
    OwnedDelegateArgument,
    DelegateResult,
}

struct Projector<'a> {
    context: &'a JavaScriptProjectionContext,
    known: &'a HashSet<String>,
    delegate_type_names: &'a HashSet<String>,
    plan: &'a WinRtImplementationPlan,
    interface: &'a InterfaceMeta,
    hoisted: bool,
}

impl Projector<'_> {
    fn check_fn(&self) -> String {
        if self.hoisted {
            super::signature::ref_marker("ovrCheck")
        } else {
            "__implementationCheck".into()
        }
    }

    fn field_fn(&self) -> String {
        if self.hoisted {
            super::signature::ref_marker("ovrField")
        } else {
            "__implementationField".into()
        }
    }

    fn array_fn(&self) -> String {
        if self.hoisted {
            super::signature::ref_marker("ovrArray")
        } else {
            "__implementationArray".into()
        }
    }

    fn reference_call(&self, value: &str, label: &str) -> String {
        if self.hoisted {
            format!(
                "{}({value}, {}, DynWinRtValue)",
                super::signature::ref_marker("ovrReference"),
                quote(label)
            )
        } else {
            format!("__implementationReference({value}, {})", quote(label))
        }
    }

    fn sync_fn(&self) -> String {
        if self.hoisted {
            super::signature::ref_marker("ovrSync")
        } else {
            "__implementationSync".into()
        }
    }

    fn project_values_call(
        &self,
        values: &str,
        owned_slots: &[usize],
        array_slots: &[usize],
        expr: String,
    ) -> String {
        if owned_slots.is_empty() && array_slots.is_empty() {
            expr
        } else if self.hoisted {
            format!(
                "{}({values}, {owned_slots:?}, {array_slots:?}, ({values}, own) => ({expr}), DynWinRtValue)",
                super::signature::ref_marker("projectOwnedValues")
            )
        } else {
            project_values(values, owned_slots, array_slots, expr)
        }
    }
    fn delegate_name(&self, index: usize) -> String {
        self.context.implementation_helper_name(
            self.interface,
            &format!("delegate:{index}"),
            &format!("ImplementationDelegate{index}"),
        )
    }
    fn delegate_index(&self, typ: &TypeMeta) -> Option<usize> {
        self.plan
            .delegates
            .iter()
            .position(|delegate| delegate.typ.metadata == *typ)
    }

    fn is_delegate_type(&self, typ: &TypeMeta) -> bool {
        self.delegate_index(typ).is_some()
            || self.context.delegate_name(typ).is_some()
            || matches!(typ, TypeMeta::Interface { name, .. } if self.delegate_type_names.contains(name))
            || matches!(
                typ,
                TypeMeta::Parameterized {
                    namespace,
                    name,
                    piid,
                    args,
                } if self.delegate_type_names.contains(
                    &self.context.projected_parameterized_name(namespace, name, piid, args)
                )
            )
    }

    fn output_names(&self, method: &ImplementationMethod) -> Result<Vec<String>, String> {
        let mut names = method
            .output_names
            .iter()
            .map(|name| to_camel_case(name))
            .collect::<Vec<_>>();
        if names.iter().collect::<HashSet<_>>().len() != names.len() {
            return Err(format!("{} has colliding output names", method.name));
        }
        // A callable `then` field makes the entire named result a JS thenable.
        if method.output_count > 1 {
            for param in &method.parameters {
                if let Some(i) = param.output_index
                    && names[i] == "then"
                    && self.delegate_index(&param.typ.metadata).is_some()
                {
                    let mut escaped = "then_".to_string();
                    while names.contains(&escaped) {
                        escaped.push('_');
                    }
                    names[i] = escaped;
                }
            }
        }
        Ok(names)
    }

    fn native(&self, typ: &ImplementationType) -> String {
        match &typ.abi {
            ImplementationAbi::Array(element) => {
                format!("DynWinRtType.arrayType({})", self.native(element))
            }
            ImplementationAbi::Struct(fields) => {
                let TypeMeta::Struct {
                    namespace, name, ..
                } = &typ.metadata
                else {
                    unreachable!()
                };
                format!(
                    "DynWinRtType.structType({}, [{}])",
                    quote(&format!("{namespace}.{name}")),
                    fields
                        .iter()
                        .map(|field| self.native(field))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            ImplementationAbi::Reference => match &typ.metadata {
                TypeMeta::Interface { iid, .. } | TypeMeta::Delegate { iid, .. } => {
                    let kind = if self.delegate_index(&typ.metadata).is_some()
                        || matches!(typ.metadata, TypeMeta::Delegate { .. })
                    {
                        "delegate"
                    } else {
                        "interface"
                    };
                    format!("DynWinRtType.{kind}(WinGuid.parse({}))", quote(iid))
                }
                TypeMeta::RuntimeClass {
                    namespace,
                    name,
                    default_interface,
                } => {
                    let default = validate_type(
                        default_interface
                            .as_deref()
                            .expect("validated default interface"),
                        false,
                    )
                    .expect("validated type");
                    format!(
                        "DynWinRtType.runtimeClass({}, {})",
                        quote(&format!(
                            "{namespace}.{}",
                            self.context.metadata_type_name(namespace, name)
                        )),
                        self.native(&default)
                    )
                }
                TypeMeta::Parameterized { piid, args, .. } => format!(
                    "DynWinRtType.parameterized(WinGuid.parse({}), [{}])",
                    quote(piid),
                    args.iter()
                        .map(|typ| self
                            .native(&validate_type(typ, false).expect("validated argument")))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                TypeMeta::Object
                | TypeMeta::AsyncAction
                | TypeMeta::AsyncActionWithProgress(_)
                | TypeMeta::AsyncOperation(_)
                | TypeMeta::AsyncOperationWithProgress(_, _) => {
                    ts_dynwinrt_type(self.context, &typ.metadata)
                }
                _ => unreachable!("validated reference"),
            },
            ImplementationAbi::Scalar
            | ImplementationAbi::HResult
            | ImplementationAbi::Enum
            | ImplementationAbi::Guid
            | ImplementationAbi::HString => ts_dynwinrt_type(self.context, &typ.metadata),
        }
    }

    fn iid(&self, typ: &ImplementationType) -> String {
        if typ.metadata == TypeMeta::Object {
            "WinGuid.parse('af86e2e0-b12d-4c6a-9c5a-d7aa65101e90')".into()
        } else {
            format!("{}.iid()", self.native(typ))
        }
    }

    fn annotation(&self, typ: &ImplementationType, writing: bool) -> String {
        if let Some(index) = self.delegate_index(&typ.metadata) {
            return format!(
                "{}{} | null",
                self.delegate_name(index),
                if writing { " | DynWinRtValue" } else { "" }
            );
        }
        if let Some(inner) = ireference_inner_type(&typ.metadata) {
            return format!(
                "{}{} | null",
                self.annotation(
                    &validate_type(inner, false).expect("validated IReference"),
                    writing
                ),
                if writing && self.interface.is_delegate() {
                    " | DynWinRtValue"
                } else {
                    ""
                },
            );
        }
        match &typ.abi {
            ImplementationAbi::Array(element) => {
                let array = format!("({})[]", self.annotation(element, writing));
                if writing && element.metadata == TypeMeta::U8 {
                    format!("{array} | Uint8Array")
                } else {
                    array
                }
            }
            ImplementationAbi::Struct(fields) => {
                let TypeMeta::Struct {
                    fields: metadata, ..
                } = &typ.metadata
                else {
                    unreachable!()
                };
                format!(
                    "{{ {} }}",
                    metadata
                        .iter()
                        .zip(fields)
                        .map(|(field, typ)| {
                            format!(
                                "{}: {}",
                                to_camel_case(&field.name),
                                self.annotation(typ, writing)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            }
            ImplementationAbi::HResult => "number".into(),
            ImplementationAbi::Enum => match &typ.metadata {
                TypeMeta::Enum { name, .. } if self.known.contains(name) => name.clone(),
                _ => "number".into(),
            },
            ImplementationAbi::Reference => {
                let name = if self.is_delegate_type(&typ.metadata) {
                    "DynWinRtValue".into()
                } else {
                    match &typ.metadata {
                        TypeMeta::RuntimeClass { name, .. } | TypeMeta::Interface { name, .. }
                            if self.known.contains(name) =>
                        {
                            name.clone()
                        }
                        TypeMeta::Parameterized {
                            namespace,
                            name,
                            piid,
                            args,
                        } => {
                            let concrete = self
                                .context
                                .projected_parameterized_name(namespace, name, piid, args);
                            if self.known.contains(&concrete) {
                                concrete
                            } else {
                                "DynWinRtValue".into()
                            }
                        }
                        _ => "DynWinRtValue".into(),
                    }
                };
                if writing && name != "DynWinRtValue" && self.interface.is_delegate() {
                    format!("{name} | DynWinRtValue | null")
                } else {
                    format!("{name} | null")
                }
            }
            ImplementationAbi::Scalar | ImplementationAbi::Guid | ImplementationAbi::HString => {
                match typ.metadata {
                    TypeMeta::Bool => "boolean",
                    TypeMeta::I64 | TypeMeta::U64 => "bigint",
                    TypeMeta::String | TypeMeta::Guid => "string",
                    _ => "number",
                }
                .into()
            }
        }
    }

    fn read(&self, typ: &ImplementationType, value: &str, site: ReadSite) -> String {
        self.read_unowned(typ, value, site, false)
    }

    fn read_owned(&self, typ: &ImplementationType, value: &str, site: ReadSite) -> String {
        if let ImplementationAbi::Array(element) = &typ.abi
            && managed_array(typ)
        {
            let read = self.read_unowned(element, "v", site, true);
            return self.map_owned_elements(value, element, &read);
        }
        if typ.carries_references() {
            let adopt = !matches!(typ.abi, ImplementationAbi::Struct(_))
                && ireference_inner_type(&typ.metadata).is_none();
            return format!(
                "own({value}, v => {}, {adopt})",
                self.read_unowned(typ, "v", site, true)
            );
        }
        self.read_unowned(typ, value, site, false)
    }

    fn read_unowned(
        &self,
        typ: &ImplementationType,
        value: &str,
        site: ReadSite,
        tracked: bool,
    ) -> String {
        if let Some(index) = self.delegate_index(&typ.metadata) {
            let wrap = self.delegate_name(index);
            return match site {
                ReadSite::CallbackArgument | ReadSite::OwnedDelegateArgument => {
                    format!("{wrap}({value})")
                }
                ReadSite::DelegateResult => format!(
                    "{wrap}({value}, {})",
                    super::signature::ref_marker("trackProjectedValue")
                ),
            };
        }
        if let Some(inner) = ireference_inner_type(&typ.metadata) {
            let inner = validate_type(inner, false).expect("validated IReference value");
            let native = format!(
                "DynWinRtType.registerInterface('__dynwinrt_reverse_reference_' + iid.toString(), iid).addMethod('get_Value', new DynWinRtMethodSig().addOut({})).method(6).invoke(view, [])",
                self.native(&inner)
            );
            return format!(
                "((v) => {{ if (v.isNull()) return null; const iid = {}; const view = v.cast(iid); try {{ return {}; }} finally {{ view.release(); }} }})({value})",
                self.iid(typ),
                self.read_unowned(&inner, &native, site, tracked)
            );
        }
        match &typ.abi {
            ImplementationAbi::Array(element) => {
                let read = self.read_unowned(element, "v", site, false);
                format!("{value}.asArray().toValues().map(v => {read})")
            }
            ImplementationAbi::Struct(_) => {
                self.read_struct_from(typ, &format!("{value}.asStruct()"), site, tracked)
            }
            ImplementationAbi::Reference if typ.metadata.is_async() => {
                format!("((v) => v.isNull() ? null : v)({value})")
            }
            _ => convert_return(
                self.context,
                value,
                Some(&typ.metadata),
                false,
                self.known,
                &NO_DEFERRED,
            ),
        }
    }

    fn read_struct_from(
        &self,
        typ: &ImplementationType,
        struct_expr: &str,
        site: ReadSite,
        tracked: bool,
    ) -> String {
        let (
            ImplementationAbi::Struct(fields),
            TypeMeta::Struct {
                fields: metadata, ..
            },
        ) = (&typ.abi, &typ.metadata)
        else {
            unreachable!()
        };
        let members = metadata
            .iter()
            .zip(fields)
            .enumerate()
            .map(|(index, (field, field_typ))| {
                let expr = match &field_typ.abi {
                    ImplementationAbi::Reference => {
                        let getter = format!("s.getObject({index})");
                        if tracked {
                            let adopt = ireference_inner_type(&field_typ.metadata).is_none();
                            format!(
                                "own({getter}, v => {}, {adopt})",
                                self.read_unowned(field_typ, "v", site, true)
                            )
                        } else {
                            self.read_unowned(field_typ, &getter, site, false)
                        }
                    }
                    ImplementationAbi::Struct(_) => self.read_struct_from(
                        field_typ,
                        &format!("s.getStruct({index})"),
                        site,
                        tracked,
                    ),
                    _ => super::structs::struct_field_getter(
                        self.context,
                        &field_typ.metadata,
                        index,
                    ),
                };
                format!("{}: {expr}", to_camel_case(&field.name))
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "((s) => {{ try {{ return {{ {members} }}; }} finally {{ s.release?.(); }} }})({struct_expr})"
        )
    }

    fn map_owned_elements(&self, values: &str, element: &ImplementationType, read: &str) -> String {
        let adopt = !matches!(element.abi, ImplementationAbi::Struct(_))
            && ireference_inner_type(&element.metadata).is_none();
        format!("{values}.map(v => own(v, v => {read}, {adopt}))")
    }

    fn check_scalar(&self, typ: &ImplementationType, value: &str, label: &str) -> String {
        let integer = |min: &str, max: &str| {
            format!("typeof v === 'number' && Number.isInteger(v) && v >= {min} && v <= {max}")
        };
        let check = if is_unsigned_flags(&typ.metadata) {
            integer("-2147483648", "4294967295")
        } else {
            match typ.metadata.underlying_type() {
            TypeMeta::Bool => "typeof v === 'boolean'".into(),
            TypeMeta::String | TypeMeta::Guid => "typeof v === 'string'".into(),
            TypeMeta::I8 => integer("-128", "127"),
            TypeMeta::U8 => integer("0", "255"),
            TypeMeta::I16 => integer("-32768", "32767"),
            TypeMeta::U16 | TypeMeta::Char16 => integer("0", "65535"),
            TypeMeta::I32 | TypeMeta::Struct { .. } => integer("-2147483648", "2147483647"),
            TypeMeta::U32 => integer("0", "4294967295"),
            TypeMeta::I64 => "typeof v === 'bigint' && v >= -9223372036854775808n && v <= 9223372036854775807n".into(),
            TypeMeta::U64 => "typeof v === 'bigint' && v >= 0n && v <= 18446744073709551615n".into(),
            TypeMeta::F32 => "typeof v === 'number' && (!Number.isFinite(v) || Math.abs(v) <= 3.4028234663852886e38)".into(),
            TypeMeta::F64 => "typeof v === 'number'".into(),
            _ => unreachable!("validated scalar"),
            }
        };
        let check_fn = self.check_fn();
        format!("((v) => {check_fn}(v, {check}, {}))({value})", quote(label))
    }

    fn write(
        &self,
        typ: &ImplementationType,
        value: &str,
        label: &str,
        capacity: Option<&str>,
    ) -> String {
        let array_fn = self.array_fn();
        if let Some(inner) = ireference_inner_type(&typ.metadata) {
            let inner = validate_type(inner, false).expect("validated IReference");
            let boxed = if self.hoisted {
                format!(
                    "((_p) => {{ try {{ return DynWinRtValue.boxReference(_p, {}); }} finally {{ _p.release?.(); }} }})({})",
                    self.native(&inner),
                    self.write(&inner, "v", label, None),
                )
            } else {
                format!(
                    "DynWinRtValue.boxReference({}, {})",
                    self.write(&inner, "v", label, None),
                    self.native(&inner),
                )
            };
            return format!(
                "((v) => v === null ? DynWinRtValue.nullValue() : (v instanceof DynWinRtValue || v?._obj instanceof DynWinRtValue) ? {} : {boxed})({value})",
                self.reference_call("v", label),
            );
        }
        match &typ.abi {
            // The native input/output plan (or typed struct setter) does QI and
            // owns the resulting reference. Never create a second JS owner here.
            ImplementationAbi::Reference => self.reference_call(value, label),
            ImplementationAbi::Array(element)
                if matches!(element.abi, ImplementationAbi::HResult) =>
            {
                format!(
                    "DynWinRtArray.fromHresultValues({array_fn}({value}, {}, false, {}).map(v => {})).toValue()",
                    quote(label),
                    capacity.unwrap_or("undefined"),
                    self.check_scalar(element, "v", &format!("{label}[]"))
                )
            }
            ImplementationAbi::Array(element) => {
                if self.hoisted {
                    let owned_array_fn = super::signature::ref_marker("ovrOwnedArray");
                    format!(
                        "{owned_array_fn}({value}, {}, {}, {}, {}, v => {}, DynWinRtArray)",
                        quote(label),
                        element.metadata == TypeMeta::U8,
                        capacity.unwrap_or("undefined"),
                        self.native(element),
                        self.write(element, "v", &format!("{label}[]"), None),
                    )
                } else {
                    format!(
                        "DynWinRtArray.fromObjectValues({array_fn}({value}, {}, {}, {}).map(v => {}), {}).toValue()",
                        quote(label),
                        element.metadata == TypeMeta::U8,
                        capacity.unwrap_or("undefined"),
                        self.write(element, "v", &format!("{label}[]"), None),
                        self.native(element)
                    )
                }
            }
            ImplementationAbi::Struct(_) => format!(
                "((s) => {{ try {{ return s.toValue(); }} finally {{ s.release?.(); }} }})({})",
                self.write_struct_handle(typ, value, label)
            ),
            ImplementationAbi::HResult => format!(
                "DynWinRtValue.hresult({})",
                self.check_scalar(typ, value, label)
            ),
            ImplementationAbi::Scalar
            | ImplementationAbi::Enum
            | ImplementationAbi::Guid
            | ImplementationAbi::HString => {
                let value = self.check_scalar(typ, value, label);
                let constructor = match typ.metadata {
                    TypeMeta::Bool => "boolValue",
                    TypeMeta::I8 => "i8Value",
                    TypeMeta::U8 => "u8Value",
                    TypeMeta::I16 => "i16",
                    TypeMeta::U16 | TypeMeta::Char16 => "u16",
                    TypeMeta::I32 => "i32",
                    TypeMeta::U32 => "u32",
                    TypeMeta::I64 => "i64",
                    TypeMeta::U64 => "u64",
                    TypeMeta::F32 => "f32",
                    TypeMeta::F64 => "f64",
                    TypeMeta::String => "hstring",
                    TypeMeta::Guid => return format!("DynWinRtValue.guid(WinGuid.parse({value}))"),
                    TypeMeta::Enum { .. } => {
                        return format!(
                            "DynWinRtValue.enumValue({}, {})",
                            self.native(typ),
                            normalize_unsigned_flags(self.context, &value, &typ.metadata)
                        );
                    }
                    _ => unreachable!("validated scalar"),
                };
                format!("DynWinRtValue.{constructor}({value})")
            }
        }
    }

    fn write_struct_handle(&self, typ: &ImplementationType, value: &str, label: &str) -> String {
        let (
            ImplementationAbi::Struct(fields),
            TypeMeta::Struct {
                fields: metadata, ..
            },
        ) = (&typ.abi, &typ.metadata)
        else {
            unreachable!()
        };
        let field_fn = self.field_fn();
        let setters = metadata
            .iter()
            .zip(fields)
            .enumerate()
            .map(|(index, (field, field_typ))| {
                let field_name = to_camel_case(&field.name);
                let label = format!("{label}.{field_name}");
                let access = format!("{field_fn}(v, {}, {})", quote(&field_name), quote(&label));
                let setter = match &field_typ.abi {
                    ImplementationAbi::Reference => {
                        if self.hoisted && ireference_inner_type(&field_typ.metadata).is_some() {
                            format!(
                                "{{ const _src = {access}; const _f = {}; try {{ s.setObject({index}, _f); }} finally {{ if (_src !== null && _f !== _src && _f !== _src?._obj) _f.release?.(); }} }}",
                                self.write(field_typ, "_src", &label, None)
                            )
                        } else {
                            format!(
                                "s.setObject({index}, {})",
                                self.write(field_typ, &access, &label, None)
                            )
                        }
                    }
                    ImplementationAbi::Struct(_) => format!(
                        "{{ const _f = {}; try {{ s.setStruct({index}, _f); }} finally {{ _f.release?.(); }} }}",
                        self.write_struct_handle(field_typ, &access, &label)
                    ),
                    _ => super::structs::struct_field_setter(
                        self.context,
                        &field_typ.metadata,
                        index,
                        &self.check_scalar(field_typ, &access, &label),
                    ),
                };
                format!("{setter};")
            })
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "((v) => {{ const s = DynWinRtStruct.create({}); try {{ {setters} return s; }} catch (error) {{ s.release?.(); throw error; }} }})({value})",
            self.native(typ)
        )
    }

    fn signature(&self, method: &ImplementationMethod) -> String {
        let mut signature = "new DynWinRtMethodSig()".to_string();
        for parameter in &method.parameters {
            let add = match parameter.direction {
                ParamDirection::In => "addIn",
                ParamDirection::Out => "addOut",
                ParamDirection::OutFill => "addOutFill",
            };
            signature.push_str(&format!(".{add}({})", self.native(&parameter.typ)));
        }
        if let Some(typ) = &method.return_type {
            signature.push_str(&format!(".addOut({})", self.native(typ)));
        }
        signature
    }

    /// At a delegate call boundary the signature supplies the element/field
    /// types. JS carries borrowed handles in plain arrays rather than creating
    /// temporary owning native arrays or structs.
    fn delegate_write(
        &self,
        typ: &ImplementationType,
        value: &str,
        label: &str,
        capacity: Option<&str>,
    ) -> String {
        if let ImplementationAbi::Array(element) = &typ.abi
            && managed_array(typ)
        {
            return format!(
                "{}({value}, {}, false, {}).map(v => {})",
                self.array_fn(),
                quote(label),
                capacity.unwrap_or("undefined"),
                self.delegate_write(element, "v", label, None),
            );
        }
        if managed_struct(typ) {
            return self.delegate_struct_fields(typ, value, label);
        }
        self.write(typ, value, label, capacity)
    }

    fn delegate_struct_fields(&self, typ: &ImplementationType, value: &str, label: &str) -> String {
        let (
            ImplementationAbi::Struct(fields),
            TypeMeta::Struct {
                fields: metadata, ..
            },
        ) = (&typ.abi, &typ.metadata)
        else {
            unreachable!()
        };
        let field_fn = self.field_fn();
        let items = metadata
            .iter()
            .zip(fields)
            .map(|(field, field_typ)| {
                let field_name = to_camel_case(&field.name);
                let label = format!("{label}.{field_name}");
                let access = format!("{field_fn}(v, {}, {})", quote(&field_name), quote(&label));
                self.delegate_write(field_typ, &access, &label, None)
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("((v) => [{items}])({value})")
    }

    fn delegate_default_value(&self, typ: &ImplementationType) -> String {
        if let ImplementationAbi::Struct(fields) = &typ.abi
            && managed_struct(typ)
        {
            return format!(
                "[{}]",
                fields
                    .iter()
                    .map(|field| self.delegate_default_value(field))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        self.default_value(typ)
    }

    fn default_value(&self, typ: &ImplementationType) -> String {
        match &typ.abi {
            ImplementationAbi::Reference => "DynWinRtValue.nullValue()".into(),
            ImplementationAbi::Struct(_) => format!(
                "((s) => {{ try {{ return s.toValue(); }} finally {{ s.release?.(); }} }})(DynWinRtStruct.create({}))",
                self.native(typ)
            ),
            ImplementationAbi::Array(_) => unreachable!("nested arrays were rejected"),
            ImplementationAbi::Enum => format!("DynWinRtValue.enumValue({}, 0)", self.native(typ)),
            _ => self.write(
                typ,
                match typ.metadata {
                    TypeMeta::Bool => "false",
                    TypeMeta::I64 | TypeMeta::U64 => "0n",
                    TypeMeta::String => "''",
                    TypeMeta::Guid => "'00000000-0000-0000-0000-000000000000'",
                    _ => "0",
                },
                "delegate fill storage",
                None,
            ),
        }
    }

    fn delegate_fill_input(&self, typ: &ImplementationType, capacity: &str) -> String {
        let ImplementationAbi::Array(element) = &typ.abi else {
            unreachable!("validated FillArray")
        };
        let default = if managed_array(typ) {
            self.delegate_default_value(element)
        } else {
            self.default_value(element)
        };
        let check_fn = self.check_fn();
        let items = format!(
            "Array.from({{ length: {check_fn}({capacity}, Number.isInteger({capacity}) && {capacity} >= 0 && {capacity} <= 4294967295, 'delegate capacity') }}, () => {default})"
        );
        if managed_array(typ) {
            items
        } else {
            format!(
                "DynWinRtArray.fromObjectValues({items}, {}).toValue()",
                self.native(element)
            )
        }
    }

    fn base_fill_input(&self, typ: &ImplementationType, capacity: &str, label: &str) -> String {
        let ImplementationAbi::Array(element) = &typ.abi else {
            unreachable!("validated FillArray")
        };
        let check_fn = self.check_fn();
        if matches!(element.abi, ImplementationAbi::HResult) {
            return format!(
                "DynWinRtArray.fromHresultValues(Array.from({{ length: {check_fn}({capacity}, Number.isInteger({capacity}) && {capacity} >= 0 && {capacity} <= 4294967295, {}) }}, () => 0)).toValue()",
                quote(label)
            );
        }
        let default = self.default_value(element);
        format!(
            "DynWinRtArray.fromObjectValues(Array.from({{ length: {check_fn}({capacity}, Number.isInteger({capacity}) && {capacity} >= 0 && {capacity} <= 4294967295, {}) }}, () => {default}), {}).toValue()",
            quote(label),
            self.native(element)
        )
    }

    fn delegate_call_body(
        &self,
        method: &ImplementationMethod,
        invoke: impl FnOnce(&str) -> String,
    ) -> Result<String, String> {
        let inputs = method
            .parameters
            .iter()
            .filter_map(|p| {
                p.input_index.map(|i| {
                    let arg = format!("args[{i}]");
                    if p.direction == ParamDirection::OutFill {
                        self.delegate_fill_input(&p.typ, &arg)
                    } else {
                        self.delegate_write(&p.typ, &arg, "delegate argument", None)
                    }
                })
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut owned_slots = Vec::new();
        let mut array_slots = Vec::new();
        let outputs = method
            .parameters
            .iter()
            .filter(|p| p.output_index.is_some())
            .map(|p| &p.typ)
            .chain(method.return_type.iter())
            .enumerate()
            .map(|(i, typ)| {
                if managed_array(typ) {
                    array_slots.push(i);
                } else if typ.carries_references() {
                    owned_slots.push(i);
                }
                self.read_owned(typ, &format!("result[{i}]"), ReadSite::DelegateResult)
            })
            .collect::<Vec<_>>();
        let result = match outputs.as_slice() {
            [] => "undefined".into(),
            [out] => out.clone(),
            _ => format!(
                "{{ {} }}",
                self.output_names(method)?
                    .iter()
                    .zip(outputs)
                    .map(|(name, expr)| format!("{name}: {expr}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        let mut guards = String::new();
        if uses_array_handoff(method) {
            guards.push_str("\n        __requireDelegateArrays();");
        }
        if writes_struct_inputs(method) {
            guards.push_str("\n        __requireDelegateStructs();");
        }
        Ok(format!(
            "if (args.length !== {}) throw new TypeError('delegate argument count mismatch');{guards}\n        const result = {};\n        return {};",
            method.input_count,
            invoke(&inputs),
            self.project_values_call("result", &owned_slots, &array_slots, result)
        ))
    }

    fn callback_type(&self) -> Result<String, String> {
        let method = &self.plan.methods[0];
        if method.output_count == 0 {
            let parameters = method
                .parameters
                .iter()
                .enumerate()
                .map(|(index, parameter)| {
                    let typ = if has_managed_struct(&parameter.typ) {
                        self.annotation(&parameter.typ, false)
                    } else if self.is_delegate_type(&parameter.typ.metadata) {
                        "DynWinRtValue".into()
                    } else if matches!(
                        &parameter.typ.metadata,
                        TypeMeta::Array(inner) if self.is_delegate_type(inner)
                    ) {
                        "Array<DynWinRtValue | null>".into()
                    } else {
                        let ts = super::method::ts_notification_param_type(
                            self.context,
                            &parameter.typ.metadata,
                            self.known,
                        );
                        if self.delegate_type_names.contains(&ts) {
                            "DynWinRtValue".into()
                        } else {
                            ts
                        }
                    };
                    format!("{}: {typ}", input_name(&parameter.name, index, false))
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(format!("({parameters}) => void"));
        }
        Ok(format!(
            "({}) => {}",
            self.parameters(method, false)?,
            self.result_type(method, true)?
        ))
    }

    fn parameters(&self, method: &ImplementationMethod, writing: bool) -> Result<String, String> {
        let mut names = HashSet::new();
        let mut params = Vec::new();
        for parameter in &method.parameters {
            if let Some(index) = parameter.input_index {
                let fill = parameter.direction == ParamDirection::OutFill;
                let name = input_name(&parameter.name, index, fill);
                if !names.insert(name.clone()) {
                    return Err(format!(
                        "{} has colliding handler parameter names",
                        method.name
                    ));
                }
                params.push(format!(
                    "{name}: {}",
                    if fill {
                        "number".into()
                    } else {
                        self.annotation(&parameter.typ, writing)
                    }
                ));
            }
        }
        Ok(params.join(", "))
    }

    fn result_type(&self, method: &ImplementationMethod, writing: bool) -> Result<String, String> {
        let types = method
            .parameters
            .iter()
            .filter(|p| p.output_index.is_some())
            .map(|p| &p.typ)
            .chain(method.return_type.iter())
            .collect::<Vec<_>>();
        Ok(match types.as_slice() {
            [] => "void".into(),
            [typ] => self.annotation(typ, writing),
            _ => format!(
                "{{ {} }}",
                self.output_names(method)?
                    .iter()
                    .zip(types)
                    .map(|(name, typ)| { format!("{name}: {}", self.annotation(typ, writing)) })
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        })
    }
}

pub(super) fn project(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
) -> ImplementationProjection {
    let result = project_implementation(iface)
        .and_then(|plan| project_validated(context, iface, known, delegate_type_names, &plan));
    result.unwrap_or_else(|reason| ImplementationProjection {
        factory_body: format!(
            "    static implementation() {{ throw new TypeError({0}); }}\n    static implement() {{ throw new TypeError({0}); }}\n", quote(&reason)
        ),
        factory_declarations: format!(
            "    /** {} */\n    static implementation(handlers: never): never;\n    /** {} */\n    static implement(handlers: never, ...additional: never[]): never;\n",
            reason.replace("*/", "* /"), reason.replace("*/", "* /")
        ),
        ..Default::default()
    })
}

pub(crate) fn project_delegate(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
) -> ImplementationProjection {
    delegate_contract(iface)
        .and_then(|plan| project_validated(context, iface, known, delegate_type_names, &plan))
        .unwrap_or_else(|reason| {
            let create = context.implementation_helper_name(iface, "delegate-create", "Create");
            let wrap = context.implementation_helper_name(iface, "delegate-wrap", "FromValue");
            let callable = context.implementation_helper_name(iface, "delegate-callable", "Callable");
            ImplementationProjection {
                factory_body: format!(
                    "export function {create}() {{ throw new TypeError({0}); }}\nexport function {wrap}() {{ throw new TypeError({0}); }}\n",
                    quote(&reason),
                ),
                factory_declarations: format!(
                    "export type {callable} = never;\nexport declare function {create}(callback: never): never;\nexport declare function {wrap}(value: never): never;\n",
                ),
                exports: vec![create, wrap, callable],
                ..Default::default()
            }
        })
}

pub(crate) fn delegate_callback_type(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
) -> Result<String, String> {
    let plan = delegate_contract(iface)?;
    let projector = Projector {
        context,
        known,
        delegate_type_names,
        plan: &plan,
        interface: iface,
        hoisted: false,
    };
    for delegate in &plan.delegates {
        projector.parameters(&delegate.invoke, true)?;
        projector.result_type(&delegate.invoke, false)?;
        projector.output_names(&delegate.invoke)?;
    }
    let method = &plan.methods[0];
    projector.parameters(method, true)?;
    projector.result_type(method, false)?;
    projector.output_names(method)?;
    projector.callback_type()
}

fn project_delegate_root(
    projector: &Projector<'_>,
    mut support: String,
    mut declarations: String,
) -> Result<ImplementationProjection, String> {
    let method = &projector.plan.methods[0];
    support.push_str(r#"
function __implementationCallable(callback, label) {
    if (typeof callback !== 'function') throw new TypeError(`${label}: expected a callback`);
    const tag = Object.prototype.toString.call(callback);
    if (tag === '[object AsyncFunction]' || tag === '[object AsyncGeneratorFunction]' || tag === '[object GeneratorFunction]') {
        throw new TypeError(`${label}: async/generator handlers are not supported`);
    }
    return callback;
}
"#);
    let iface = projector.interface;
    let name = &iface.name;
    let create = projector
        .context
        .implementation_helper_name(iface, "delegate-create", "Create");
    let wrap = projector
        .context
        .implementation_helper_name(iface, "delegate-wrap", "FromValue");
    let callable =
        projector
            .context
            .implementation_helper_name(iface, "delegate-callable", "Callable");
    let label = quote(&projector.plan.name);
    let signature = format!("_{name}_signature");
    support.push_str(&format!(
        "\nconst {signature} = {};\n",
        projector.signature(method)
    ));
    declarations.push_str(&format!(
        "export type {callable} = (({}) => {}) & {{ readonly _obj: DynWinRtValue; readonly __dynwinrt_delegate: {label} }};\n",
        projector.parameters(method, true)?,
        projector.result_type(method, false)?,
    ));

    let mut owned_inputs = Vec::new();
    let mut array_inputs = Vec::new();
    let inputs = method
        .parameters
        .iter()
        .filter_map(|parameter| {
            parameter.input_index.map(|index| {
                let value = format!("args[{index}]");
                if parameter.direction == ParamDirection::OutFill {
                    format!("{value}.toNumber()")
                } else if method.output_count == 0 {
                    if let ImplementationAbi::Array(element) = &parameter.typ.abi
                        && managed_array(&parameter.typ)
                    {
                        array_inputs.push(index);
                        let read = if projector.is_delegate_type(&element.metadata) {
                            "v.isNull() ? null : v".into()
                        } else if ireference_inner_type(&element.metadata).is_some()
                            || matches!(element.abi, ImplementationAbi::Struct(_))
                        {
                            projector.read_unowned(
                                element,
                                "v",
                                ReadSite::OwnedDelegateArgument,
                                true,
                            )
                        } else {
                            convert_return(
                                projector.context,
                                "v",
                                Some(&element.metadata),
                                false,
                                projector.known,
                                &NO_DEFERRED,
                            )
                        };
                        projector.map_owned_elements(&value, element, &read)
                    } else if parameter.typ.carries_references() {
                        owned_inputs.push(index);
                        if ireference_inner_type(&parameter.typ.metadata).is_some()
                            || managed_struct(&parameter.typ)
                        {
                            projector.read_owned(
                                &parameter.typ,
                                &value,
                                ReadSite::OwnedDelegateArgument,
                            )
                        } else if projector.is_delegate_type(&parameter.typ.metadata)
                            || parameter.typ.metadata.is_async()
                        {
                            format!("own({value}, v => v, true)")
                        } else {
                            format!(
                                "own({value}, v => {}, true)",
                                convert_return(
                                    projector.context,
                                    "v",
                                    Some(&parameter.typ.metadata),
                                    false,
                                    projector.known,
                                    &NO_DEFERRED,
                                )
                            )
                        }
                    } else {
                        convert_return(
                            projector.context,
                            &value,
                            Some(&parameter.typ.metadata),
                            false,
                            projector.known,
                            &NO_DEFERRED,
                        )
                    }
                } else {
                    if managed_array(&parameter.typ) {
                        array_inputs.push(index);
                    } else if parameter.typ.carries_references() {
                        owned_inputs.push(index);
                    }
                    projector.read_owned(&parameter.typ, &value, ReadSite::OwnedDelegateArgument)
                }
            })
        })
        .collect::<Vec<_>>()
        .join(", ");
    let callback_call = if !owned_inputs.is_empty() || !array_inputs.is_empty() {
        let projected = project_values("args", &owned_inputs, &array_inputs, format!("[{inputs}]"));
        let without_scope = super::signature::ref_marker("withoutProjectedLifetimeScope");
        format!("callback(...{without_scope}(() => {projected}))")
    } else {
        format!("callback({inputs})")
    };
    let names = projector.output_names(method)?;
    let outputs = method
        .parameters
        .iter()
        .filter(|parameter| parameter.output_index.is_some())
        .map(|parameter| {
            (
                &parameter.typ,
                (parameter.direction == ParamDirection::OutFill)
                    .then_some(parameter.input_index)
                    .flatten(),
            )
        })
        .chain(method.return_type.iter().map(|typ| (typ, None)))
        .enumerate()
        .map(|(index, (typ, fill))| {
            let value = if method.output_count == 1 {
                "result".into()
            } else {
                format!(
                    "__implementationField(result, {}, {label})",
                    quote(&names[index])
                )
            };
            let capacity = fill.map(|input| format!("args[{input}].toNumber()"));
            projector.delegate_write(typ, &value, &projector.plan.name, capacity.as_deref())
        })
        .collect::<Vec<_>>();
    let create_body = if method.output_count == 0 {
        format!(
            "DynWinRtDelegate.create(IID_{name}, {name}_PARAM_TYPES, (...args) => {callback_call})"
        )
    } else {
        format!(
            "DynWinRtDelegate.createWithSignature(IID_{name}, {signature}, (...args) => {{\n        const result = __implementationSync({callback_call}, {label});\n        return [{}];\n    }})",
            outputs.join(", "),
        )
    };
    let mut check = format!("    __implementationCallable(callback, {label});\n");
    let runtime = delegate_runtime(
        iface
            .methods
            .iter()
            .find(|m| m.name == "Invoke")
            .expect("validated delegate"),
    );
    if let Some(guard) = delegate_runtime_guard(runtime, &label) {
        check.push_str(&format!("    {guard}\n"));
    }
    if uses_array_handoff(method) {
        check.push_str("    __requireDelegateArrays();\n");
    }
    if method.output_count > 0 && writes_struct_outputs(method) {
        check.push_str("    __requireDelegateStructs();\n");
    }
    let mut factory_body = format!(
        "\nexport function {create}(callback) {{\n    if (callback instanceof DynWinRtDelegate) {{\n        const value = callback.toValue();\n        try {{ return value.cast(IID_{name}); }} finally {{ value.release(); }}\n    }}\n    const raw = callback instanceof DynWinRtValue ? callback : callback?._obj;\n    if (raw instanceof DynWinRtValue) return raw.isNull() ? DynWinRtValue.nullValue() : raw.cast(IID_{name});\n{check}    const owner = {create_body};\n    try {{ return owner.toValue(); }} finally {{ owner.release(); }}\n}}\n"
    );
    let body = projector.delegate_call_body(method, |inputs| {
        format!("method.invoke(native, [{inputs}])")
    })?;
    let cast_borrowed = super::signature::ref_marker("castProjectedValueBorrowed");
    factory_body.push_str(&format!(
        "\nlet __delegateMethod;\nexport function {wrap}(value) {{\n    if (value.isNull()) return null;\n    const method = (__delegateMethod ??= DynWinRtDelegateMethod.create(IID_{name}, {signature}));\n    const native = {cast_borrowed}(value, IID_{name}, {label});\n    const callback = (...args) => {{\n        {body}\n    }};\n    Object.defineProperty(callback, '_obj', {{ value: native }});\n    return callback;\n}}\n",
    ));
    let callback_type = projector.callback_type()?;
    let factory_declarations = format!(
        "export declare function {create}(callback: ({callback_type}) | Omit<{callable}, never> | DynWinRtDelegate | DynWinRtValue): DynWinRtValue;\nexport declare function {wrap}(value: DynWinRtValue): {callable} | null;\n",
    );
    let exports =
        crate::codegen::winrt::shared::implementation_symbols::interface_helpers(iface, false)
            .into_iter()
            .map(|helper| {
                projector
                    .context
                    .implementation_helper_name(iface, &helper.key, &helper.suffix)
            })
            .collect();
    Ok(ImplementationProjection {
        support_code: support,
        declarations,
        factory_body,
        factory_declarations,
        supported: true,
        exports,
    })
}

pub(super) fn delegate_runtime_guard(runtime: DelegateRuntime, label: &str) -> Option<String> {
    let arch = match runtime {
        DelegateRuntime::Legacy => return None,
        DelegateRuntime::CurrentOnX86 => "process.arch === 'ia32' && ",
        DelegateRuntime::Current => "",
    };
    Some(format!(
        "if ({arch}typeof DynWinRtDelegate.createWithSignature !== 'function') throw new TypeError({label} + ': this delegate requires DynWinRtDelegate.createWithSignature; install a matching dynwinrt runtime');"
    ))
}

fn project_validated(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    plan: &WinRtImplementationPlan,
) -> Result<ImplementationProjection, String> {
    let projector = Projector {
        context,
        known,
        delegate_type_names,
        plan,
        interface: iface,
        hoisted: false,
    };
    let mut support = String::new();
    let mut declarations = String::new();
    for (index, delegate) in plan.delegates.iter().enumerate() {
        let method = &delegate.invoke;
        declarations.push_str(&format!(
            "export type {} = (({}) => {}) & {{ readonly _obj: DynWinRtValue }};\n",
            projector.delegate_name(index),
            projector.parameters(method, true)?,
            projector.result_type(method, false)?
        ));
        let body = projector.delegate_call_body(method, |inputs| {
            format!(
                "value.invokeDelegate({}, {}, [{inputs}])",
                projector.iid(&delegate.typ),
                projector.signature(method)
            )
        })?;
        support.push_str(&format!(
            "\nfunction {name}(value, trackResult) {{\n    if (value.isNull()) return null;\n    trackResult?.(value, {label});\n    const callback = (...args) => {{\n        {body}\n    }};\n    Object.defineProperty(callback, '_obj', {{ value }});\n    return callback;\n}}\n",
            name = projector.delegate_name(index), label = quote(&projector.delegate_name(index))
        ));
    }
    if iface.is_delegate() {
        let mut projection = project_delegate_root(&projector, support, declarations)?;
        let mut helpers = String::new();
        if projection.support_code.contains("__requireDelegateArrays(")
            || projection.factory_body.contains("__requireDelegateArrays(")
        {
            helpers.push_str(REQUIRE_ARRAYS);
        }
        if projection
            .support_code
            .contains("__requireDelegateStructs(")
            || projection
                .factory_body
                .contains("__requireDelegateStructs(")
        {
            helpers.push_str(REQUIRE_STRUCTS);
        }
        if projection.support_code.contains("__projectDelegateValues(")
            || projection.factory_body.contains("__projectDelegateValues(")
        {
            helpers.push_str(OWNED_HANDOFF);
        }
        for &(name, definition) in VALUE_HELPERS {
            if projection.factory_body.contains(name) || projection.support_code.contains(name) {
                helpers.push_str(definition);
            }
        }
        helpers.push('\n');
        projection.support_code.insert_str(0, &helpers);
        return Ok(projection);
    }
    let mut helpers = String::new();
    if support.contains("__requireDelegateArrays(") {
        helpers.push_str(REQUIRE_ARRAYS);
    }
    if support.contains("__requireDelegateStructs(") {
        helpers.push_str(REQUIRE_STRUCTS);
    }
    if support.contains("__projectDelegateValues(") {
        helpers.push_str(OWNED_HANDOFF);
    }
    for &(_, definition) in VALUE_HELPERS {
        helpers.push_str(definition);
    }
    helpers.push_str(HANDLER_HELPER);
    support.insert_str(0, &helpers);
    let handler_type = context.implementation_helper_name(iface, "handlers", "Handlers");
    declarations.push_str(&format!(
        "\n/** Synchronous owner-thread handlers. Out parameters precede the logical result; FillArray inputs are capacities. */\nexport interface {handler_type} {{\n"
    ));
    let mut handlers = HashSet::new();
    let mut bindings = Vec::new();
    let mut dispatch = String::new();
    let mut descriptors = Vec::new();
    for method in &plan.methods {
        let handler = handler_name(method);
        if !handlers.insert(handler.clone()) {
            return Err(format!(
                "{} cannot be implemented: handler name collision for {handler}",
                plan.name
            ));
        }
        declarations.push_str(&format!(
            "    {handler}({}): {};\n",
            projector.parameters(method, false)?,
            projector.result_type(method, true)?
        ));
        let slot = method.vtable_index;
        bindings.push(format!(
            "        const h{slot} = __implementationHandler(handlers, {}, {});",
            quote(&handler),
            quote(&plan.name)
        ));
        descriptors.push(format!(
            "{{ name: {}, vtableIndex: {slot}, signature: {} }}",
            quote(&method.name),
            projector.signature(method)
        ));
        let args = method
            .parameters
            .iter()
            .filter_map(|parameter| {
                parameter.input_index.map(|index| {
                    if parameter.direction == ParamDirection::OutFill {
                        format!("args[{index}].toNumber()")
                    } else {
                        projector.read(
                            &parameter.typ,
                            &format!("args[{index}]"),
                            ReadSite::CallbackArgument,
                        )
                    }
                })
            })
            .collect::<Vec<_>>()
            .join(", ");
        let label = format!("{}.{}", plan.name, handler);
        dispatch.push_str(&format!(
            "                case {slot}: {{\n                    if (args.length !== {}) throw new TypeError('implementation argument count mismatch');\n                    const result = __implementationSync(h{slot}({args}), {});\n", method.input_count, quote(&label)
        ));
        let names = projector.output_names(method)?;
        let mut outputs = Vec::new();
        for (index, (typ, fill)) in method
            .parameters
            .iter()
            .filter(|p| p.output_index.is_some())
            .map(|p| {
                (
                    &p.typ,
                    if p.direction == ParamDirection::OutFill {
                        p.input_index
                    } else {
                        None
                    },
                )
            })
            .chain(method.return_type.iter().map(|typ| (typ, None)))
            .enumerate()
        {
            let value = if method.output_count == 1 {
                "result".into()
            } else {
                format!(
                    "__implementationField(result, {}, {})",
                    quote(&names[index]),
                    quote(&label)
                )
            };
            let capacity = fill.map(|index| format!("args[{index}].toNumber()"));
            outputs.push(projector.write(
                typ,
                &value,
                &format!("{label}.{}", names[index]),
                capacity.as_deref(),
            ));
        }
        dispatch.push_str(&format!(
            "                    return [{}];\n                }}\n",
            outputs.join(", ")
        ));
    }
    declarations.push_str("}\n");
    support.push_str(&format!(
        "\nlet __implementationPlan;\nfunction __getImplementationPlan() {{\n    return (__implementationPlan ??= DynWinRtInterfacePlan.create({}, DynWinRtType.interface(WinGuid.parse({})), [\n        {}\n    ], [{}]));\n}}\n",
        quote(&plan.name), quote(&plan.iid), descriptors.join(",\n        "),
        plan.required_interfaces.iter().map(|typ| projector.iid(typ)).collect::<Vec<_>>().join(", ")
    ));
    let requirements = if plan.required_interfaces.is_empty() {
        String::new()
    } else {
        format!(
            " Required QI views must be supplied as additional descriptors: {}.",
            plan.required_interfaces
                .iter()
                .map(|typ| typ
                    .metadata
                    .type_identity()
                    .definition_name()
                    .unwrap_or("interface")
                    .to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    if !plan.delegates.is_empty() {
        bindings.push("        if (typeof DynWinRtValue.prototype.invokeDelegate !== 'function') throw new TypeError('this interface requires WinRT delegate invocation support in the runtime');".into());
    }
    let without_scope = super::signature::ref_marker("withoutProjectedLifetimeScope");
    let mut factory_body = format!(
        "    static implementation(handlers) {{\n{}\n        const plan = __getImplementationPlan();\n        return Object.freeze({{ plan, dispatch(vtableIndex, args) {{\n            if (!Array.isArray(args)) throw new TypeError('implementation arguments must be an array');\n            switch (vtableIndex) {{\n{dispatch}                default: throw new RangeError('unknown implementation vtable slot');\n            }}\n        }} }});\n    }}\n\n    static implement(handlers, ...additional) {{\n        return DynWinRtImplementationHandle.create({{ implementation: h => this.implementation(h), fromImplementation: owner => {without_scope}(() => this.fromImplementation(owner)) }}, handlers, additional, view => view._obj.release());\n    }}\n",
        bindings.join("\n")
    );
    factory_body.push_str(
        "\n    static fromImplementation(owner) {\n        if (!(owner instanceof DynWinRtImplementation) && !(owner instanceof DynWinRtImplementationHandle)) throw new TypeError('fromImplementation requires a DynWinRtImplementation controller or handle');\n        const value = owner.toValue();\n        try {\n            return this.from(value);\n        } finally {\n            value.release();\n        }\n    }\n",
    );
    let factory_declarations = format!(
        "    /** Validate synchronous handlers and create an independent interface descriptor.{requirements} */\n    static implementation(handlers: {handler_type}): DynWinRtImplementationDescriptor;\n    /** Create an instance with a stable typed value and explicit lifetime management.{requirements} */\n    static implement<const T extends readonly DynWinRtImplementationType[]>(handlers: {handler_type}, options: DynWinRtImplementationOptions<T>): DynWinRtImplementationHandle<{name}>;\n    static implement(handlers: {handler_type}, ...additional: DynWinRtImplementationDescriptor[]): DynWinRtImplementationHandle<{name}>;\n    /** Query an independent view, without consuming the handle's primary value. */\n    static fromImplementation(owner: DynWinRtImplementation | DynWinRtImplementationHandle<unknown>): {name};\n",
        name = iface.name
    );
    let exports = std::iter::once(handler_type)
        .chain((0..plan.delegates.len()).map(|index| projector.delegate_name(index)))
        .collect();
    Ok(ImplementationProjection {
        support_code: support,
        declarations,
        factory_body,
        factory_declarations,
        supported: true,
        exports,
    })
}

pub(crate) struct ComposableOverrideProjection {
    pub(crate) base_slot_table: String,
    pub(crate) support_code: String,
    pub(crate) declarations: String,
    pub(crate) spec_expr: String,
    pub(crate) methods: Vec<super::ir::ProjectedOverridableMethod>,
    pub(crate) uses_structs: bool,
    pub(crate) uses_arrays: bool,
}

fn type_uses_struct(typ: &ImplementationType) -> bool {
    match &typ.abi {
        ImplementationAbi::Struct(_) => true,
        ImplementationAbi::Array(inner) => type_uses_struct(inner),
        _ => false,
    }
}

fn type_uses_array(typ: &ImplementationType) -> bool {
    matches!(&typ.abi, ImplementationAbi::Array(_))
}

/// Project one `[Overridable]` interface of a composable runtime class into:
/// - a lazy private-slot `bindSlot()` table for `super` base calls,
/// - embedded delegate support code & `.d.ts` declarations (when needed),
/// - a compact runtime override spec entry consumed by `composeWinRtSubclass`,
/// - typed `protected` base methods invoking `this._obj.castBase(IID_...)`.
pub(crate) fn project_overridable_interface(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    iid_var: &str,
    ambiguous_names: &HashSet<String>,
    existing_member_names: &HashSet<String>,
) -> Result<ComposableOverrideProjection, String> {
    let plan = shared_overridable_interface(iface)?;
    let projector = Projector {
        context,
        known,
        delegate_type_names,
        plan: &plan,
        interface: iface,
        hoisted: true,
    };

    let mut uses_structs = false;
    let mut uses_arrays = false;
    for method in plan
        .methods
        .iter()
        .chain(plan.delegates.iter().map(|d| &d.invoke))
    {
        for typ in method
            .parameters
            .iter()
            .map(|p| &p.typ)
            .chain(method.return_type.iter())
        {
            uses_structs |= type_uses_struct(typ);
            uses_arrays |= type_uses_array(typ);
        }
    }

    let mut support = String::new();
    let mut declarations = String::new();
    for (index, delegate) in plan.delegates.iter().enumerate() {
        let method = &delegate.invoke;
        declarations.push_str(&format!(
            "export type {} = (({}) => {}) & {{ readonly _obj: DynWinRtValue }};\n",
            projector.delegate_name(index),
            projector.parameters(method, true)?,
            projector.result_type(method, false)?,
        ));
        let body = projector.delegate_call_body(method, |inputs| {
            format!(
                "value.invokeDelegate({}, {}, [{inputs}])",
                projector.iid(&delegate.typ),
                projector.signature(method),
            )
        })?;
        support.push_str(&format!(
            "function {name}(value, trackResult) {{\n    if (value.isNull()) return null;\n    trackResult?.(value, {label});\n    const callback = (...args) => {{\n        {body}\n    }};\n    Object.defineProperty(callback, '_obj', {{ value }});\n    return callback;\n}}\n",
            name = projector.delegate_name(index),
            label = quote(&projector.delegate_name(index)),
        ));
    }
    let mut helper_prefix = String::new();
    if support.contains("__requireDelegateArrays(") {
        helper_prefix.push_str(REQUIRE_ARRAYS);
    }
    if support.contains("__requireDelegateStructs(") {
        helper_prefix.push_str(REQUIRE_STRUCTS);
    }
    if !helper_prefix.is_empty() {
        helper_prefix.push('\n');
        support.insert_str(0, &helper_prefix);
    }

    let base_getter = format!("__getBase_{}", iface.name);
    let base_cache = format!("__base_{}", iface.name);
    let with_base_cast = super::signature::ref_marker("withBaseCast");
    let without_scope = super::signature::ref_marker("withoutProjectedLifetimeScope");
    let sync_fn = projector.sync_fn();
    let field_fn = projector.field_fn();

    let mut seen_names = HashSet::new();
    let mut method_specs = Vec::with_capacity(plan.methods.len());
    let mut methods = Vec::with_capacity(plan.methods.len());
    let mut base_slots = Vec::with_capacity(plan.methods.len());

    for method in &plan.methods {
        let method_name = handler_name(method);
        if !seen_names.insert(method_name.clone()) {
            return Err(format!(
                "{} cannot be overridden: colliding method name {method_name}",
                plan.name
            ));
        }

        let slot = method.vtable_index;
        let label = format!("{}.{}", plan.name, method_name);
        let names = projector.output_names(method)?;
        let sig_expr = projector.signature(method);
        if ambiguous_names.contains(&method_name) {
            // Retain the complete contiguous vtable signature so DynamicOuter can
            // forward un-overridden calls cleanly to inner, while refusing ambiguous
            // override binding and omitting any conflicting `super` base method.
            method_specs.push(format!(
                "{{ slot: {slot}, abiName: {}, name: {}, conflict: 'ambiguous', arity: {}, sig: () => {sig_expr} }}",
                quote(&method.name),
                quote(&method_name),
                method.input_count,
            ));
            continue;
        }
        if existing_member_names.contains(&method_name) {
            // Retain the contiguous vtable signature for inner forwarding while
            // distinguishing class-member name collisions from cross-IID ambiguity.
            method_specs.push(format!(
                "{{ slot: {slot}, abiName: {}, name: {}, conflict: 'member', arity: {}, sig: () => {sig_expr} }}",
                quote(&method.name),
                quote(&method_name),
                method.input_count,
            ));
            continue;
        }
        base_slots.push(format!("    {slot}: {sig_expr}.bindSlot({slot}),"));

        // --- Reverse dispatch (native -> JS override) ---
        let mut owned_inputs = Vec::new();
        let mut array_inputs = Vec::new();
        let reverse_inputs = method
            .parameters
            .iter()
            .filter_map(|parameter| {
                parameter.input_index.map(|index| {
                    let raw = format!("args[{index}]");
                    if parameter.direction == ParamDirection::OutFill {
                        format!("{raw}.toNumber()")
                    } else {
                        if managed_array(&parameter.typ) {
                            array_inputs.push(index);
                        } else if parameter.typ.carries_references() {
                            owned_inputs.push(index);
                        }
                        projector.read_owned(&parameter.typ, &raw, ReadSite::CallbackArgument)
                    }
                })
            })
            .collect::<Vec<_>>()
            .join(", ");
        let target_call = if !owned_inputs.is_empty() || !array_inputs.is_empty() {
            let projected = projector.project_values_call(
                "args",
                &owned_inputs,
                &array_inputs,
                format!("[{reverse_inputs}]"),
            );
            format!("target.{method_name}(...{without_scope}(() => {projected}))")
        } else {
            format!("target.{method_name}({reverse_inputs})")
        };

        let mut reverse_outputs = Vec::new();
        for (index, (typ, fill)) in method
            .parameters
            .iter()
            .filter(|p| p.output_index.is_some())
            .map(|p| {
                (
                    &p.typ,
                    if p.direction == ParamDirection::OutFill {
                        p.input_index
                    } else {
                        None
                    },
                )
            })
            .chain(method.return_type.iter().map(|typ| (typ, None)))
            .enumerate()
        {
            let value = if method.output_count == 1 {
                "result".into()
            } else {
                format!(
                    "{field_fn}(result, {}, {})",
                    quote(&names[index]),
                    quote(&label)
                )
            };
            let capacity = fill.map(|index| format!("args[{index}].toNumber()"));
            reverse_outputs.push(projector.write(
                typ,
                &value,
                &format!("{label}.{}", names[index]),
                capacity.as_deref(),
            ));
        }
        let invoke_body = if reverse_outputs.is_empty() {
            format!("{sync_fn}({target_call}, {}); return [];", quote(&label))
        } else {
            format!(
                "const result = {sync_fn}({target_call}, {}); return [{}];",
                quote(&label),
                reverse_outputs.join(", ")
            )
        };
        method_specs.push(format!(
            "{{ slot: {slot}, abiName: {}, name: {}, arity: {}, sig: () => {sig_expr}, invoke: (target, args) => {{ {invoke_body} }} }}",
            quote(&method.name),
            quote(&method_name),
            method.input_count,
        ));

        // --- Outbound base method (JS super.method(...) -> inner via castBase) ---
        let mut param_names_set = HashSet::new();
        let mut js_params = Vec::new();
        let mut arg_decls = Vec::new();
        let mut arg_vars = Vec::new();
        let mut has_owned_arg = false;
        for parameter in &method.parameters {
            if let Some(index) = parameter.input_index {
                let fill = parameter.direction == ParamDirection::OutFill;
                let pname = input_name(&parameter.name, index, fill);
                if !param_names_set.insert(pname.clone()) {
                    return Err(format!(
                        "{} has colliding parameter names in {}",
                        plan.name, method.name
                    ));
                }
                js_params.push(pname.clone());
                let arg_var = format!("_a{index}");
                let arg_label = format!("{label}.{pname}");
                let arg_expr = if fill {
                    projector.base_fill_input(&parameter.typ, &pname, &arg_label)
                } else {
                    projector.write(&parameter.typ, &pname, &arg_label, None)
                };
                let may_allocate_owned =
                    fill || matches!(
                        parameter.typ.abi,
                        ImplementationAbi::Array(_)
                            | ImplementationAbi::Struct(_)
                            | ImplementationAbi::HString
                    ) || ireference_inner_type(&parameter.typ.metadata).is_some();
                if may_allocate_owned {
                    has_owned_arg = true;
                    arg_decls.push(format!("const {arg_var} = _own({arg_expr}, {pname});"));
                } else {
                    arg_decls.push(format!("const {arg_var} = {arg_expr};"));
                }
                arg_vars.push(arg_var);
            }
        }

        let mut owned_outputs = Vec::new();
        let mut array_outputs = Vec::new();
        let output_reads = method
            .parameters
            .iter()
            .filter(|p| p.output_index.is_some())
            .map(|p| &p.typ)
            .chain(method.return_type.iter())
            .enumerate()
            .map(|(index, typ)| {
                if managed_array(typ) {
                    array_outputs.push(index);
                } else if typ.carries_references() {
                    owned_outputs.push(index);
                }
                projector.read_owned(typ, &format!("_res[{index}]"), ReadSite::DelegateResult)
            })
            .collect::<Vec<_>>();
        let invoke_line = format!(
            "{base_getter}()[{slot}].invokeAll(__base, [{}])",
            arg_vars.join(", ")
        );
        let core_call = match output_reads.as_slice() {
            [] => format!("{invoke_line};"),
            [single] => {
                let result_expr = projector.project_values_call(
                    "_res",
                    &owned_outputs,
                    &array_outputs,
                    single.clone(),
                );
                format!("const _res = {invoke_line}; return {result_expr};")
            }
            _ => {
                let fields = names
                    .iter()
                    .zip(&output_reads)
                    .map(|(name, expr)| format!("{name}: {expr}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let result_expr = projector.project_values_call(
                    "_res",
                    &owned_outputs,
                    &array_outputs,
                    format!("{{ {fields} }}"),
                );
                format!("const _res = {invoke_line}; return {result_expr};")
            }
        };
        let inner_body = if arg_decls.is_empty() {
            core_call
        } else if !has_owned_arg {
            format!("{} {core_call}", arg_decls.join(" "))
        } else {
            format!(
                "const _owned = []; const _own = (v, src) => {{ if (v !== src && v !== src?._obj) _owned.push(v); return v; }}; try {{ {} {core_call} }} finally {{ for (let _i = _owned.length - 1; _i >= 0; _i--) {{ try {{ _owned[_i].release?.(); }} catch {{}} }} }}",
                arg_decls.join(" "),
            )
        };
        let js_body = format!(
            "    {method_name}({}) {{\n        {} {with_base_cast}(this._obj, {iid_var}, __base => {{ {inner_body} }});\n    }}\n",
            js_params.join(", "),
            if method.output_count == 0 {
                ""
            } else {
                "return"
            },
        );
        let dts_signature = format!(
            "    protected {method_name}({}): {};\n",
            projector.parameters(method, false)?,
            projector.result_type(method, false)?,
        );
        methods.push(super::ir::ProjectedOverridableMethod {
            interface_iid: plan.iid.clone(),
            vtable_index: slot,
            name: method_name,
            js_body,
            dts_signature,
        });
    }

    let base_slot_table = if base_slots.is_empty() {
        String::new()
    } else {
        format!(
            "let {base_cache};\nconst {base_getter} = () => ({base_cache} ??= {{\n{}\n}});\n",
            base_slots.join("\n")
        )
    };
    let check_field = if plan.delegates.is_empty() {
        String::new()
    } else {
        " check: () => { if (typeof DynWinRtValue.prototype.invokeDelegate !== 'function') throw new TypeError('this overridable interface requires WinRT delegate invocation support in the runtime'); },".into()
    };
    let spec_expr = format!(
        "{{ name: {}, iid: {iid_var}, planBox: [null],{check_field} methods: [\n        {},\n    ] }}",
        quote(&plan.name),
        method_specs.join(",\n        "),
    );

    Ok(ComposableOverrideProjection {
        base_slot_table,
        support_code: support,
        declarations,
        spec_expr,
        methods,
        uses_structs,
        uses_arrays,
    })
}
