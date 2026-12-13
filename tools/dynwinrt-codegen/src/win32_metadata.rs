// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Raw metadata facts for flat Win32 `[DllImport]` exports.
//!
//! This module preserves native facts only. Language projection and ABI
//! support decisions belong to `codegen::win32`.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Deref,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use windows_metadata::{AsRow, HasAttributes, reader};

use crate::win32_contracts::{
    self, Encoding, FunctionSelector, RecipeType, RecordKind, Registry, StatusMeaning, TypeEntry,
    TypeMeaning, TypeSelector,
};

struct MetadataContext {
    index: reader::Index,
    hashes: Vec<String>,
    nested: HashMap<(usize, usize), Vec<usize>>,
    type_hashes: RefCell<HashMap<(String, String), String>>,
}

/// Parses `(typedef_row_count, nested_class_row_count)` from a PE/ECMA-335
/// metadata `#~` (or `#-`) table header.
///
/// `windows-metadata 0.59.0`'s `reader::Index::new` reads `NestedClass` rows
/// from `TypeDef::TABLE` instead of `NestedClass::TABLE` and omits the 1-based
/// RID to 0-based row-index conversion, causing `Index::nested()` to return
/// empty or wrong rows. Reading the exact `NestedClass` row count lets us
/// iterate `NestedClass::TABLE` directly via `reader::NestedClass`.
fn parse_pe_metadata_table_counts(bytes: &[u8]) -> Option<(usize, usize)> {
    let u16_at = |offset: usize| -> Option<u16> {
        let slice = bytes.get(offset..offset.checked_add(2)?)?;
        Some(u16::from_le_bytes([slice[0], slice[1]]))
    };
    let u32_at = |offset: usize| -> Option<u32> {
        let slice = bytes.get(offset..offset.checked_add(4)?)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };
    let u64_at = |offset: usize| -> Option<u64> {
        let slice = bytes.get(offset..offset.checked_add(8)?)?;
        Some(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    };

    // DOS header ("MZ") and PE signature ("PE\0\0").
    if u16_at(0)? != 0x5A4D {
        return None;
    }
    let pe_offset = usize::try_from(u32_at(0x3C)?).ok()?;
    if u32_at(pe_offset)? != 0x0000_4550 {
        return None;
    }

    // COFF File Header.
    let coff_offset = pe_offset.checked_add(4)?;
    let num_sections = usize::from(u16_at(coff_offset.checked_add(2)?)?);
    let optional_header_size = usize::from(u16_at(coff_offset.checked_add(16)?)?);
    let optional_offset = coff_offset.checked_add(20)?;

    // Optional Header: DataDirectory[14] is IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR.
    let (rva_count_offset, data_dir_offset) = match u16_at(optional_offset)? {
        0x010B => (
            optional_offset.checked_add(92)?,
            optional_offset.checked_add(96)?,
        ),
        0x020B => (
            optional_offset.checked_add(108)?,
            optional_offset.checked_add(112)?,
        ),
        _ => return None,
    };
    if u32_at(rva_count_offset)? <= 14 {
        return None;
    }
    let com_rva = u32_at(data_dir_offset.checked_add(14 * 8)?)?;
    if com_rva == 0 {
        return None;
    }

    let sections_offset = optional_offset.checked_add(optional_header_size)?;
    let mut sections = Vec::with_capacity(num_sections);
    for index in 0..num_sections {
        let section = sections_offset.checked_add(index.checked_mul(40)?)?;
        let virtual_size = u32_at(section.checked_add(8)?)?;
        let virtual_address = u32_at(section.checked_add(12)?)?;
        let raw_size = u32_at(section.checked_add(16)?)?;
        let raw_ptr = u32_at(section.checked_add(20)?)?;
        sections.push((virtual_address, virtual_size.max(raw_size), raw_ptr));
    }
    let rva_to_offset = |rva: u32| -> Option<usize> {
        for &(va, size, raw_ptr) in &sections {
            let end = va.checked_add(size)?;
            if rva >= va && rva < end {
                let offset = raw_ptr.checked_add(rva - va)?;
                return usize::try_from(offset).ok();
            }
        }
        None
    };

    // IMAGE_COR20_HEADER (cb == 72, MetaData RVA at +8).
    let clr_offset = rva_to_offset(com_rva)?;
    if u32_at(clr_offset)? != 72 {
        return None;
    }
    let metadata_rva = u32_at(clr_offset.checked_add(8)?)?;
    let metadata_offset = rva_to_offset(metadata_rva)?;

    // ECMA-335 BSJB metadata root header.
    if u32_at(metadata_offset)? != 0x424A_5342 {
        return None;
    }
    let version_length = usize::try_from(u32_at(metadata_offset.checked_add(12)?)?).ok()?;
    let stream_count = usize::from(u16_at(
        metadata_offset
            .checked_add(version_length)?
            .checked_add(18)?,
    )?);
    let mut cursor = metadata_offset
        .checked_add(version_length)?
        .checked_add(20)?;

    let mut tables_offset = None;
    for _ in 0..stream_count {
        let stream_offset = usize::try_from(u32_at(cursor)?).ok()?;
        let _stream_len = u32_at(cursor.checked_add(4)?)?;
        let name_start = cursor.checked_add(8)?;
        let tail = bytes.get(name_start..)?;
        let nul = tail.iter().position(|&b| b == 0)?;
        let name = &tail[..nul];
        if name == b"#~" || name == b"#-" {
            tables_offset = Some(metadata_offset.checked_add(stream_offset)?);
            break;
        }
        let aligned_name_len = (nul.checked_add(4)?) & !3;
        cursor = name_start.checked_add(aligned_name_len)?;
    }

    let tables_offset = tables_offset?;
    let valid_bits = u64_at(tables_offset.checked_add(8)?)?;
    let mut row_cursor = tables_offset.checked_add(24)?;
    let mut typedef_count = 0usize;
    let mut nested_class_count = 0usize;
    for table_id in 0..64u32 {
        if (valid_bits >> table_id) & 1 == 0 {
            continue;
        }
        let count = usize::try_from(u32_at(row_cursor)?).ok()?;
        row_cursor = row_cursor.checked_add(4)?;
        match table_id {
            0x02 => typedef_count = count,
            0x29 => nested_class_count = count,
            _ => {}
        }
    }
    Some((typedef_count, nested_class_count))
}

fn load_metadata_index(
    paths: &str,
    mut inspect_bytes: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<reader::Index, String> {
    let mut files = Vec::new();
    for path in paths.split(';').filter(|path| !path.is_empty()) {
        let bytes =
            std::fs::read(path).map_err(|error| format!("win32.metadata: {path}: {error}"))?;
        inspect_bytes(&bytes)?;
        files.push(
            reader::File::new(bytes)
                .ok_or_else(|| format!("win32.metadata: invalid file {path}"))?,
        );
    }
    if files.is_empty() {
        return Err("win32.metadata: no files supplied".into());
    }
    Ok(reader::Index::new(files))
}

/// A lazy, command-scoped index for native-domain routing. Presence queries do
/// not require provenance hashes or semantic contract projection.
pub struct FlatFunctionIndex<'a> {
    paths: &'a str,
    index: Option<reader::Index>,
}

impl<'a> FlatFunctionIndex<'a> {
    pub fn new(paths: &'a str) -> Self {
        Self { paths, index: None }
    }

    pub fn has_flat_functions(
        &mut self,
        namespace: &str,
        class_name: &str,
    ) -> Result<bool, String> {
        if self.index.is_none() {
            self.index = Some(load_metadata_index(self.paths, |_| Ok(()))?);
        }
        Ok(self
            .index
            .as_ref()
            .expect("loaded routing index")
            .get(namespace, class_name)
            .any(|definition| {
                definition
                    .methods()
                    .any(|method| method.impl_map().is_some())
            }))
    }
}

impl Deref for MetadataContext {
    type Target = reader::Index;
    fn deref(&self) -> &Self::Target {
        &self.index
    }
}

impl MetadataContext {
    fn load(paths: &str) -> Result<Self, String> {
        let mut hashes = Vec::new();
        let mut table_counts = Vec::new();
        let index = load_metadata_index(paths, |bytes| {
            hashes.push(win32_contracts::sha256(bytes));
            let counts = parse_pe_metadata_table_counts(bytes).ok_or_else(|| {
                "win32.metadata: unable to parse ECMA-335 table counts".to_string()
            })?;
            table_counts.push(counts);
            Ok(())
        })?;
        let mut nested = HashMap::<(usize, usize), Vec<usize>>::new();
        for (file_pos, &(typedef_count, nested_count)) in table_counts.iter().enumerate() {
            for row_pos in 0..nested_count {
                let entry = reader::NestedClass::from_row(reader::Row {
                    index: &index,
                    file: file_pos,
                    pos: row_pos,
                });
                let Some(inner_pos) = entry.usize(0).checked_sub(1) else {
                    continue;
                };
                let Some(outer_pos) = entry.usize(1).checked_sub(1) else {
                    continue;
                };
                if inner_pos < typedef_count && outer_pos < typedef_count {
                    nested
                        .entry((file_pos, outer_pos))
                        .or_default()
                        .push(inner_pos);
                }
            }
        }
        Ok(Self {
            index,
            hashes,
            nested,
            type_hashes: RefCell::new(HashMap::new()),
        })
    }

    fn nested<'a>(
        &'a self,
        enclosing: reader::TypeDef<'a>,
    ) -> impl Iterator<Item = reader::TypeDef<'a>> + 'a {
        let row = enclosing.to_row();
        self.nested
            .get(&(row.file, row.pos))
            .into_iter()
            .flatten()
            .copied()
            .map(move |pos| {
                reader::TypeDef::from_row(reader::Row {
                    index: &self.index,
                    file: row.file,
                    pos,
                })
            })
    }

    fn type_entry(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<&'static TypeEntry>, String> {
        let Some(entry) = Registry::builtin()?.type_entry(namespace, name) else {
            return Ok(None);
        };
        let definitions = self.index.get(namespace, name).collect::<Vec<_>>();
        if definitions.is_empty()
            || definitions
                .iter()
                .any(|d| self.hashes[d.to_row().file] != win32_contracts::METADATA_SHA256)
        {
            return Err(format!("win32.metadata-hash-mismatch: {namespace}.{name}"));
        }
        let key = (namespace.to_string(), name.to_string());
        let cached = self.type_hashes.borrow().get(&key).cloned();
        let fingerprint = cached.unwrap_or_else(|| {
            let value = win32_contracts::type_fingerprint(&self.index, namespace, name);
            self.type_hashes.borrow_mut().insert(key, value.clone());
            value
        });
        if fingerprint != entry.selector.source_fingerprint {
            return Err(format!("win32.type-signature-drift: {namespace}.{name}"));
        }
        Ok(Some(entry))
    }
}

/// Native provenance is produced by the parser, not application contract JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFunctionEvidence {
    pub(crate) selector: FunctionSelector,
    pub(crate) metadata_sha256: String,
    pub(crate) shape_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLayoutEvidence {
    pub(crate) selector: TypeSelector,
    pub(crate) metadata_sha256: String,
    pub(crate) shape_fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RawScalar {
    Bool8,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Char16,
    Bool32,
    NativeIsize,
    NativeUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawConstness {
    Const,
    Mutable,
    Unspecified,
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawDirection {
    In,
    Out,
    InOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawStringEncoding {
    Utf16,
    Ansi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawCallingConvention {
    System,
    Cdecl,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawStatusSemantics {
    None,
    ZeroIsSuccess,
    SignedNonNegativeIsSuccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawArchitectures {
    pub x86: bool,
    pub x64: bool,
    pub arm64: bool,
}

impl RawArchitectures {
    fn all() -> Self {
        Self {
            x86: true,
            x64: true,
            arm64: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEnumMember {
    pub name: String,
    pub value: i128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawNamedKind {
    Enum {
        underlying: RawScalar,
        members: Vec<RawEnumMember>,
        is_flags: bool,
    },
    Handle {
        cleanup: Option<String>,
    },
    StringPointer {
        encoding: RawStringEncoding,
    },
    DataPointer,
    FunctionPointer,
    Guid,
    ComInterface {
        iid: String,
    },
    NativeStruct {
        layout: Box<RawNativeLayoutSet>,
    },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawLayoutKind {
    Sequential,
    Union,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawPacking {
    Default,
    Explicit(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNativeField {
    pub name: String,
    pub typ: RawType,
    pub fixed_count: Option<usize>,
    pub bitfield: bool,
    pub flexible_array: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNativeLayout {
    pub architectures: RawArchitectures,
    pub kind: RawLayoutKind,
    pub packing: RawPacking,
    pub declared_size: Option<usize>,
    pub forced_alignment: Option<usize>,
    pub fields: Vec<RawNativeField>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNativeLayoutSet {
    pub recursive: bool,
    pub variants: Vec<RawNativeLayout>,
    pub evidence: Option<Arc<RawLayoutEvidence>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawBaseType {
    Void,
    Scalar(RawScalar),
    Named {
        namespace: String,
        name: String,
        kind: RawNamedKind,
    },
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawType {
    pub base: RawBaseType,
    pub pointer_depth: u8,
    pub constness: RawConstness,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawBufferSize {
    ElementCountParam(usize),
    ByteCountParam(usize),
    Constant(usize),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBuffer {
    pub element: RawType,
    pub size: RawBufferSize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawParameter {
    pub name: String,
    pub typ: RawType,
    pub direction: RawDirection,
    pub nullable: bool,
    pub reserved: bool,
    pub null_null_terminated: bool,
    pub buffer: Option<RawBuffer>,
    pub free_with: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFunction {
    pub namespace: String,
    pub container: String,
    pub name: String,
    pub dll: String,
    pub entry_point: String,
    pub return_type: RawType,
    pub parameters: Vec<RawParameter>,
    pub return_status: RawStatusSemantics,
    pub return_free_with: Option<String>,
    pub supports_last_error: bool,
    pub calling_convention: RawCallingConvention,
    pub architectures: RawArchitectures,
    pub variadic: bool,
    pub evidence: Option<Arc<RawFunctionEvidence>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawApis {
    pub namespace: String,
    pub class_name: String,
    pub functions: Vec<RawFunction>,
}

pub fn has_flat_functions(
    winmd_paths: &str,
    namespace: &str,
    class_name: &str,
) -> Result<bool, String> {
    FlatFunctionIndex::new(winmd_paths).has_flat_functions(namespace, class_name)
}

pub fn parse_apis(winmd_paths: &str, namespace: &str, class_name: &str) -> Option<RawApis> {
    let index = MetadataContext::load(winmd_paths).ok()?;
    let definition = index.get(namespace, class_name).next()?;
    let functions = definition
        .methods()
        .filter_map(|method| parse_function(&index, namespace, class_name, &method))
        .collect::<Vec<_>>();
    (!functions.is_empty()).then(|| RawApis {
        namespace: namespace.to_string(),
        class_name: class_name.to_string(),
        functions,
    })
}

pub fn parse_all_functions(winmd_paths: &str) -> Option<Vec<RawFunction>> {
    let index = MetadataContext::load(winmd_paths).ok()?;
    let mut functions = Vec::new();
    for definition in index.all() {
        let namespace = definition.namespace().to_string();
        let container = definition.name().to_string();
        functions.extend(
            definition
                .methods()
                .filter_map(|method| parse_function(&index, &namespace, &container, &method)),
        );
    }
    Some(functions)
}

fn parse_function(
    index: &MetadataContext,
    namespace: &str,
    container: &str,
    method: &reader::MethodDef,
) -> Option<RawFunction> {
    let import = method.impl_map()?;
    if matches!(method.name(), ".ctor" | ".cctor") {
        return None;
    }
    // ECMA-335 MethodDef.Flags is column 2; Static is 0x0010.
    if method.usize(2) & 0x0010 == 0 {
        return Some(invalid_function(
            namespace,
            container,
            method.name(),
            import.import_scope().name(),
            import.import_name(),
            "instance DLL imports have no flat-call ABI",
        ));
    }
    let signature = method.signature(&[]);
    let (return_definition, definitions) = match params_by_sequence(method, signature.types.len()) {
        Ok(definitions) => definitions,
        Err(reason) => {
            return Some(invalid_function(
                namespace,
                container,
                method.name(),
                import.import_scope().name(),
                import.import_name(),
                &reason,
            ));
        }
    };

    let return_type = map_type(index, &signature.return_type);
    let mut parameters = Vec::with_capacity(definitions.len());
    for (position, (definition, typ)) in definitions.iter().zip(&signature.types).enumerate() {
        let mut mapped = map_type(index, typ);
        if definition
            .as_ref()
            .is_some_and(|d| d.has_attribute("ConstAttribute"))
        {
            mapped.constness = RawConstness::Const;
        }
        let (name, direction, nullable, reserved, null_null_terminated, buffer, free_with) =
            match definition {
                Some(definition) => {
                    let flags = definition.flags();
                    (
                        definition.name().to_string(),
                        param_direction(flags),
                        flags.contains(windows_metadata::ParamAttributes::Optional)
                            || definition.has_attribute("OptionalAttribute"),
                        definition.has_attribute("ReservedAttribute"),
                        definition.has_attribute("NullNullTerminatedAttribute"),
                        buffer_size(definition).map(|size| RawBuffer {
                            element: buffer_element(&mapped),
                            size,
                        }),
                        free_with(definition),
                    )
                }
                None => (
                    format!("arg{position}"),
                    RawDirection::In,
                    false,
                    false,
                    false,
                    None,
                    None,
                ),
            };
        parameters.push(RawParameter {
            name,
            typ: mapped,
            direction,
            nullable,
            reserved,
            null_null_terminated,
            buffer,
            free_with,
        });
    }
    let flags = import.flags();
    let mut function = RawFunction {
        namespace: namespace.to_string(),
        container: container.to_string(),
        name: method.name().to_string(),
        dll: import.import_scope().name().to_string(),
        entry_point: import.import_name().to_string(),
        return_status: status_semantics(index, &signature.return_type),
        return_free_with: return_definition.as_ref().and_then(free_with),
        return_type,
        parameters,
        supports_last_error: flags.contains(windows_metadata::PInvokeAttributes::SupportsLastError),
        calling_convention: calling_convention(method),
        architectures: architectures(method),
        variadic: signature
            .flags
            .contains(windows_metadata::MethodCallAttributes::VARARG),
        evidence: None,
    };
    let a = function.architectures;
    function.evidence = Some(Arc::new(RawFunctionEvidence {
        selector: FunctionSelector {
            namespace: namespace.into(),
            container: container.into(),
            name: function.name.clone(),
            dll: function.dll.clone(),
            entry_point: function.entry_point.clone(),
            calling_convention: format!("{:?}", function.calling_convention).to_ascii_lowercase(),
            architectures: u8::from(a.x86) | (u8::from(a.x64) << 1) | (u8::from(a.arm64) << 2),
            source_fingerprint: win32_contracts::method_fingerprint(namespace, container, method),
        },
        metadata_sha256: index.hashes[method.to_row().file].clone(),
        shape_fingerprint: function_shape_fingerprint(&function),
    }));
    Some(function)
}

pub(crate) fn function_shape_fingerprint(function: &RawFunction) -> String {
    let mut raw = function.clone();
    raw.evidence = None;
    win32_contracts::sha256(format!("{raw:?}").as_bytes())
}

pub(crate) fn layout_shape_fingerprint(layout: &RawNativeLayoutSet) -> String {
    win32_contracts::sha256(format!("{:?}", (layout.recursive, &layout.variants)).as_bytes())
}

fn invalid_function(
    namespace: &str,
    container: &str,
    name: &str,
    dll: &str,
    entry_point: &str,
    reason: &str,
) -> RawFunction {
    RawFunction {
        namespace: namespace.to_string(),
        container: container.to_string(),
        name: name.to_string(),
        dll: dll.to_string(),
        entry_point: entry_point.to_string(),
        return_type: RawType {
            base: RawBaseType::Unknown(reason.to_string()),
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        },
        parameters: Vec::new(),
        return_status: RawStatusSemantics::None,
        return_free_with: None,
        supports_last_error: false,
        calling_convention: RawCallingConvention::Unsupported,
        architectures: RawArchitectures {
            x86: false,
            x64: false,
            arm64: false,
        },
        variadic: false,
        evidence: None,
    }
}

fn params_by_sequence<'a>(
    method: &'a reader::MethodDef<'a>,
    parameter_count: usize,
) -> Result<
    (
        Option<reader::MethodParam<'a>>,
        Vec<Option<reader::MethodParam<'a>>>,
    ),
    String,
> {
    let mut parameters = vec![None; parameter_count];
    let mut return_parameter = None;
    for parameter in method.params() {
        let sequence = parameter.sequence();
        if sequence == 0 {
            if return_parameter.replace(parameter).is_some() {
                return Err("duplicate return parameter sequence 0".into());
            }
            continue;
        }
        let position = sequence as usize - 1;
        let Some(slot) = parameters.get_mut(position) else {
            return Err(format!(
                "parameter sequence {sequence} exceeds signature arity {parameter_count}"
            ));
        };
        if slot.replace(parameter).is_some() {
            return Err(format!("duplicate parameter sequence {sequence}"));
        }
    }
    Ok((return_parameter, parameters))
}

fn param_direction(flags: windows_metadata::ParamAttributes) -> RawDirection {
    match (
        flags.contains(windows_metadata::ParamAttributes::In),
        flags.contains(windows_metadata::ParamAttributes::Out),
    ) {
        (true, true) => RawDirection::InOut,
        (_, true) => RawDirection::Out,
        _ => RawDirection::In,
    }
}

fn map_type(index: &MetadataContext, typ: &windows_metadata::Type) -> RawType {
    use windows_metadata::Type;

    match typ {
        Type::Void => raw_base(RawBaseType::Void),
        Type::Bool => raw_scalar(RawScalar::Bool8),
        Type::Char => raw_scalar(RawScalar::Char16),
        Type::I8 => raw_scalar(RawScalar::I8),
        Type::U8 => raw_scalar(RawScalar::U8),
        Type::I16 => raw_scalar(RawScalar::I16),
        Type::U16 => raw_scalar(RawScalar::U16),
        Type::I32 => raw_scalar(RawScalar::I32),
        Type::U32 => raw_scalar(RawScalar::U32),
        Type::I64 => raw_scalar(RawScalar::I64),
        Type::U64 => raw_scalar(RawScalar::U64),
        Type::F32 => raw_scalar(RawScalar::F32),
        Type::F64 => raw_scalar(RawScalar::F64),
        Type::ISize => raw_scalar(RawScalar::NativeIsize),
        Type::USize => raw_scalar(RawScalar::NativeUsize),
        Type::PtrMut(inner, depth) => map_pointer(index, inner, *depth, RawConstness::Mutable),
        Type::PtrConst(inner, depth) => map_pointer(index, inner, *depth, RawConstness::Const),
        Type::Name(name) => map_named(index, &name.namespace, &name.name, &mut Vec::new()),
        other => RawType {
            base: RawBaseType::Unknown(format!("{other:?}")),
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        },
    }
}

fn raw_base(base: RawBaseType) -> RawType {
    RawType {
        base,
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    }
}

fn raw_scalar(scalar: RawScalar) -> RawType {
    raw_base(RawBaseType::Scalar(scalar))
}

fn map_pointer(
    index: &MetadataContext,
    inner: &windows_metadata::Type,
    depth: usize,
    outer_constness: RawConstness,
) -> RawType {
    let mut mapped = map_type(index, inner);
    let Ok(depth) = u8::try_from(depth) else {
        mapped.base = RawBaseType::Unknown("pointer depth exceeds u8".into());
        return mapped;
    };
    mapped.pointer_depth = match mapped.pointer_depth.checked_add(depth) {
        Some(depth) => depth,
        None => {
            mapped.base = RawBaseType::Unknown("pointer depth overflow".into());
            return mapped;
        }
    };
    mapped.constness = match (mapped.constness, outer_constness) {
        (RawConstness::Unspecified, value) => value,
        (value, RawConstness::Unspecified) => value,
        (left, right) if left == right => left,
        _ => RawConstness::Mixed,
    };
    mapped
}

fn map_named(
    index: &MetadataContext,
    namespace: &str,
    name: &str,
    layout_stack: &mut Vec<(String, String)>,
) -> RawType {
    if (namespace == "System" && name == "Guid")
        || (namespace == "Windows.Win32.Foundation" && name == "GUID")
    {
        return named(namespace, name, RawNamedKind::Guid);
    }
    let entry = match index.type_entry(namespace, name) {
        Ok(entry) => entry,
        Err(reason) => return raw_base(RawBaseType::Unknown(reason)),
    };
    if let Some(meaning) = entry.and_then(|entry| entry.meaning.as_ref()) {
        let value = index.get(namespace, name).next().and_then(|d| {
            d.fields()
                .find(|field| field.name() == "Value")
                .map(|field| field.ty())
        });
        match meaning {
            TypeMeaning::Scalar { scalar } => {
                let Some(value) = value else {
                    return raw_base(RawBaseType::Unknown(
                        "scalar contract requires an underlying Value field".into(),
                    ));
                };
                let underlying = map_type(index, &value);
                let expected = if *scalar == RawScalar::Bool32 {
                    RawScalar::I32
                } else {
                    *scalar
                };
                if underlying.pointer_depth != 0 || underlying.base != RawBaseType::Scalar(expected)
                {
                    return raw_base(RawBaseType::Unknown(
                        "scalar contract conflicts with native underlying ABI".into(),
                    ));
                }
                return raw_scalar(*scalar);
            }
            TypeMeaning::Handle {} => {
                return named(
                    namespace,
                    name,
                    RawNamedKind::Handle {
                        cleanup: handle_cleanup(index, namespace, name),
                    },
                );
            }
            TypeMeaning::DataPointer {} => {
                return named(namespace, name, RawNamedKind::DataPointer);
            }
            TypeMeaning::StringPointer { encoding, is_const } => {
                let expected = match encoding {
                    Encoding::Utf16 => windows_metadata::Type::Char,
                    Encoding::Ansi => windows_metadata::Type::U8,
                };
                if !matches!(&value, Some(windows_metadata::Type::PtrMut(inner,1)) if **inner == expected)
                {
                    return raw_base(RawBaseType::Unknown(
                        "string contract conflicts with native underlying ABI".into(),
                    ));
                }
                return named_string(
                    namespace,
                    name,
                    match encoding {
                        Encoding::Utf16 => RawStringEncoding::Utf16,
                        Encoding::Ansi => RawStringEncoding::Ansi,
                    },
                    *is_const,
                );
            }
            TypeMeaning::FunctionPointer {} => {
                return named(namespace, name, RawNamedKind::FunctionPointer);
            }
            TypeMeaning::Unsupported {} => return named(namespace, name, RawNamedKind::Unknown),
        }
    }

    let Some(definition) = index.get(namespace, name).next() else {
        return named(namespace, name, RawNamedKind::Unknown);
    };
    let iid = crate::meta::extract_iid(&definition);
    if definition.extends().is_none() && !iid.is_empty() {
        return named(namespace, name, RawNamedKind::ComInterface { iid });
    }
    let Some(extends) = definition.extends() else {
        return named(namespace, name, RawNamedKind::Unknown);
    };
    if extends.namespace() == "System" && extends.name() == "Enum" {
        let (underlying, members) = parse_enum(&definition);
        return named(
            namespace,
            name,
            RawNamedKind::Enum {
                underlying,
                members,
                is_flags: definition.has_attribute("FlagsAttribute"),
            },
        );
    }
    if extends.namespace() == "System" && matches!(extends.name(), "Delegate" | "MulticastDelegate")
    {
        return named(namespace, name, RawNamedKind::FunctionPointer);
    }
    if extends.namespace() == "System" && extends.name() == "ValueType" {
        if definition.has_attribute("NativeTypedefAttribute") {
            let fields = definition.fields().collect::<Vec<_>>();
            if fields.len() == 1 && fields[0].name() == "Value" {
                return map_transparent_typedef(index, namespace, name, &fields[0].ty());
            }
        }
        return named(
            namespace,
            name,
            RawNamedKind::NativeStruct {
                layout: Box::new(parse_native_layouts(index, namespace, name, layout_stack)),
            },
        );
    }

    #[derive(Clone, Copy)]
    struct EnclosingLayout<'a> {
        definition: reader::TypeDef<'a>,
        namespace: &'a str,
        identity: &'a str,
        architectures: RawArchitectures,
    }

    fn parse_native_layouts(
        index: &MetadataContext,
        namespace: &str,
        name: &str,
        layout_stack: &mut Vec<(String, String)>,
    ) -> RawNativeLayoutSet {
        let key = (namespace.to_string(), name.to_string());
        if layout_stack.contains(&key) {
            return RawNativeLayoutSet {
                recursive: true,
                variants: Vec::new(),
                evidence: None,
            };
        }
        layout_stack.push(key);
        let variants = index
            .get(namespace, name)
            .filter(|definition| {
                definition
                    .extends()
                    .is_some_and(|base| base.namespace() == "System" && base.name() == "ValueType")
            })
            .map(|definition| {
                let flags = definition.flags();
                let kind = if flags.contains(windows_metadata::TypeAttributes::SequentialLayout) {
                    RawLayoutKind::Sequential
                } else if flags.contains(windows_metadata::TypeAttributes::ExplicitLayout) {
                    RawLayoutKind::Union
                } else {
                    RawLayoutKind::Unknown
                };
                let (packing, declared_size) =
                    definition
                        .class_layout()
                        .map_or((RawPacking::Default, None), |layout| {
                            (
                                if layout.packing_size() == 0 {
                                    RawPacking::Default
                                } else {
                                    RawPacking::Explicit(layout.packing_size())
                                },
                                (layout.class_size() != 0).then_some(layout.class_size() as usize),
                            )
                        });
                let variant_architectures = architectures(&definition);
                let enclosing_chain = [EnclosingLayout {
                    definition,
                    namespace,
                    identity: name,
                    architectures: variant_architectures,
                }];
                let fields = definition
                    .fields()
                    .filter(|field| field.name() != "value__" && field.constant().is_none())
                    .map(|field| {
                        let field_type = field.ty();
                        let (typ, fixed_count) = match field_type {
                            windows_metadata::Type::ArrayFixed(ref element, count) => (
                                map_layout_field_type(
                                    index,
                                    element,
                                    &enclosing_chain,
                                    layout_stack,
                                ),
                                Some(count),
                            ),
                            _ => (
                                map_layout_field_type(
                                    index,
                                    &field_type,
                                    &enclosing_chain,
                                    layout_stack,
                                ),
                                None,
                            ),
                        };
                        RawNativeField {
                            name: field.name().to_string(),
                            typ,
                            fixed_count,
                            bitfield: field.has_attribute("NativeBitfieldAttribute"),
                            flexible_array: field.has_attribute("FlexibleArrayAttribute"),
                        }
                    })
                    .collect();
                RawNativeLayout {
                    architectures: variant_architectures,
                    kind,
                    packing,
                    declared_size,
                    forced_alignment: definition.find_attribute("AlignmentAttribute").and_then(
                        |attribute| match attribute.value().first() {
                            Some((_, windows_metadata::Value::I32(value))) if *value > 0 => {
                                Some(*value as usize)
                            }
                            _ => None,
                        },
                    ),
                    fields,
                }
            })
            .collect();
        layout_stack.pop();
        let mut result = RawNativeLayoutSet {
            recursive: false,
            variants,
            evidence: None,
        };
        if let Ok(Some(entry)) = index.type_entry(namespace, name)
            && entry.aggregate.is_some()
        {
            result.evidence = Some(Arc::new(RawLayoutEvidence {
                selector: entry.selector.clone(),
                metadata_sha256: win32_contracts::METADATA_SHA256.into(),
                shape_fingerprint: layout_shape_fingerprint(&result),
            }));
        }
        result
    }

    fn map_layout_field_type<'a>(
        index: &'a MetadataContext,
        typ: &windows_metadata::Type,
        enclosing_chain: &[EnclosingLayout<'a>],
        layout_stack: &mut Vec<(String, String)>,
    ) -> RawType {
        match typ {
            windows_metadata::Type::Name(name) => {
                if name.namespace.is_empty() {
                    for (depth, enclosing) in enclosing_chain.iter().enumerate().rev() {
                        if let Some(nested) = index
                            .nested(enclosing.definition)
                            .find(|nested| nested.name() == name.name)
                        {
                            return map_nested_layout(
                                index,
                                &enclosing_chain[..=depth],
                                nested,
                                layout_stack,
                            );
                        }
                    }
                    if let Some(enclosing) = enclosing_chain.last()
                        && let Some(known) = contract_anonymous_layout(
                            index,
                            enclosing.definition,
                            &name.name,
                            layout_stack,
                        )
                    {
                        return known;
                    }
                }
                map_named(index, &name.namespace, &name.name, layout_stack)
            }
            windows_metadata::Type::PtrMut(inner, depth) => {
                let mut mapped = map_layout_field_type(index, inner, enclosing_chain, layout_stack);
                mapped.pointer_depth = mapped
                    .pointer_depth
                    .saturating_add(u8::try_from(*depth).unwrap_or(u8::MAX));
                mapped.constness = RawConstness::Mutable;
                mapped
            }
            windows_metadata::Type::PtrConst(inner, depth) => {
                let mut mapped = map_layout_field_type(index, inner, enclosing_chain, layout_stack);
                mapped.pointer_depth = mapped
                    .pointer_depth
                    .saturating_add(u8::try_from(*depth).unwrap_or(u8::MAX));
                mapped.constness = RawConstness::Const;
                mapped
            }
            windows_metadata::Type::Void => raw_base(RawBaseType::Void),
            windows_metadata::Type::Bool => raw_scalar(RawScalar::Bool8),
            windows_metadata::Type::Char => raw_scalar(RawScalar::Char16),
            windows_metadata::Type::I8 => raw_scalar(RawScalar::I8),
            windows_metadata::Type::U8 => raw_scalar(RawScalar::U8),
            windows_metadata::Type::I16 => raw_scalar(RawScalar::I16),
            windows_metadata::Type::U16 => raw_scalar(RawScalar::U16),
            windows_metadata::Type::I32 => raw_scalar(RawScalar::I32),
            windows_metadata::Type::U32 => raw_scalar(RawScalar::U32),
            windows_metadata::Type::I64 => raw_scalar(RawScalar::I64),
            windows_metadata::Type::U64 => raw_scalar(RawScalar::U64),
            windows_metadata::Type::F32 => raw_scalar(RawScalar::F32),
            windows_metadata::Type::F64 => raw_scalar(RawScalar::F64),
            windows_metadata::Type::ISize => raw_scalar(RawScalar::NativeIsize),
            windows_metadata::Type::USize => raw_scalar(RawScalar::NativeUsize),
            other => RawType {
                base: RawBaseType::Unknown(format!("{other:?}")),
                pointer_depth: 0,
                constness: RawConstness::Unspecified,
            },
        }
    }

    fn contract_anonymous_layout(
        index: &MetadataContext,
        enclosing: reader::TypeDef,
        name: &str,
        layout_stack: &mut Vec<(String, String)>,
    ) -> Option<RawType> {
        let namespace = enclosing.namespace();
        let entry = index
            .type_entry(namespace, enclosing.name())
            .ok()
            .flatten()?;
        let recipe = entry
            .aggregate
            .as_ref()?
            .anonymous_layouts
            .iter()
            .find(|r| r.name == name)?;
        Some(map_recipe(
            index,
            namespace,
            enclosing.name(),
            architectures(&enclosing),
            recipe,
            layout_stack,
        ))
    }

    fn map_recipe(
        index: &MetadataContext,
        namespace: &str,
        owner: &str,
        architectures: RawArchitectures,
        recipe: &win32_contracts::LayoutRecipe,
        layout_stack: &mut Vec<(String, String)>,
    ) -> RawType {
        let identity = format!("{owner}+{}", recipe.name);
        let fields = recipe
            .fields
            .iter()
            .map(|field| RawNativeField {
                name: field.name.clone(),
                typ: match &field.typ {
                    RecipeType::Scalar { scalar } => raw_scalar(*scalar),
                    RecipeType::Named { namespace, name } => {
                        map_named(index, namespace, name, layout_stack)
                    }
                    RecipeType::Record { layout } => map_recipe(
                        index,
                        namespace,
                        &identity,
                        architectures,
                        layout,
                        layout_stack,
                    ),
                },
                fixed_count: None,
                bitfield: false,
                flexible_array: false,
            })
            .collect();
        named(
            namespace,
            &identity,
            RawNamedKind::NativeStruct {
                layout: Box::new(RawNativeLayoutSet {
                    recursive: false,
                    evidence: None,
                    variants: vec![RawNativeLayout {
                        architectures,
                        kind: match recipe.kind {
                            RecordKind::Struct => RawLayoutKind::Sequential,
                            RecordKind::Union => RawLayoutKind::Union,
                        },
                        packing: RawPacking::Default,
                        declared_size: None,
                        forced_alignment: None,
                        fields,
                    }],
                }),
            },
        )
    }

    fn map_nested_layout<'a>(
        index: &'a MetadataContext,
        enclosing_chain: &[EnclosingLayout<'a>],
        nested: reader::TypeDef<'a>,
        layout_stack: &mut Vec<(String, String)>,
    ) -> RawType {
        let enclosing = enclosing_chain
            .last()
            .expect("nested layout requires an enclosing definition");
        let namespace = enclosing.namespace;
        let identity = format!("{}+{}", enclosing.identity, nested.name());
        let Some(extends) = nested.extends() else {
            return named(namespace, &identity, RawNamedKind::Unknown);
        };
        if extends.namespace() == "System" && extends.name() == "Enum" {
            let (underlying, members) = parse_enum(&nested);
            return named(
                namespace,
                &identity,
                RawNamedKind::Enum {
                    underlying,
                    members,
                    is_flags: nested.has_attribute("FlagsAttribute"),
                },
            );
        }
        if extends.namespace() != "System" || extends.name() != "ValueType" {
            return named(namespace, &identity, RawNamedKind::Unknown);
        }
        let key = (namespace.to_string(), identity.clone());
        if layout_stack.contains(&key) {
            return named(
                namespace,
                &identity,
                RawNamedKind::NativeStruct {
                    layout: Box::new(RawNativeLayoutSet {
                        recursive: true,
                        variants: Vec::new(),
                        evidence: None,
                    }),
                },
            );
        }
        layout_stack.push(key);
        let flags = nested.flags();
        let kind = if flags.contains(windows_metadata::TypeAttributes::SequentialLayout) {
            RawLayoutKind::Sequential
        } else if flags.contains(windows_metadata::TypeAttributes::ExplicitLayout) {
            RawLayoutKind::Union
        } else {
            RawLayoutKind::Unknown
        };
        let (packing, declared_size) =
            nested
                .class_layout()
                .map_or((RawPacking::Default, None), |layout| {
                    (
                        if layout.packing_size() == 0 {
                            RawPacking::Default
                        } else {
                            RawPacking::Explicit(layout.packing_size())
                        },
                        (layout.class_size() != 0).then_some(layout.class_size() as usize),
                    )
                });
        let own_architectures = architectures(&nested);
        let nested_architectures = RawArchitectures {
            x86: enclosing.architectures.x86 && own_architectures.x86,
            x64: enclosing.architectures.x64 && own_architectures.x64,
            arm64: enclosing.architectures.arm64 && own_architectures.arm64,
        };
        let mut child_chain = Vec::with_capacity(enclosing_chain.len() + 1);
        child_chain.extend_from_slice(enclosing_chain);
        child_chain.push(EnclosingLayout {
            definition: nested,
            namespace,
            identity: &identity,
            architectures: nested_architectures,
        });
        let fields = nested
            .fields()
            .filter(|field| field.name() != "value__" && field.constant().is_none())
            .map(|field| {
                let field_type = field.ty();
                let (typ, fixed_count) = match field_type {
                    windows_metadata::Type::ArrayFixed(ref element, count) => (
                        map_layout_field_type(index, element, &child_chain, layout_stack),
                        Some(count),
                    ),
                    _ => (
                        map_layout_field_type(index, &field_type, &child_chain, layout_stack),
                        None,
                    ),
                };
                RawNativeField {
                    name: field.name().to_string(),
                    typ,
                    fixed_count,
                    bitfield: field.has_attribute("NativeBitfieldAttribute"),
                    flexible_array: field.has_attribute("FlexibleArrayAttribute"),
                }
            })
            .collect();
        let layout = RawNativeLayout {
            architectures: nested_architectures,
            kind,
            packing,
            declared_size,
            forced_alignment: nested
                .find_attribute("AlignmentAttribute")
                .and_then(|attribute| match attribute.value().first() {
                    Some((_, windows_metadata::Value::I32(value))) if *value > 0 => {
                        Some(*value as usize)
                    }
                    _ => None,
                }),
            fields,
        };
        layout_stack.pop();
        named(
            namespace,
            &identity,
            RawNamedKind::NativeStruct {
                layout: Box::new(RawNativeLayoutSet {
                    recursive: false,
                    variants: vec![layout],
                    evidence: None,
                }),
            },
        )
    }
    named(namespace, name, RawNamedKind::Unknown)
}

fn map_transparent_typedef(
    index: &MetadataContext,
    namespace: &str,
    name: &str,
    typ: &windows_metadata::Type,
) -> RawType {
    let mapped = map_type(index, typ);
    match mapped.base {
        RawBaseType::Scalar(scalar) if mapped.pointer_depth == 0 => raw_scalar(scalar),
        RawBaseType::Named {
            kind: RawNamedKind::StringPointer { encoding },
            ..
        } => {
            let mut value = named(namespace, name, RawNamedKind::StringPointer { encoding });
            value.constness = mapped.constness;
            value
        }
        _ => named(namespace, name, RawNamedKind::Unknown),
    }
}

fn named(namespace: &str, name: &str, kind: RawNamedKind) -> RawType {
    RawType {
        base: RawBaseType::Named {
            namespace: namespace.to_string(),
            name: name.to_string(),
            kind,
        },
        pointer_depth: 0,
        constness: RawConstness::Unspecified,
    }
}

fn named_string(
    namespace: &str,
    name: &str,
    encoding: RawStringEncoding,
    is_const: bool,
) -> RawType {
    let mut value = named(namespace, name, RawNamedKind::StringPointer { encoding });
    value.constness = if is_const {
        RawConstness::Const
    } else {
        RawConstness::Mutable
    };
    value
}

fn parse_enum(definition: &reader::TypeDef) -> (RawScalar, Vec<RawEnumMember>) {
    let mut underlying = RawScalar::I32;
    let mut members = Vec::new();
    for field in definition.fields() {
        if field.name() == "value__" {
            underlying = match field.ty() {
                windows_metadata::Type::I8 => RawScalar::I8,
                windows_metadata::Type::U8 => RawScalar::U8,
                windows_metadata::Type::I16 => RawScalar::I16,
                windows_metadata::Type::U16 => RawScalar::U16,
                windows_metadata::Type::I32 => RawScalar::I32,
                windows_metadata::Type::U32 => RawScalar::U32,
                windows_metadata::Type::I64 => RawScalar::I64,
                windows_metadata::Type::U64 => RawScalar::U64,
                _ => RawScalar::I32,
            };
            continue;
        }
        let Some(constant) = field.constant() else {
            continue;
        };
        let value = match constant.value() {
            windows_metadata::Value::I8(value) => value as i128,
            windows_metadata::Value::U8(value) => value as i128,
            windows_metadata::Value::I16(value) => value as i128,
            windows_metadata::Value::U16(value) => value as i128,
            windows_metadata::Value::I32(value) => value as i128,
            windows_metadata::Value::U32(value) => value as i128,
            windows_metadata::Value::I64(value) => value as i128,
            windows_metadata::Value::U64(value) => value as i128,
            _ => continue,
        };
        members.push(RawEnumMember {
            name: field.name().to_string(),
            value,
        });
    }
    (underlying, members)
}

pub(crate) fn buffer_element(typ: &RawType) -> RawType {
    let mut element = typ.clone();
    if element.pointer_depth > 0 {
        element.pointer_depth -= 1;
    } else if matches!(
        element.base,
        RawBaseType::Named {
            kind: RawNamedKind::DataPointer | RawNamedKind::StringPointer { .. },
            ..
        }
    ) {
        element.base = match &element.base {
            RawBaseType::Named {
                kind:
                    RawNamedKind::StringPointer {
                        encoding: RawStringEncoding::Utf16,
                    },
                ..
            } => RawBaseType::Scalar(RawScalar::Char16),
            _ => RawBaseType::Scalar(RawScalar::U8),
        };
    }
    element
}

fn buffer_size(parameter: &reader::MethodParam) -> Option<RawBufferSize> {
    if let Some(attribute) = parameter.find_attribute("NativeArrayInfoAttribute") {
        let values = attribute.value();
        if let Some(index) = attribute_usize(&values, "CountParamIndex") {
            return Some(RawBufferSize::ElementCountParam(index));
        }
        if let Some(count) = attribute_usize(&values, "CountConst") {
            return Some(RawBufferSize::Constant(count));
        }
        return Some(RawBufferSize::Unknown);
    }
    if let Some(attribute) = parameter.find_attribute("MemorySizeAttribute") {
        return Some(
            attribute_usize(&attribute.value(), "BytesParamIndex")
                .map(RawBufferSize::ByteCountParam)
                .unwrap_or(RawBufferSize::Unknown),
        );
    }
    None
}

fn attribute_usize(values: &[(String, windows_metadata::Value)], name: &str) -> Option<usize> {
    values
        .iter()
        .find(|(candidate, _)| candidate == name)
        .and_then(|(_, value)| match value {
            windows_metadata::Value::I16(value) if *value >= 0 => Some(*value as usize),
            windows_metadata::Value::U16(value) => Some(*value as usize),
            windows_metadata::Value::I32(value) if *value >= 0 => Some(*value as usize),
            windows_metadata::Value::U32(value) => usize::try_from(*value).ok(),
            _ => None,
        })
}

fn free_with(parameter: &reader::MethodParam) -> Option<String> {
    parameter
        .find_attribute("FreeWithAttribute")
        .and_then(|attribute| first_attribute_string(&attribute.value()))
}

fn handle_cleanup(index: &MetadataContext, namespace: &str, name: &str) -> Option<String> {
    index
        .get(namespace, name)
        .next()
        .and_then(|definition| definition.find_attribute("RAIIFreeAttribute"))
        .and_then(|attribute| first_attribute_string(&attribute.value()))
}

fn first_attribute_string(values: &[(String, windows_metadata::Value)]) -> Option<String> {
    values.iter().find_map(|(_, value)| match value {
        windows_metadata::Value::Utf8(value) | windows_metadata::Value::Utf16(value) => {
            Some(value.to_string())
        }
        _ => None,
    })
}

fn architectures<'a, T: HasAttributes<'a>>(item: &T) -> RawArchitectures {
    let Some(attribute) = item.find_attribute("SupportedArchitectureAttribute") else {
        return RawArchitectures::all();
    };
    let Some(bits) = attribute
        .value()
        .first()
        .and_then(|(_, value)| match value {
            windows_metadata::Value::I32(value) => Some(*value as u32),
            windows_metadata::Value::U32(value) => Some(*value),
            windows_metadata::Value::AttributeEnum(_, value) => Some(*value as u32),
            _ => None,
        })
    else {
        return RawArchitectures {
            x86: false,
            x64: false,
            arm64: false,
        };
    };
    RawArchitectures {
        x86: bits == 0 || bits & 0x1 != 0,
        x64: bits == 0 || bits & 0x2 != 0,
        arm64: bits == 0 || bits & 0x4 != 0,
    }
}

fn calling_convention(method: &reader::MethodDef) -> RawCallingConvention {
    let Some(flags) = method.impl_map().map(|mapping| mapping.flags()) else {
        return RawCallingConvention::Unsupported;
    };
    let Some(bits) = parse_pinvoke_attribute_bits(&format!("{flags:?}")) else {
        return RawCallingConvention::Unsupported;
    };
    calling_convention_bits(bits)
}

fn parse_pinvoke_attribute_bits(value: &str) -> Option<u16> {
    value
        .strip_prefix("PInvokeAttributes(")?
        .strip_suffix(')')?
        .parse()
        .ok()
}

fn calling_convention_bits(bits: u16) -> RawCallingConvention {
    match bits & 0x0700 {
        0x0100 => RawCallingConvention::System,
        0x0200 => RawCallingConvention::Cdecl,
        _ => RawCallingConvention::Unsupported,
    }
}

fn status_semantics(index: &MetadataContext, raw: &windows_metadata::Type) -> RawStatusSemantics {
    if let windows_metadata::Type::Name(name) = raw {
        if let Ok(Some(entry)) = index.type_entry(&name.namespace, &name.name) {
            return match entry.status {
                Some(StatusMeaning::Zero) => RawStatusSemantics::ZeroIsSuccess,
                Some(StatusMeaning::SignedNonnegative) => {
                    RawStatusSemantics::SignedNonNegativeIsSuccess
                }
                None => RawStatusSemantics::None,
            };
        }
    }
    RawStatusSemantics::None
}

pub fn distinct_containers(functions: &[RawFunction]) -> usize {
    functions
        .iter()
        .map(|function| (&function.namespace, &function.container))
        .collect::<HashSet<_>>()
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Writes a local review artifact from the independently pinned official metadata"]
    fn export_contract_review_facts() {
        use crate::win32_contracts::{
            FunctionSelector, METADATA_SHA256, TypeSelector, method_fingerprint, sha256,
            type_fingerprint,
        };
        let path = std::env::var("DYNWINRT_WIN32_WINMD").unwrap();
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(sha256(&bytes), METADATA_SHA256);
        let index = reader::Index::new(vec![reader::File::new(bytes).unwrap()]);
        let docs = |definition: &reader::TypeDef| {
            definition
                .find_attribute("DocumentationAttribute")
                .and_then(|attribute| first_attribute_string(&attribute.value()))
        };
        let mut functions = Vec::new();
        let mut types = Vec::new();
        let mut seen = HashSet::new();
        for definition in index.all() {
            for method in definition.methods() {
                let Some(import) = method.impl_map() else {
                    continue;
                };
                let architecture = architectures(&method);
                let signature = method.signature(&[]);
                functions.push(serde_json::json!({
                    "selector": FunctionSelector {
                        namespace: definition.namespace().into(), container: definition.name().into(),
                        name: method.name().into(), dll: import.import_scope().name().into(), entry_point: import.import_name().into(),
                        calling_convention: format!("{:?}", calling_convention(&method)).to_ascii_lowercase(),
                        architectures: u8::from(architecture.x86) | (u8::from(architecture.x64) << 1) | (u8::from(architecture.arm64) << 2),
                        source_fingerprint: method_fingerprint(definition.namespace(), definition.name(), &method),
                    },
                    "parameters": method.params().filter(|p| p.sequence() != 0)
                        .map(|p| serde_json::json!({"name":p.name(), "index":p.sequence()-1, "flags":format!("{:?}",p.flags())}))
                        .collect::<Vec<_>>(),
                    "types": signature.types.iter().map(|t|format!("{t:?}")).collect::<Vec<_>>(),
                    "returnType": format!("{:?}",signature.return_type),
                    "docs": method.find_attribute("DocumentationAttribute").and_then(|a|first_attribute_string(&a.value())),
                }));
            }
            if seen.insert((
                definition.namespace().to_string(),
                definition.name().to_string(),
            )) {
                types.push(serde_json::json!({
                    "selector": TypeSelector { namespace:definition.namespace().into(), name:definition.name().into(),
                        source_fingerprint:type_fingerprint(&index,definition.namespace(),definition.name()) },
                    "extends": definition.extends().map(|base|format!("{}.{}",base.namespace(),base.name())),
                    "nativeTypedef": definition.has_attribute("NativeTypedefAttribute"),
                    "cleanup": definition.find_attribute("RAIIFreeAttribute").and_then(|a|first_attribute_string(&a.value())),
                    "fields": definition.fields().filter(|f|f.constant().is_none())
                        .map(|f|serde_json::json!({"name":f.name(), "type":format!("{:?}",f.ty())})).collect::<Vec<_>>(),
                    "docs": docs(&definition),
                }));
            }
        }
        functions.sort_by_key(|f| f["selector"].to_string());
        types.sort_by_key(|t| t["selector"].to_string());
        let output = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..\\..\\.win32-contract-inputs.json");
        std::fs::write(
            &output,
            serde_json::to_vec_pretty(&serde_json::json!({
                "metadataSha256":METADATA_SHA256, "functions":functions, "types":types,
            }))
            .unwrap(),
        )
        .unwrap();
        println!("Review facts: {}", output.display());
    }

    fn configured_winmd() -> Option<String> {
        crate::codegen::win32::test_support::metadata()
    }

    #[test]
    fn named_type_evidence_preserves_scalar_handle_string_and_opaque_categories() {
        let Some(path) = configured_winmd() else {
            return;
        };
        let index = MetadataContext::load(&path).unwrap();
        let scalar = map_named(&index, "Windows.Win32.Foundation", "BOOL", &mut Vec::new());
        assert_eq!(scalar.base, RawBaseType::Scalar(RawScalar::Bool32));
        assert_eq!(scalar.pointer_depth, 0);
        for (namespace, name, expected) in [
            (
                "Windows.Win32.Foundation",
                "HANDLE",
                RawNamedKind::Handle {
                    cleanup: Some("CloseHandle".into()),
                },
            ),
            (
                "Windows.Win32.System.Registry",
                "HKEY",
                RawNamedKind::Handle {
                    cleanup: Some("RegCloseKey".into()),
                },
            ),
            ("Windows.Win32.Security", "PSID", RawNamedKind::DataPointer),
            (
                "Windows.Win32.Foundation",
                "FARPROC",
                RawNamedKind::FunctionPointer,
            ),
            ("Windows.Win32.Foundation", "BSTR", RawNamedKind::Unknown),
        ] {
            let actual = map_named(&index, namespace, name, &mut Vec::new());
            assert_eq!(actual.pointer_depth, 0);
            assert_eq!(
                actual.base,
                RawBaseType::Named {
                    namespace: namespace.into(),
                    name: name.into(),
                    kind: expected,
                }
            );
        }
        for (name, encoding, expected_element) in [
            ("PWSTR", RawStringEncoding::Utf16, RawScalar::Char16),
            ("PSTR", RawStringEncoding::Ansi, RawScalar::U8),
        ] {
            let actual = map_named(&index, "Windows.Win32.Foundation", name, &mut Vec::new());
            assert!(
                matches!(actual.base, RawBaseType::Named { kind:RawNamedKind::StringPointer { encoding:found }, .. } if found == encoding)
            );
            assert_eq!(actual.constness, RawConstness::Mutable);
            let element = buffer_element(&actual);
            assert_eq!(element.base, RawBaseType::Scalar(expected_element));
            assert_eq!(element.pointer_depth, 0);
        }
        let unknown = map_named(
            &index,
            "Windows.Win32.Foundation",
            "NoSuchNativeTypeForTesting",
            &mut Vec::new(),
        );
        assert!(matches!(
            unknown.base,
            RawBaseType::Named {
                kind: RawNamedKind::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn pinvoke_convention_mask_is_decoded_exactly() {
        assert_eq!(
            calling_convention_bits(0x0100),
            RawCallingConvention::System
        );
        assert_eq!(calling_convention_bits(0x0200), RawCallingConvention::Cdecl);
        for bits in [0x0000, 0x0300, 0x0400, 0x0500] {
            assert_eq!(
                calling_convention_bits(bits),
                RawCallingConvention::Unsupported
            );
        }
        assert_eq!(
            parse_pinvoke_attribute_bits("PInvokeAttributes(768)"),
            Some(0x0300)
        );
        assert_eq!(parse_pinvoke_attribute_bits("changed-format"), None);
    }

    #[test]
    fn registry_metadata_preserves_handle_cleanup_and_buffer_relation() {
        let Some(winmd) = configured_winmd() else {
            return;
        };
        let apis = parse_apis(&winmd, "Windows.Win32.System.Registry", "Apis").unwrap();
        let open = apis
            .functions
            .iter()
            .find(|function| function.name == "RegOpenKeyExW")
            .unwrap();
        let output = open.parameters.last().unwrap();
        assert_eq!(output.direction, RawDirection::Out);
        assert!(matches!(
            &output.typ.base,
            RawBaseType::Named {
                kind: RawNamedKind::Handle { cleanup: Some(cleanup) },
                ..
            } if cleanup == "RegCloseKey"
        ));
        assert_eq!(output.typ.pointer_depth, 1);

        let query = apis
            .functions
            .iter()
            .find(|function| function.name == "RegQueryValueExW")
            .unwrap();
        assert!(matches!(
            query.parameters[4]
                .buffer
                .as_ref()
                .map(|buffer| &buffer.size),
            Some(RawBufferSize::ByteCountParam(5))
        ));
    }

    #[test]
    fn string_buffer_evidence_does_not_rewrite_raw_metadata() {
        let Some(winmd) = configured_winmd() else {
            return;
        };
        let apis = parse_apis(&winmd, "Windows.Win32.Globalization", "Apis").unwrap();
        let function = apis
            .functions
            .iter()
            .find(|function| function.name == "LCMapStringA")
            .unwrap();
        let buffer = &function.parameters[4];
        assert_eq!(buffer.name, "lpDestStr");
        assert!(buffer.nullable);
        assert!(buffer.buffer.is_none());
        let policy = Registry::builtin()
            .unwrap()
            .function_policy(function)
            .unwrap();
        let expanded = policy.apply_buffers(function).unwrap();
        assert_eq!(
            expanded.parameters[4].buffer.as_ref().unwrap().size,
            RawBufferSize::ElementCountParam(5)
        );
        assert!(function.parameters[4].buffer.is_none());
        for name in ["LCMapStringW", "LCMapStringEx"] {
            let function = apis
                .functions
                .iter()
                .find(|function| function.name == name)
                .unwrap();
            assert!(
                Registry::builtin()
                    .unwrap()
                    .function_policy(function)
                    .unwrap()
                    .apply_buffers(function)
                    .is_err()
            );
        }
    }

    #[test]
    fn pe_metadata_table_count_parser_rejects_malformed_inputs_without_panicking() {
        assert_eq!(parse_pe_metadata_table_counts(&[]), None);
        assert_eq!(parse_pe_metadata_table_counts(b"MZ"), None);
        assert_eq!(parse_pe_metadata_table_counts(&vec![0u8; 256]), None);
        let mut fake_mz = vec![0u8; 128];
        fake_mz[0] = b'M';
        fake_mz[1] = b'Z';
        fake_mz[0x3C..0x40].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        assert_eq!(parse_pe_metadata_table_counts(&fake_mz), None);
    }

    #[test]
    fn nested_anonymous_layouts_are_resolved_from_their_enclosing_type() {
        let Some(winmd) = configured_winmd() else {
            return;
        };
        let index = MetadataContext::load(&winmd).unwrap();
        let registry = Registry::builtin().unwrap();
        // SYSTEM_INFO and INPUT now resolve directly from NestedClass::TABLE
        // without manual anonymousLayouts recipes in aggregate-layouts.json.
        assert!(
            registry
                .type_entry("Windows.Win32.System.SystemInformation", "SYSTEM_INFO")
                .is_none()
        );
        assert!(
            registry
                .type_entry("Windows.Win32.UI.Input.KeyboardAndMouse", "INPUT")
                .is_none()
        );

        let expect_struct = |ns: &str, name: &str| -> RawNativeLayout {
            let mapped = map_named(&index, ns, name, &mut Vec::new());
            let RawBaseType::Named {
                kind: RawNamedKind::NativeStruct { layout },
                ..
            } = mapped.base
            else {
                panic!("{ns}.{name} must resolve to a NativeStruct");
            };
            layout
                .variants
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("{ns}.{name} must have a layout variant"))
        };

        // SYSTEM_INFO -> _Anonymous_e__Union -> _Anonymous_e__Struct (2-level nesting preserves outer namespace)
        let system_info = expect_struct("Windows.Win32.System.SystemInformation", "SYSTEM_INFO");
        let sys_union = system_info
            .fields
            .iter()
            .find(|field| field.name == "Anonymous")
            .expect("SYSTEM_INFO.Anonymous");
        let RawBaseType::Named {
            namespace: union_ns,
            name: union_name,
            kind: RawNamedKind::NativeStruct {
                layout: union_layout,
            },
        } = &sys_union.typ.base
        else {
            panic!("SYSTEM_INFO.Anonymous must be a nested union");
        };
        assert_eq!(union_ns, "Windows.Win32.System.SystemInformation");
        assert_eq!(union_name, "SYSTEM_INFO+_Anonymous_e__Union");
        assert_eq!(union_layout.variants[0].kind, RawLayoutKind::Union);
        let sys_struct = union_layout.variants[0]
            .fields
            .iter()
            .find(|field| field.name == "Anonymous")
            .expect("SYSTEM_INFO.Anonymous.Anonymous");
        assert!(matches!(
            &sys_struct.typ.base,
            RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::NativeStruct { layout },
            } if namespace == "Windows.Win32.System.SystemInformation"
                && name == "SYSTEM_INFO+_Anonymous_e__Union+_Anonymous_e__Struct"
                && layout.variants[0].kind == RawLayoutKind::Sequential
                && layout.variants[0].fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>()
                    == ["wProcessorArchitecture", "wReserved"]
        ));

        // OVERLAPPED -> _Anonymous_e__Union -> (_Anonymous_e__Struct { Offset, OffsetHigh }, Pointer)
        let overlapped = expect_struct("Windows.Win32.System.IO", "OVERLAPPED");
        assert_eq!(
            overlapped
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            ["Internal", "InternalHigh", "Anonymous", "hEvent"]
        );
        let RawBaseType::Named {
            namespace: ov_ns,
            name: ov_name,
            kind: RawNamedKind::NativeStruct { layout: ov_union },
        } = &overlapped.fields[2].typ.base
        else {
            panic!("OVERLAPPED.Anonymous must resolve to nested union");
        };
        assert_eq!(ov_ns, "Windows.Win32.System.IO");
        assert_eq!(ov_name, "OVERLAPPED+_Anonymous_e__Union");
        assert_eq!(ov_union.variants[0].kind, RawLayoutKind::Union);
        assert!(matches!(
            &ov_union.variants[0].fields[0].typ.base,
            RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::NativeStruct { layout },
            } if namespace == "Windows.Win32.System.IO"
                && name == "OVERLAPPED+_Anonymous_e__Union+_Anonymous_e__Struct"
                && layout.variants[0].fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>()
                    == ["Offset", "OffsetHigh"]
        ));

        // IN_ADDR -> _S_un_e__Union -> (_S_un_b_e__Struct, _S_un_w_e__Struct, S_addr)
        let in_addr = expect_struct("Windows.Win32.Networking.WinSock", "IN_ADDR");
        let RawBaseType::Named {
            namespace: in_ns,
            name: in_name,
            kind: RawNamedKind::NativeStruct { layout: in_union },
        } = &in_addr.fields[0].typ.base
        else {
            panic!("IN_ADDR.S_un must resolve to nested union");
        };
        assert_eq!(in_ns, "Windows.Win32.Networking.WinSock");
        assert_eq!(in_name, "IN_ADDR+_S_un_e__Union");
        assert_eq!(
            in_union.variants[0]
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            ["S_un_b", "S_un_w", "S_addr"]
        );

        // DEVMODEW -> _Anonymous1_e__Union (2 nested structs) + _Anonymous2_e__Union
        let devmodew = expect_struct("Windows.Win32.Graphics.Gdi", "DEVMODEW");
        assert!(devmodew.fields.iter().any(|field| {
            matches!(
                &field.typ.base,
                RawBaseType::Named {
                    namespace,
                    name,
                    kind: RawNamedKind::NativeStruct { layout },
                } if namespace == "Windows.Win32.Graphics.Gdi"
                    && name == "DEVMODEW+_Anonymous1_e__Union"
                    && layout.variants[0].kind == RawLayoutKind::Union
                    && layout.variants[0].fields.len() == 2
            )
        }));
        assert!(devmodew.fields.iter().any(|field| {
            matches!(
                &field.typ.base,
                RawBaseType::Named {
                    namespace,
                    name,
                    kind: RawNamedKind::NativeStruct { layout },
                } if namespace == "Windows.Win32.Graphics.Gdi"
                    && name == "DEVMODEW+_Anonymous2_e__Union"
                    && layout.variants[0].kind == RawLayoutKind::Union
            )
        }));

        // INPUT -> _Anonymous_e__Union { mi, ki, hi }
        let input = expect_struct("Windows.Win32.UI.Input.KeyboardAndMouse", "INPUT");
        assert!(matches!(
            &input.fields[1].typ.base,
            RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::NativeStruct { layout },
            } if namespace == "Windows.Win32.UI.Input.KeyboardAndMouse"
                && name == "INPUT+_Anonymous_e__Union"
                && layout.variants[0].fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>()
                    == ["mi", "ki", "hi"]
        ));

        // Nested Enum (GdiplusStartupInputEx.Version) resolves cleanly as Enum, not Unknown.
        let gdi_startup = expect_struct("Windows.Win32.Graphics.GdiPlus", "GdiplusStartupInputEx");
        assert!(
            gdi_startup.fields.iter().any(|field| {
                matches!(
                    &field.typ.base,
                    RawBaseType::Named {
                        kind: RawNamedKind::Enum { .. },
                        ..
                    }
                )
            }) || index
                .nested(
                    index
                        .get("Windows.Win32.Graphics.GdiPlus", "GdiplusStartupInputEx")
                        .next()
                        .unwrap()
                )
                .any(|nested| {
                    nested.name() == "Version"
                        && nested.extends().is_some_and(|base| {
                            base.namespace() == "System" && base.name() == "Enum"
                        })
                })
        );
    }

    #[test]
    fn hfile_preserves_its_signed_i32_abi() {
        let Some(winmd) = configured_winmd() else {
            return;
        };
        let functions = parse_all_functions(&winmd).unwrap();
        let function = functions
            .iter()
            .find(|function| function.name == "_lopen")
            .expect("configured metadata contains _lopen");
        assert!(matches!(
            function.return_type,
            RawType {
                base: RawBaseType::Scalar(RawScalar::I32),
                pointer_depth: 0,
                ..
            }
        ));

        let config = functions
            .iter()
            .find(|function| function.name == "CM_Disable_DevNode")
            .expect("configured metadata contains CM_Disable_DevNode");
        assert_eq!(config.return_status, RawStatusSemantics::ZeroIsSuccess);

        let ldap = functions
            .iter()
            .find(|function| function.name == "LdapGetLastError")
            .expect("configured metadata contains LdapGetLastError");
        assert_eq!(ldap.calling_convention, RawCallingConvention::Cdecl);
        assert!(!ldap.variadic);
    }
}
