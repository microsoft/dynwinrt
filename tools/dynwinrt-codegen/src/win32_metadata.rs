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

#[derive(Debug, Clone, PartialEq, Eq)]
struct AssemblyIdentity {
    name: String,
    version: (u16, u16, u16, u16),
    culture: String,
    public_key: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AssemblyRefIdentity {
    name: String,
    version: (u16, u16, u16, u16),
    culture: String,
    flags: u32,
    public_key_or_token: Vec<u8>,
}

impl AssemblyRefIdentity {
    fn matches(&self, assembly: &AssemblyIdentity) -> bool {
        if self.name != assembly.name
            || self.version != assembly.version
            || self.culture != assembly.culture
        {
            return false;
        }
        match (
            self.public_key_or_token.is_empty(),
            assembly.public_key.is_empty(),
        ) {
            (true, true) => true,
            (true, false) | (false, true) => false,
            (false, false) => {
                // ECMA-335 II.23.1.2 AssemblyFlags.PublicKey = 0x0001:
                // PublicKeyOrToken contains the full unhashed public key.
                if (self.flags & 0x0001) != 0 {
                    self.public_key_or_token == assembly.public_key
                } else if self.public_key_or_token.len() == 8 {
                    ecma335_public_key_token(&assembly.public_key).as_slice()
                        == self.public_key_or_token.as_slice()
                } else {
                    false
                }
            }
        }
    }
}

/// Computes the 8-byte ECMA-335 II.22.5 public key token (the low 8 bytes of
/// SHA-1(public_key) in reversed byte order).
fn ecma335_public_key_token(public_key: &[u8]) -> [u8; 8] {
    let digest = sha1_digest(public_key);
    let mut token = [0u8; 8];
    for (index, slot) in token.iter_mut().enumerate() {
        *slot = digest[19 - index];
    }
    token
}

/// Minimal RFC 3174 SHA-1 used solely for ECMA-335 AssemblyRef public-key-token
/// verification.
fn sha1_digest(input: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9 + 63) & !63);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.chunks_exact(64) {
        for (index, word) in w.iter_mut().take(16).enumerate() {
            let offset = index * 4;
            *word = u32::from_be_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (index, &word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (index, word) in state.into_iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileMetadataInfo {
    modules: usize,
    module_refs: usize,
    typedefs: usize,
    typerefs: usize,
    typespecs: usize,
    nested_classes: usize,
    module_name: Option<String>,
    assembly: Option<AssemblyIdentity>,
    assembly_refs: Vec<AssemblyRefIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TerminalResolutionScope {
    SameFile(usize),
    AssemblyRef(AssemblyRefIdentity),
    Unverified,
}

pub(crate) struct MetadataContext {
    index: reader::Index,
    hashes: Vec<String>,
    files: Vec<FileMetadataInfo>,
    nested: HashMap<(usize, usize), Vec<usize>>,
    enclosing: HashMap<(usize, usize), usize>,
    type_hashes: RefCell<HashMap<(String, String), String>>,
}

pub(crate) fn validate_winmd_bytes(bytes: &[u8]) -> Result<(), String> {
    parse_pe_metadata_info(bytes).map(|_| ())
}

/// Validates PE section-backed CLR metadata directory bounds, stream headers,
/// and exact cumulative `#~` table extents before `windows-metadata` parses
/// the image, returning table counts and `Module`/`Assembly`/`AssemblyRef`
/// identity facts needed for exact nested-type resolution.
///
/// `windows-metadata 0.59.0`'s `reader::Index::new` reads `NestedClass` rows
/// from `TypeDef::TABLE` instead of `NestedClass::TABLE` and omits the 1-based
/// RID to 0-based row-index conversion, while `reader::File::new` panics on
/// `#-`, unknown streams, or unsupported table bits and does not retain
/// `Module`/`Assembly`/`AssemblyRef` names or verify cumulative `#~` table
/// extents.
fn parse_pe_metadata_info(bytes: &[u8]) -> Result<FileMetadataInfo, String> {
    let u16_at = |slice: &[u8], offset: usize| -> Option<u16> {
        let bytes = slice.get(offset..offset.checked_add(2)?)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    };
    let u32_at = |slice: &[u8], offset: usize| -> Option<u32> {
        let bytes = slice.get(offset..offset.checked_add(4)?)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let u64_at = |slice: &[u8], offset: usize| -> Option<u64> {
        let bytes = slice.get(offset..offset.checked_add(8)?)?;
        Some(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    };
    let read_index = |slice: &[u8], offset: usize, width: usize| -> Option<usize> {
        match width {
            2 => u16_at(slice, offset).map(usize::from),
            4 => u32_at(slice, offset).and_then(|v| usize::try_from(v).ok()),
            _ => None,
        }
    };
    let read_cstr = |heap: &[u8], offset: usize| -> Result<String, String> {
        let tail = heap
            .get(offset..)
            .ok_or_else(|| "win32.metadata: string heap index out of bounds".to_string())?;
        let nul = tail
            .iter()
            .position(|&byte| byte == 0)
            .ok_or_else(|| "win32.metadata: unterminated #Strings entry".to_string())?;
        std::str::from_utf8(&tail[..nul])
            .map(str::to_owned)
            .map_err(|_| "win32.metadata: invalid UTF-8 in #Strings entry".to_string())
    };
    fn blob_slice<'a>(heap: &'a [u8], offset: usize) -> Result<&'a [u8], String> {
        let tail = heap
            .get(offset..)
            .ok_or_else(|| "win32.metadata: #Blob heap index out of bounds".to_string())?;
        let &b0 = tail
            .first()
            .ok_or_else(|| "win32.metadata: truncated #Blob length".to_string())?;
        let (len, header_len) = if (b0 & 0x80) == 0 {
            (usize::from(b0), 1usize)
        } else if (b0 & 0xC0) == 0x80 {
            let &b1 = tail
                .get(1)
                .ok_or_else(|| "win32.metadata: truncated #Blob length".to_string())?;
            (((usize::from(b0 & 0x3F)) << 8) | usize::from(b1), 2usize)
        } else if (b0 & 0xE0) == 0xC0 {
            let slice = tail
                .get(1..4)
                .ok_or_else(|| "win32.metadata: truncated #Blob length".to_string())?;
            (
                ((usize::from(b0 & 0x1F)) << 24)
                    | (usize::from(slice[0]) << 16)
                    | (usize::from(slice[1]) << 8)
                    | usize::from(slice[2]),
                4usize,
            )
        } else {
            return Err("win32.metadata: invalid #Blob compressed length prefix".into());
        };
        let end = header_len
            .checked_add(len)
            .ok_or_else(|| "win32.metadata: #Blob entry length overflow".to_string())?;
        tail.get(header_len..end)
            .ok_or_else(|| "win32.metadata: #Blob entry extends beyond #Blob heap".to_string())
    }
    fn read_compressed_u32(bytes: &[u8], cursor: &mut usize) -> Result<usize, String> {
        let tail = bytes.get(*cursor..).ok_or_else(|| {
            "win32.metadata: truncated compressed uint in TypeSpec.Signature".to_string()
        })?;
        let &b0 = tail.first().ok_or_else(|| {
            "win32.metadata: truncated compressed uint in TypeSpec.Signature".to_string()
        })?;
        let (value, len) = if (b0 & 0x80) == 0 {
            (usize::from(b0), 1usize)
        } else if (b0 & 0xC0) == 0x80 {
            let &b1 = tail.get(1).ok_or_else(|| {
                "win32.metadata: truncated compressed uint in TypeSpec.Signature".to_string()
            })?;
            (((usize::from(b0 & 0x3F)) << 8) | usize::from(b1), 2usize)
        } else if (b0 & 0xE0) == 0xC0 {
            let slice = tail.get(1..4).ok_or_else(|| {
                "win32.metadata: truncated compressed uint in TypeSpec.Signature".to_string()
            })?;
            (
                ((usize::from(b0 & 0x1F)) << 24)
                    | (usize::from(slice[0]) << 16)
                    | (usize::from(slice[1]) << 8)
                    | usize::from(slice[2]),
                4usize,
            )
        } else {
            return Err(
                "win32.metadata: invalid compressed uint prefix in TypeSpec.Signature".into(),
            );
        };
        *cursor += len;
        Ok(value)
    }
    fn validate_type_def_or_ref(
        code: usize,
        row_counts: &[usize; 64],
        allow_type_spec: bool,
        context: &str,
    ) -> Result<(), String> {
        let tag = code & 0x3;
        let rid = code >> 2;
        let valid = match tag {
            0 => rid >= 1 && rid <= row_counts[0x02],
            1 => rid >= 1 && rid <= row_counts[0x01],
            2 if allow_type_spec => rid >= 1 && rid <= row_counts[0x1B],
            _ => false,
        };
        if !valid {
            return Err(format!(
                "win32.metadata: invalid {context} TypeDefOrRef coded index"
            ));
        }
        Ok(())
    }
    fn validate_type_code(
        bytes: &[u8],
        cursor: &mut usize,
        row_counts: &[usize; 64],
        depth: usize,
    ) -> Result<(), String> {
        if depth > 64 {
            return Err("win32.metadata: TypeSpec.Signature nesting exceeds maximum depth".into());
        }
        let &tag = bytes
            .get(*cursor)
            .ok_or_else(|| "win32.metadata: truncated TypeSpec.Signature".to_string())?;
        *cursor += 1;
        match tag {
            // VOID, BOOLEAN, CHAR, I1..R8, STRING, I, U, OBJECT, AttributeEnum (0x55)
            0x01..=0x0E | 0x18 | 0x19 | 0x1C | 0x55 => Ok(()),
            // VALUETYPE, CLASS
            0x11 | 0x12 => {
                let code = read_compressed_u32(bytes, cursor)?;
                validate_type_def_or_ref(code, row_counts, false, "TypeSpec.Signature")
            }
            // VAR (valid on generic TypeDef/InterfaceImpl TypeSpecs such as IVector<T> : IIterable<T>)
            0x13 => {
                let _ = read_compressed_u32(bytes, cursor)?;
                Ok(())
            }
            // ARRAY: element_type (read_type_signature), rank==1, num_sizes==1, size, num_lo_bounds<=1 (lo_bound==0)
            0x14 => {
                validate_type_signature(bytes, cursor, row_counts, depth + 1)?;
                let rank = read_compressed_u32(bytes, cursor)?;
                if rank != 1 {
                    return Err(format!(
                        "win32.metadata: unsupported ARRAY rank {rank} in TypeSpec.Signature"
                    ));
                }
                let num_sizes = read_compressed_u32(bytes, cursor)?;
                if num_sizes != 1 {
                    return Err(format!(
                        "win32.metadata: unsupported ARRAY num_sizes {num_sizes} in TypeSpec.Signature"
                    ));
                }
                let _size = read_compressed_u32(bytes, cursor)?;
                let num_lo_bounds = read_compressed_u32(bytes, cursor)?;
                if num_lo_bounds > 1 {
                    return Err(format!(
                        "win32.metadata: unsupported ARRAY num_lo_bounds {num_lo_bounds} in TypeSpec.Signature"
                    ));
                }
                if num_lo_bounds == 1 {
                    let lo_bound = read_compressed_u32(bytes, cursor)?;
                    if lo_bound != 0 {
                        return Err(format!(
                            "win32.metadata: unsupported ARRAY lo_bound {lo_bound} in TypeSpec.Signature"
                        ));
                    }
                }
                Ok(())
            }
            // GENERICINST: (VALUETYPE|CLASS) TypeDefOrRef(TypeDef|TypeRef) arg_count args (read_type_code)...
            0x15 => {
                let &kind = bytes.get(*cursor).ok_or_else(|| {
                    "win32.metadata: truncated GENERICINST in TypeSpec.Signature".to_string()
                })?;
                *cursor += 1;
                if !matches!(kind, 0x11 | 0x12) {
                    return Err(
                        "win32.metadata: invalid GENERICINST kind in TypeSpec.Signature".into(),
                    );
                }
                let code = read_compressed_u32(bytes, cursor)?;
                validate_type_def_or_ref(
                    code,
                    row_counts,
                    false,
                    "TypeSpec.Signature GENERICINST",
                )?;
                let arg_count = read_compressed_u32(bytes, cursor)?;
                for _ in 0..arg_count {
                    validate_type_code(bytes, cursor, row_counts, depth + 1)?;
                }
                Ok(())
            }
            other => Err(format!(
                "win32.metadata: unsupported element type 0x{other:02x} in TypeSpec.Signature"
            )),
        }
    }
    // Mirrors `windows_metadata::reader::Blob::read_type_signature` (used inside `ELEMENT_TYPE_ARRAY`).
    fn validate_type_signature(
        bytes: &[u8],
        cursor: &mut usize,
        row_counts: &[usize; 64],
        depth: usize,
    ) -> Result<(), String> {
        if depth > 64 {
            return Err("win32.metadata: TypeSpec.Signature nesting exceeds maximum depth".into());
        }
        while matches!(bytes.get(*cursor), Some(0x1F | 0x20)) {
            *cursor += 1;
            let code = read_compressed_u32(bytes, cursor)?;
            validate_type_def_or_ref(code, row_counts, false, "TypeSpec.Signature modifier")?;
        }
        if bytes.get(*cursor) == Some(&0x10) {
            *cursor += 1;
        }
        if bytes.get(*cursor) == Some(&0x01) {
            *cursor += 1;
            return Ok(());
        }
        if bytes.get(*cursor) == Some(&0x1D) {
            *cursor += 1;
        }
        while bytes.get(*cursor) == Some(&0x0F) {
            *cursor += 1;
        }
        validate_type_code(bytes, cursor, row_counts, depth + 1)
    }
    let read_blob = |heap: &[u8], offset: usize| -> Result<Vec<u8>, String> {
        blob_slice(heap, offset).map(<[u8]>::to_vec)
    };
    let err = |reason: &str| format!("win32.metadata: {reason}");

    // DOS header ("MZ") and PE signature ("PE\0\0").
    if u16_at(bytes, 0) != Some(0x5A4D) {
        return Err(err("missing DOS MZ signature"));
    }
    let pe_offset = u32_at(bytes, 0x3C)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| err("invalid PE header offset"))?;
    if u32_at(bytes, pe_offset) != Some(0x0000_4550) {
        return Err(err("missing PE signature"));
    }

    // COFF File Header.
    let coff_offset = pe_offset
        .checked_add(4)
        .ok_or_else(|| err("COFF header offset overflow"))?;
    let num_sections = u16_at(
        bytes,
        coff_offset
            .checked_add(2)
            .ok_or_else(|| err("COFF overflow"))?,
    )
    .map(usize::from)
    .ok_or_else(|| err("truncated COFF header"))?;
    let optional_header_size = u16_at(
        bytes,
        coff_offset
            .checked_add(16)
            .ok_or_else(|| err("COFF overflow"))?,
    )
    .map(usize::from)
    .ok_or_else(|| err("truncated COFF header"))?;
    let optional_offset = coff_offset
        .checked_add(20)
        .ok_or_else(|| err("optional header offset overflow"))?;

    // Optional Header: DataDirectory[14] is IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR.
    let (expected_opt_size, rva_count_offset, data_dir_offset) =
        match u16_at(bytes, optional_offset) {
            Some(0x010B) => (
                224usize,
                optional_offset
                    .checked_add(92)
                    .ok_or_else(|| err("optional header overflow"))?,
                optional_offset
                    .checked_add(96)
                    .ok_or_else(|| err("optional header overflow"))?,
            ),
            Some(0x020B) => (
                240usize,
                optional_offset
                    .checked_add(108)
                    .ok_or_else(|| err("optional header overflow"))?,
                optional_offset
                    .checked_add(112)
                    .ok_or_else(|| err("optional header overflow"))?,
            ),
            _ => return Err(err("unsupported PE optional header magic")),
        };
    if optional_header_size != expected_opt_size {
        return Err(err(
            "PE optional header size does not match PE32/PE32+ header",
        ));
    }
    if u32_at(bytes, rva_count_offset).unwrap_or(0) <= 14 {
        return Err(err("PE image lacks COM descriptor data directory"));
    }
    let com_dir_offset = data_dir_offset
        .checked_add(14 * 8)
        .ok_or_else(|| err("COM descriptor directory overflow"))?;
    let com_rva = u32_at(bytes, com_dir_offset).ok_or_else(|| err("truncated COM descriptor"))?;
    let com_size = u32_at(
        bytes,
        com_dir_offset
            .checked_add(4)
            .ok_or_else(|| err("COM overflow"))?,
    )
    .ok_or_else(|| err("truncated COM descriptor"))?;
    if com_rva == 0 || com_size < 72 {
        return Err(err("missing or truncated CLR COR20 header directory"));
    }

    let sections_offset = optional_offset
        .checked_add(optional_header_size)
        .ok_or_else(|| err("section table offset overflow"))?;
    let mut sections = Vec::with_capacity(num_sections);
    for index in 0..num_sections {
        let section = sections_offset
            .checked_add(
                index
                    .checked_mul(40)
                    .ok_or_else(|| err("section table overflow"))?,
            )
            .ok_or_else(|| err("section table overflow"))?;
        let virtual_size =
            u32_at(bytes, section + 8).ok_or_else(|| err("truncated section header"))?;
        let virtual_address =
            u32_at(bytes, section + 12).ok_or_else(|| err("truncated section header"))?;
        let raw_size =
            u32_at(bytes, section + 16).ok_or_else(|| err("truncated section header"))?;
        let raw_ptr = u32_at(bytes, section + 20).ok_or_else(|| err("truncated section header"))?;
        virtual_address
            .checked_add(virtual_size)
            .ok_or_else(|| err("section virtual range overflow"))?;
        sections.push((virtual_address, virtual_size, raw_size, raw_ptr));
    }

    // Match windows-metadata's exact section_from_rva rule: pick the first
    // section covering `rva` by `VirtualSize`, then require the full requested
    // range to stay within both `VirtualSize` and raw file-backed bounds.
    let rva_range_to_file_range = |rva: u32, len: u32| -> Option<(usize, usize)> {
        let &(va, virtual_size, raw_size, raw_ptr) = sections.iter().find(|&&(va, vs, _, _)| {
            vs > 0 && va.checked_add(vs).is_some_and(|end| rva >= va && rva < end)
        })?;
        let section_end = va.checked_add(virtual_size)?;
        let range_end = rva.checked_add(len)?;
        if range_end > section_end {
            return None;
        }
        let rel = rva - va;
        let rel_end = rel.checked_add(len)?;
        if rel_end > raw_size {
            return None;
        }
        let file_start = usize::try_from(raw_ptr.checked_add(rel)?).ok()?;
        let file_end = file_start.checked_add(usize::try_from(len).ok()?)?;
        (file_end <= bytes.len()).then_some((file_start, file_end))
    };

    // IMAGE_COR20_HEADER (cb == 72, MetaData RVA at +8, MetaData Size at +12).
    let (clr_start, clr_end) = rva_range_to_file_range(com_rva, 72)
        .ok_or_else(|| err("CLR COR20 header is out of section/file bounds"))?;
    let clr = &bytes[clr_start..clr_end];
    if u32_at(clr, 0) != Some(72) {
        return Err(err("invalid CLR COR20 header size"));
    }
    let metadata_rva = u32_at(clr, 8).ok_or_else(|| err("truncated CLR header"))?;
    let metadata_size = u32_at(clr, 12).ok_or_else(|| err("truncated CLR header"))?;
    if metadata_rva == 0 || metadata_size < 20 {
        return Err(err("missing or truncated CLR metadata directory"));
    }
    let (metadata_start, metadata_end) = rva_range_to_file_range(metadata_rva, metadata_size)
        .ok_or_else(|| err("CLR metadata directory exceeds section/file bounds"))?;
    let md = &bytes[metadata_start..metadata_end];

    // ECMA-335 BSJB metadata root header (bounded strictly within `md`).
    if u32_at(md, 0) != Some(0x424A_5342) {
        return Err(err("missing ECMA-335 BSJB metadata signature"));
    }
    let version_length = u32_at(md, 12)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| err("invalid metadata version length"))?;
    let flags_offset = 16usize
        .checked_add(version_length)
        .ok_or_else(|| err("metadata version length overflow"))?;
    let stream_count = u16_at(
        md,
        flags_offset
            .checked_add(2)
            .ok_or_else(|| err("metadata header overflow"))?,
    )
    .map(usize::from)
    .ok_or_else(|| err("truncated metadata stream count"))?;
    let mut cursor = flags_offset
        .checked_add(4)
        .ok_or_else(|| err("metadata header overflow"))?;

    let mut tables_stream: Option<(usize, usize)> = None;
    let mut strings_stream: Option<(usize, usize)> = None;
    let mut blobs_stream: Option<(usize, usize)> = None;
    for _ in 0..stream_count {
        let stream_offset = u32_at(md, cursor)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| err("truncated metadata stream header"))?;
        let stream_len = u32_at(
            md,
            cursor
                .checked_add(4)
                .ok_or_else(|| err("metadata stream header overflow"))?,
        )
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| err("truncated metadata stream header"))?;
        let name_start = cursor
            .checked_add(8)
            .ok_or_else(|| err("metadata stream header overflow"))?;
        let tail = md
            .get(name_start..)
            .ok_or_else(|| err("metadata stream name exceeds metadata directory"))?;
        let nul = tail
            .iter()
            .position(|&byte| byte == 0)
            .ok_or_else(|| err("unterminated metadata stream name"))?;
        let name = &tail[..nul];
        let stream_end = stream_offset
            .checked_add(stream_len)
            .ok_or_else(|| err("metadata stream extent overflow"))?;
        if stream_end > md.len() {
            return Err(err("metadata stream extends beyond CLR metadata directory"));
        }
        match name {
            b"#~" => {
                if tables_stream.replace((stream_offset, stream_len)).is_some() {
                    return Err(err("duplicate #~ metadata stream"));
                }
            }
            b"#-" => {
                return Err(err("uncompressed #- metadata stream is unsupported"));
            }
            b"#Strings" => {
                if strings_stream
                    .replace((stream_offset, stream_len))
                    .is_some()
                {
                    return Err(err("duplicate #Strings metadata stream"));
                }
            }
            b"#Blob" => {
                if blobs_stream.replace((stream_offset, stream_len)).is_some() {
                    return Err(err("duplicate #Blob metadata stream"));
                }
            }
            b"#GUID" | b"#US" => {}
            _ => {
                return Err(err("unsupported metadata stream name"));
            }
        }
        let aligned_name_len = nul
            .checked_add(4)
            .map(|value| value & !3)
            .ok_or_else(|| err("metadata stream name length overflow"))?;
        cursor = name_start
            .checked_add(aligned_name_len)
            .ok_or_else(|| err("metadata stream header cursor overflow"))?;
    }

    let (tables_offset, tables_len) =
        tables_stream.ok_or_else(|| err("missing #~ metadata table stream"))?;
    let tables = md
        .get(tables_offset..tables_offset + tables_len)
        .ok_or_else(|| err("#~ metadata stream out of bounds"))?;
    if tables.len() < 24 {
        return Err(err("truncated #~ metadata table header"));
    }
    let heap_sizes = tables[6];
    let string_index_size = if (heap_sizes & 1) == 1 { 4 } else { 2 };
    let guid_index_size = if ((heap_sizes >> 1) & 1) == 1 { 4 } else { 2 };
    let blob_index_size = if ((heap_sizes >> 2) & 1) == 1 { 4 } else { 2 };
    let valid_bits = u64_at(tables, 8).ok_or_else(|| err("truncated #~ valid bitmask"))?;
    let mut row_cursor = 24usize;
    let mut row_counts = [0usize; 64];
    for table_id in 0..64usize {
        if (valid_bits >> table_id) & 1 == 0 {
            continue;
        }
        if !matches!(
            table_id,
            0x00 | 0x01
                | 0x02
                | 0x04
                | 0x06
                | 0x08..=0x12
                | 0x14
                | 0x15
                | 0x17..=0x1D
                | 0x20..=0x2C
        ) {
            return Err(err("unsupported ECMA-335 table bit in #~ stream"));
        }
        let count = u32_at(tables, row_cursor)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| err("truncated #~ table row-count array"))?;
        row_cursor = row_cursor
            .checked_add(4)
            .ok_or_else(|| err("#~ table row-count cursor overflow"))?;
        row_counts[table_id] = count;
    }

    // Validate exact cumulative byte extents for all present #~ tables
    // (matching ECMA-335 II.22 and windows-metadata 0.59.0 reader::File::new).
    let idx = |table_id: usize| -> usize {
        if row_counts[table_id] < (1 << 16) {
            2
        } else {
            4
        }
    };
    let coded = |table_ids: &[usize], tag_bits: u32| -> usize {
        let limit = 1usize << (16 - tag_bits);
        if table_ids.iter().all(|&id| row_counts[id] < limit) {
            2
        } else {
            4
        }
    };

    let type_def_or_ref = coded(&[0x02, 0x01, 0x1B], 2);
    let has_constant = coded(&[0x04, 0x08, 0x17], 2);
    let has_field_marshal = coded(&[0x04, 0x08], 1);
    let has_decl_security = coded(&[0x02, 0x06, 0x20], 2);
    let member_ref_parent = coded(&[0x02, 0x01, 0x1A, 0x06, 0x1B], 3);
    let has_semantics = coded(&[0x14, 0x17], 1);
    let method_def_or_ref = coded(&[0x06, 0x0A], 1);
    let member_forwarded = coded(&[0x04, 0x06], 1);
    let implementation = coded(&[0x26, 0x23, 0x27], 2);
    let custom_attribute_type = coded(&[0x06, 0x0A], 3);
    let resolution_scope = coded(&[0x00, 0x1A, 0x23, 0x01], 2);
    let type_or_method_def = coded(&[0x02, 0x06], 1);
    let has_custom_attribute = coded(
        &[
            0x06, 0x04, 0x01, 0x02, 0x08, 0x09, 0x0A, 0x00, 0x17, 0x14, 0x11, 0x1A, 0x1B, 0x20,
            0x23, 0x26, 0x27, 0x28, 0x2A, 0x2C, 0x2B,
        ],
        5,
    );

    let table_specs: [(usize, usize); 38] = [
        (0x00, 2 + string_index_size + 3 * guid_index_size), // Module
        (0x01, resolution_scope + 2 * string_index_size),    // TypeRef
        (
            0x02,
            4 + 2 * string_index_size + type_def_or_ref + idx(0x04) + idx(0x06),
        ), // TypeDef
        (0x04, 2 + string_index_size + blob_index_size),     // Field
        (
            0x06,
            4 + 2 + 2 + string_index_size + blob_index_size + idx(0x08),
        ), // MethodDef
        (0x08, 2 + 2 + string_index_size),                   // MethodParam
        (0x09, idx(0x02) + type_def_or_ref),                 // InterfaceImpl
        (
            0x0A,
            member_ref_parent + string_index_size + blob_index_size,
        ), // MemberRef
        (0x0B, 2 + has_constant + blob_index_size),          // Constant
        (
            0x0C,
            has_custom_attribute + custom_attribute_type + blob_index_size,
        ), // Attribute
        (0x0D, has_field_marshal + blob_index_size),         // FieldMarshal
        (0x0E, 2 + has_decl_security + blob_index_size),     // DeclSecurity
        (0x0F, 2 + 4 + idx(0x02)),                           // ClassLayout
        (0x10, 4 + idx(0x04)),                               // FieldLayout
        (0x11, blob_index_size),                             // StandAloneSig
        (0x12, idx(0x02) + idx(0x14)),                       // EventMap
        (0x14, 2 + string_index_size + type_def_or_ref),     // Event
        (0x15, idx(0x02) + idx(0x17)),                       // PropertyMap
        (0x17, 2 + string_index_size + blob_index_size),     // Property
        (0x18, 2 + idx(0x06) + has_semantics),               // MethodSemantics
        (0x19, idx(0x02) + 2 * method_def_or_ref),           // MethodImpl
        (0x1A, string_index_size),                           // ModuleRef
        (0x1B, blob_index_size),                             // TypeSpec
        (0x1C, 2 + member_forwarded + string_index_size + idx(0x1A)), // ImplMap
        (0x1D, 4 + idx(0x04)),                               // FieldRVA
        (0x20, 4 + 8 + 4 + blob_index_size + 2 * string_index_size), // Assembly
        (0x21, 4),                                           // AssemblyProcessor
        (0x22, 12),                                          // AssemblyOS
        (
            0x23,
            8 + 4 + blob_index_size + 2 * string_index_size + blob_index_size,
        ), // AssemblyRef
        (0x24, 4 + idx(0x23)),                               // AssemblyRefProcessor
        (0x25, 12 + idx(0x23)),                              // AssemblyRefOS
        (0x26, 4 + string_index_size + blob_index_size),     // File
        (0x27, 4 + 4 + 2 * string_index_size + implementation), // ExportedType
        (0x28, 4 + 4 + string_index_size + implementation),  // ManifestResource
        (0x29, 2 * idx(0x02)),                               // NestedClass
        (0x2A, 2 + 2 + type_or_method_def + string_index_size), // GenericParam
        (0x2B, method_def_or_ref + blob_index_size),         // MethodSpec
        (0x2C, idx(0x2A) + type_def_or_ref),                 // GenericParamConstraint
    ];

    let mut table_cursor = row_cursor;
    let mut module_table: Option<(usize, usize)> = None;
    let mut type_ref_table: Option<(usize, usize)> = None;
    let mut type_def_table: Option<(usize, usize)> = None;
    let mut field_table: Option<(usize, usize)> = None;
    let mut method_def_table: Option<(usize, usize)> = None;
    let mut interface_impl_table: Option<(usize, usize)> = None;
    let mut member_ref_table: Option<(usize, usize)> = None;
    let mut constant_table: Option<(usize, usize)> = None;
    let mut custom_attribute_table: Option<(usize, usize)> = None;
    let mut module_ref_table: Option<(usize, usize)> = None;
    let mut type_spec_table: Option<(usize, usize)> = None;
    let mut assembly_table: Option<(usize, usize)> = None;
    let mut assembly_ref_table: Option<(usize, usize)> = None;
    for (table_id, row_width) in table_specs {
        let count = row_counts[table_id];
        if count == 0 {
            continue;
        }
        let byte_len = count
            .checked_mul(row_width)
            .ok_or_else(|| err("#~ table byte length overflow"))?;
        let table_end = table_cursor
            .checked_add(byte_len)
            .ok_or_else(|| err("#~ table extent overflow"))?;
        if table_end > tables.len() {
            return Err(format!(
                "win32.metadata: truncated #~ table 0x{table_id:02x} (need {table_end} bytes, stream has {})",
                tables.len()
            ));
        }
        match table_id {
            0x00 => module_table = Some((table_cursor, row_width)),
            0x01 => type_ref_table = Some((table_cursor, row_width)),
            0x02 => type_def_table = Some((table_cursor, row_width)),
            0x04 => field_table = Some((table_cursor, row_width)),
            0x06 => method_def_table = Some((table_cursor, row_width)),
            0x09 => interface_impl_table = Some((table_cursor, row_width)),
            0x0A => member_ref_table = Some((table_cursor, row_width)),
            0x0B => constant_table = Some((table_cursor, row_width)),
            0x0C => custom_attribute_table = Some((table_cursor, row_width)),
            0x1A => module_ref_table = Some((table_cursor, row_width)),
            0x1B => type_spec_table = Some((table_cursor, row_width)),
            0x20 => assembly_table = Some((table_cursor, row_width)),
            0x23 => assembly_ref_table = Some((table_cursor, row_width)),
            _ => {}
        }
        table_cursor = table_end;
    }

    let strings_heap = match strings_stream {
        Some((off, len)) => {
            let slice = md
                .get(off..off + len)
                .ok_or_else(|| err("#Strings stream out of bounds"))?;
            if slice.first() != Some(&0) || slice.last() != Some(&0) {
                return Err(err("#Strings heap must begin and end with a NUL byte"));
            }
            Some(slice)
        }
        None => None,
    };
    let has_string_tables = [
        0x00, 0x01, 0x02, 0x04, 0x06, 0x08, 0x0A, 0x14, 0x17, 0x1A, 0x1C, 0x20, 0x23, 0x26, 0x27,
        0x28, 0x2A,
    ]
    .iter()
    .any(|&id| row_counts[id] > 0);
    if has_string_tables && strings_heap.is_none() {
        return Err(err("missing #Strings metadata stream"));
    }
    let blobs_heap = match blobs_stream {
        Some((off, len)) => {
            let slice = md
                .get(off..off + len)
                .ok_or_else(|| err("#Blob stream out of bounds"))?;
            Some(slice)
        }
        None => None,
    };
    let has_blob_tables = [
        0x04, 0x06, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x11, 0x17, 0x1B, 0x20, 0x23, 0x26, 0x2B,
    ]
    .iter()
    .any(|&id| row_counts[id] > 0);
    if has_blob_tables {
        let Some(slice) = blobs_heap else {
            return Err(err("missing #Blob metadata stream"));
        };
        if slice.is_empty() {
            return Err(err("empty #Blob metadata stream"));
        }
    }

    // Validate all TypeDef, TypeRef, and ModuleRef #Strings offsets up front so
    // `windows_metadata::reader::Index::new` and later `str()` lookups cannot
    // panic on out-of-bounds or non-UTF-8 string heap entries.
    if let (Some((offset, width)), Some(heap)) = (type_def_table, strings_heap) {
        for row in 0..row_counts[0x02] {
            let row_offset = offset + row * width;
            let name_idx = read_index(tables, row_offset + 4, string_index_size)
                .ok_or_else(|| err("truncated TypeDef.TypeName index"))?;
            let ns_idx = read_index(
                tables,
                row_offset + 4 + string_index_size,
                string_index_size,
            )
            .ok_or_else(|| err("truncated TypeDef.TypeNamespace index"))?;
            let _ = read_cstr(heap, name_idx)?;
            let _ = read_cstr(heap, ns_idx)?;
        }
    }
    if let (Some((offset, width)), Some(heap)) = (type_ref_table, strings_heap) {
        for row in 0..row_counts[0x01] {
            let row_offset = offset + row * width;
            let name_idx = read_index(tables, row_offset + resolution_scope, string_index_size)
                .ok_or_else(|| err("truncated TypeRef.TypeName index"))?;
            let ns_idx = read_index(
                tables,
                row_offset + resolution_scope + string_index_size,
                string_index_size,
            )
            .ok_or_else(|| err("truncated TypeRef.TypeNamespace index"))?;
            let _ = read_cstr(heap, name_idx)?;
            let _ = read_cstr(heap, ns_idx)?;
        }
    }
    if let (Some((offset, width)), Some(heap)) = (module_ref_table, strings_heap) {
        for row in 0..row_counts[0x1A] {
            let row_offset = offset + row * width;
            let name_idx = read_index(tables, row_offset, string_index_size)
                .ok_or_else(|| err("truncated ModuleRef.Name index"))?;
            let _ = read_cstr(heap, name_idx)?;
        }
    }

    // Validate all Field, MethodDef, MemberRef, Constant, CustomAttribute, and
    // TypeSpec #Strings/#Blob entries up front so `windows_metadata::File::blob()`
    // and `Attribute::ctor()` cannot panic on out-of-bounds offsets, reserved
    // compressed-length prefixes (0xE0..=0xFF), truncated lengths, or payloads
    // extending past the #Blob stream.
    if let (Some((offset, width)), Some(strings), Some(blobs)) =
        (field_table, strings_heap, blobs_heap)
    {
        for row in 0..row_counts[0x04] {
            let row_offset = offset + row * width;
            let name_idx = read_index(tables, row_offset + 2, string_index_size)
                .ok_or_else(|| err("truncated Field.Name index"))?;
            let sig_idx = read_index(tables, row_offset + 2 + string_index_size, blob_index_size)
                .ok_or_else(|| err("truncated Field.Signature index"))?;
            let _ = read_cstr(strings, name_idx)?;
            let _ = blob_slice(blobs, sig_idx)?;
        }
    }
    if let (Some((offset, width)), Some(strings), Some(blobs)) =
        (method_def_table, strings_heap, blobs_heap)
    {
        for row in 0..row_counts[0x06] {
            let row_offset = offset + row * width;
            let name_idx = read_index(tables, row_offset + 8, string_index_size)
                .ok_or_else(|| err("truncated MethodDef.Name index"))?;
            let sig_idx = read_index(tables, row_offset + 8 + string_index_size, blob_index_size)
                .ok_or_else(|| err("truncated MethodDef.Signature index"))?;
            let _ = read_cstr(strings, name_idx)?;
            let _ = blob_slice(blobs, sig_idx)?;
        }
    }
    if let (Some((offset, width)), Some(strings), Some(blobs)) =
        (member_ref_table, strings_heap, blobs_heap)
    {
        for row in 0..row_counts[0x0A] {
            let row_offset = offset + row * width;
            let name_idx = read_index(tables, row_offset + member_ref_parent, string_index_size)
                .ok_or_else(|| err("truncated MemberRef.Name index"))?;
            let sig_idx = read_index(
                tables,
                row_offset + member_ref_parent + string_index_size,
                blob_index_size,
            )
            .ok_or_else(|| err("truncated MemberRef.Signature index"))?;
            let _ = read_cstr(strings, name_idx)?;
            let _ = blob_slice(blobs, sig_idx)?;
        }
    }
    if let (Some((offset, width)), Some(blobs)) = (constant_table, blobs_heap) {
        for row in 0..row_counts[0x0B] {
            let row_offset = offset + row * width;
            let value_idx = read_index(tables, row_offset + 2 + has_constant, blob_index_size)
                .ok_or_else(|| err("truncated Constant.Value index"))?;
            let _ = blob_slice(blobs, value_idx)?;
        }
    }
    if let (Some((offset, width)), Some(blobs)) = (custom_attribute_table, blobs_heap) {
        for row in 0..row_counts[0x0C] {
            let row_offset = offset + row * width;
            let ctor_code = read_index(
                tables,
                row_offset + has_custom_attribute,
                custom_attribute_type,
            )
            .ok_or_else(|| err("truncated CustomAttribute.Type coded index"))?;
            let ctor_tag = ctor_code & 0x7;
            let ctor_rid = ctor_code >> 3;
            let ctor_valid = match ctor_tag {
                2 => ctor_rid >= 1 && ctor_rid <= row_counts[0x06],
                3 => ctor_rid >= 1 && ctor_rid <= row_counts[0x0A],
                _ => false,
            };
            if !ctor_valid {
                return Err(err("invalid CustomAttribute.Type coded index"));
            }
            let value_idx = read_index(
                tables,
                row_offset + has_custom_attribute + custom_attribute_type,
                blob_index_size,
            )
            .ok_or_else(|| err("truncated CustomAttribute.Value index"))?;
            let _ = blob_slice(blobs, value_idx)?;
        }
    }
    if let Some((offset, width)) = interface_impl_table {
        let class_idx_size = idx(0x02);
        for row in 0..row_counts[0x09] {
            let row_offset = offset + row * width;
            let class_rid = read_index(tables, row_offset, class_idx_size)
                .ok_or_else(|| err("truncated InterfaceImpl.Class index"))?;
            if class_rid < 1 || class_rid > row_counts[0x02] {
                return Err(err("invalid InterfaceImpl.Class index"));
            }
            let iface_code = read_index(tables, row_offset + class_idx_size, type_def_or_ref)
                .ok_or_else(|| err("truncated InterfaceImpl.Interface coded index"))?;
            validate_type_def_or_ref(iface_code, &row_counts, true, "InterfaceImpl.Interface")?;
        }
    }
    if let (Some((offset, width)), Some(blobs)) = (type_spec_table, blobs_heap) {
        for row in 0..row_counts[0x1B] {
            let row_offset = offset + row * width;
            let sig_idx = read_index(tables, row_offset, blob_index_size)
                .ok_or_else(|| err("truncated TypeSpec.Signature index"))?;
            let sig_bytes = blob_slice(blobs, sig_idx)?;
            if sig_bytes.is_empty() {
                return Err(err("empty TypeSpec.Signature blob"));
            }
            let mut cursor = 0usize;
            validate_type_code(sig_bytes, &mut cursor, &row_counts, 0)?;
            if cursor != sig_bytes.len() {
                return Err(err("trailing bytes in TypeSpec.Signature blob"));
            }
        }
    }

    let module_name = if let (Some((offset, _)), Some(heap)) = (module_table, strings_heap) {
        let name_idx = read_index(tables, offset + 2, string_index_size)
            .ok_or_else(|| err("truncated Module.Name index"))?;
        let name = read_cstr(heap, name_idx)?;
        (!name.is_empty()).then_some(name)
    } else {
        None
    };

    let assembly = if let (Some((offset, _)), Some(strings), Some(blobs)) =
        (assembly_table, strings_heap, blobs_heap)
    {
        let major = u16_at(tables, offset + 4).ok_or_else(|| err("truncated Assembly version"))?;
        let minor = u16_at(tables, offset + 6).ok_or_else(|| err("truncated Assembly version"))?;
        let build = u16_at(tables, offset + 8).ok_or_else(|| err("truncated Assembly version"))?;
        let revision =
            u16_at(tables, offset + 10).ok_or_else(|| err("truncated Assembly version"))?;
        let pk_idx = read_index(tables, offset + 16, blob_index_size)
            .ok_or_else(|| err("truncated Assembly.PublicKey index"))?;
        let name_idx = read_index(tables, offset + 16 + blob_index_size, string_index_size)
            .ok_or_else(|| err("truncated Assembly.Name index"))?;
        let culture_idx = read_index(
            tables,
            offset + 16 + blob_index_size + string_index_size,
            string_index_size,
        )
        .ok_or_else(|| err("truncated Assembly.Culture index"))?;
        let public_key = read_blob(blobs, pk_idx)?;
        let name = read_cstr(strings, name_idx)?;
        let culture = read_cstr(strings, culture_idx)?;
        (!name.is_empty()).then_some(AssemblyIdentity {
            name,
            version: (major, minor, build, revision),
            culture,
            public_key,
        })
    } else {
        None
    };

    let mut assembly_refs = Vec::with_capacity(row_counts[0x23]);
    if let (Some((offset, width)), Some(strings), Some(blobs)) =
        (assembly_ref_table, strings_heap, blobs_heap)
    {
        for row in 0..row_counts[0x23] {
            let row_offset = offset + row * width;
            let major =
                u16_at(tables, row_offset).ok_or_else(|| err("truncated AssemblyRef version"))?;
            let minor = u16_at(tables, row_offset + 2)
                .ok_or_else(|| err("truncated AssemblyRef version"))?;
            let build = u16_at(tables, row_offset + 4)
                .ok_or_else(|| err("truncated AssemblyRef version"))?;
            let revision = u16_at(tables, row_offset + 6)
                .ok_or_else(|| err("truncated AssemblyRef version"))?;
            let flags =
                u32_at(tables, row_offset + 8).ok_or_else(|| err("truncated AssemblyRef flags"))?;
            let pk_idx = read_index(tables, row_offset + 12, blob_index_size)
                .ok_or_else(|| err("truncated AssemblyRef.PublicKeyOrToken index"))?;
            let name_idx = read_index(tables, row_offset + 12 + blob_index_size, string_index_size)
                .ok_or_else(|| err("truncated AssemblyRef.Name index"))?;
            let culture_idx = read_index(
                tables,
                row_offset + 12 + blob_index_size + string_index_size,
                string_index_size,
            )
            .ok_or_else(|| err("truncated AssemblyRef.Culture index"))?;
            let public_key_or_token = read_blob(blobs, pk_idx)?;
            let name = read_cstr(strings, name_idx)?;
            let culture = read_cstr(strings, culture_idx)?;
            assembly_refs.push(AssemblyRefIdentity {
                name,
                version: (major, minor, build, revision),
                culture,
                flags,
                public_key_or_token,
            });
        }
    }

    Ok(FileMetadataInfo {
        modules: row_counts[0x00],
        module_refs: row_counts[0x1A],
        typedefs: row_counts[0x02],
        typerefs: row_counts[0x01],
        typespecs: row_counts[0x1B],
        nested_classes: row_counts[0x29],
        module_name,
        assembly,
        assembly_refs,
    })
}

fn read_metadata_files(paths: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut raw_files = Vec::new();
    for path in paths.split(';').filter(|path| !path.is_empty()) {
        let bytes =
            std::fs::read(path).map_err(|error| format!("win32.metadata: {path}: {error}"))?;
        raw_files.push((path.to_string(), bytes));
    }
    if raw_files.is_empty() {
        return Err("win32.metadata: no files supplied".into());
    }
    Ok(raw_files)
}

fn load_validated_index(
    raw_files: Vec<(String, Vec<u8>)>,
    compute_hashes: bool,
) -> Result<(reader::Index, Vec<String>, Vec<FileMetadataInfo>), String> {
    if raw_files.is_empty() {
        return Err("win32.metadata: no files supplied".into());
    }
    let mut hashes = Vec::with_capacity(if compute_hashes { raw_files.len() } else { 0 });
    let mut infos = Vec::with_capacity(raw_files.len());
    let mut files = Vec::with_capacity(raw_files.len());
    for (label, bytes) in raw_files {
        let info = parse_pe_metadata_info(&bytes)
            .map_err(|reason| format!("win32.metadata: invalid file {label}: {reason}"))?;
        if compute_hashes {
            hashes.push(win32_contracts::sha256(&bytes));
        }
        files.push(
            reader::File::new(bytes)
                .ok_or_else(|| format!("win32.metadata: invalid file {label}"))?,
        );
        infos.push(info);
    }
    Ok((reader::Index::new(files), hashes, infos))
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
            let (index, _, _) = load_validated_index(read_metadata_files(self.paths)?, false)?;
            self.index = Some(index);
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
    #[cfg(test)]
    fn from_bytes(raw_files: Vec<Vec<u8>>) -> Result<Self, String> {
        let labeled = raw_files
            .into_iter()
            .enumerate()
            .map(|(index, bytes)| (format!("<memory:{index}>"), bytes))
            .collect();
        let (index, hashes, files) = load_validated_index(labeled, true)?;
        Self::build(index, hashes, files)
    }

    pub(crate) fn load(paths: &str) -> Result<Self, String> {
        let (index, hashes, files) = load_validated_index(read_metadata_files(paths)?, true)?;
        Self::build(index, hashes, files)
    }

    fn build(
        index: reader::Index,
        hashes: Vec<String>,
        files: Vec<FileMetadataInfo>,
    ) -> Result<Self, String> {
        let mut nested = HashMap::<(usize, usize), Vec<usize>>::new();
        let mut enclosing = HashMap::<(usize, usize), usize>::new();
        for (file_pos, info) in files.iter().enumerate() {
            for row_pos in 0..info.nested_classes {
                let entry = reader::NestedClass::from_row(reader::Row {
                    index: &index,
                    file: file_pos,
                    pos: row_pos,
                });
                let inner_rid = entry.usize(0);
                let outer_rid = entry.usize(1);
                if inner_rid == 0
                    || inner_rid > info.typedefs
                    || outer_rid == 0
                    || outer_rid > info.typedefs
                {
                    return Err(format!(
                        "win32.metadata: malformed NestedClass row {row_pos} in file {file_pos} (inner={inner_rid}, outer={outer_rid}, typedefs={})",
                        info.typedefs
                    ));
                }
                let inner_pos = inner_rid - 1;
                let outer_pos = outer_rid - 1;
                if inner_pos == outer_pos {
                    return Err(format!(
                        "win32.metadata: self-enclosing NestedClass row {row_pos} in file {file_pos}"
                    ));
                }
                if enclosing.insert((file_pos, inner_pos), outer_pos).is_some() {
                    return Err(format!(
                        "win32.metadata: duplicate NestedClass entry for TypeDef row {inner_pos} in file {file_pos}"
                    ));
                }
                nested
                    .entry((file_pos, outer_pos))
                    .or_default()
                    .push(inner_pos);
            }
        }
        // Reject cycles in the NestedClass enclosing graph up front.
        for &(file_pos, start_pos) in enclosing.keys() {
            let mut visited = HashSet::from([start_pos]);
            let mut current = start_pos;
            while let Some(&parent) = enclosing.get(&(file_pos, current)) {
                if !visited.insert(parent) {
                    return Err(format!(
                        "win32.metadata: cyclic NestedClass hierarchy in file {file_pos}"
                    ));
                }
                current = parent;
            }
        }
        Ok(Self {
            index,
            hashes,
            files,
            nested,
            enclosing,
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

    /// Returns the full `[root, ..., target]` enclosing chain when `target` is
    /// recorded in `NestedClass::TABLE`, or `None` for a top-level `TypeDef`.
    fn enclosing_chain_of<'a>(
        &'a self,
        target: reader::TypeDef<'a>,
    ) -> Option<Vec<reader::TypeDef<'a>>> {
        let row = target.to_row();
        self.enclosing.get(&(row.file, row.pos))?;
        let mut chain = vec![target];
        let mut current = row.pos;
        while let Some(&parent) = self.enclosing.get(&(row.file, current)) {
            chain.push(reader::TypeDef::from_row(reader::Row {
                index: &self.index,
                file: row.file,
                pos: parent,
            }));
            current = parent;
        }
        chain.reverse();
        Some(chain)
    }

    fn decode_type_def_or_ref<'a>(
        &'a self,
        file_pos: usize,
        coded: usize,
    ) -> Result<reader::TypeDefOrRef<'a>, String> {
        let info = self
            .files
            .get(file_pos)
            .ok_or_else(|| "win32.metadata: invalid metadata file index".to_string())?;
        let tag = coded & 0b11;
        let rid = coded >> 2;
        if rid == 0 {
            return Err("win32.metadata: zero TypeDefOrRef RID in signature".into());
        }
        let pos = rid - 1;
        let row = reader::Row {
            index: &self.index,
            file: file_pos,
            pos,
        };
        match tag {
            0 if pos < info.typedefs => Ok(reader::TypeDefOrRef::TypeDef(
                reader::TypeDef::from_row(row),
            )),
            1 if pos < info.typerefs => Ok(reader::TypeDefOrRef::TypeRef(
                reader::TypeRef::from_row(row),
            )),
            2 if pos < info.typespecs => Ok(reader::TypeDefOrRef::TypeSpec(
                reader::TypeSpec::from_row(row),
            )),
            _ => Err(format!(
                "win32.metadata: out-of-range TypeDefOrRef token 0x{coded:x}"
            )),
        }
    }

    /// Walks a `TypeRef`'s `ResolutionScope::TypeRef` chain from outermost
    /// enclosing type to `leaf`, returning `(terminal_scope, [outer, ..., leaf])`.
    fn type_ref_chain<'a>(
        &'a self,
        leaf: reader::TypeRef<'a>,
    ) -> Result<(TerminalResolutionScope, Vec<reader::TypeRef<'a>>), String> {
        let file_pos = leaf.to_row().file;
        let info = self
            .files
            .get(file_pos)
            .ok_or_else(|| "win32.metadata: invalid metadata file index".to_string())?;
        let mut chain = vec![leaf];
        let mut visited = HashSet::from([leaf.pos()]);
        let mut current = leaf;
        let terminal_scope = loop {
            let scope_code = current.usize(0);
            if scope_code == 0 {
                break TerminalResolutionScope::Unverified;
            }
            let tag = scope_code & 0b11;
            let rid = scope_code >> 2;
            match tag {
                0 => {
                    // ResolutionScope::Module -> root TypeDef must live in this exact .winmd file.
                    if rid == 0 || rid > info.modules {
                        return Err(format!(
                            "win32.metadata: malformed Module ResolutionScope RID {rid}"
                        ));
                    }
                    break TerminalResolutionScope::SameFile(file_pos);
                }
                1 => {
                    // ResolutionScope::ModuleRef -> WinMD files are single-module assemblies;
                    // only accept a ModuleRef naming this exact file's own Module.Name and
                    // fail closed on cross-file ModuleRef scopes.
                    if rid == 0 || rid > info.module_refs {
                        return Err(format!(
                            "win32.metadata: malformed ModuleRef ResolutionScope RID {rid}"
                        ));
                    }
                    let module_ref = reader::ModuleRef::from_row(reader::Row {
                        index: &self.index,
                        file: file_pos,
                        pos: rid - 1,
                    });
                    let name = module_ref.name();
                    if !name.is_empty() && info.module_name.as_deref() == Some(name) {
                        break TerminalResolutionScope::SameFile(file_pos);
                    }
                    break TerminalResolutionScope::Unverified;
                }
                2 => {
                    // ResolutionScope::AssemblyRef -> root TypeDef must live in a loaded .winmd
                    // whose Assembly identity (name, version, culture, public key/token) matches.
                    let Some(identity) = rid
                        .checked_sub(1)
                        .and_then(|pos| info.assembly_refs.get(pos))
                    else {
                        return Err(format!(
                            "win32.metadata: malformed AssemblyRef ResolutionScope RID {rid}"
                        ));
                    };
                    if identity.name.is_empty() {
                        break TerminalResolutionScope::Unverified;
                    }
                    break TerminalResolutionScope::AssemblyRef(identity.clone());
                }
                3 => {
                    if rid == 0 || rid > info.typerefs {
                        return Err(format!(
                            "win32.metadata: malformed TypeRef ResolutionScope RID {rid}"
                        ));
                    }
                    let parent_pos = rid - 1;
                    if !visited.insert(parent_pos) {
                        return Err("win32.metadata: cyclic TypeRef ResolutionScope chain".into());
                    }
                    let parent = reader::TypeRef::from_row(reader::Row {
                        index: &self.index,
                        file: file_pos,
                        pos: parent_pos,
                    });
                    chain.push(parent);
                    current = parent;
                }
                _ => unreachable!("2-bit ResolutionScope tag"),
            }
        };
        chain.reverse();
        Ok((terminal_scope, chain))
    }

    fn file_matches_scope(&self, file_pos: usize, scope: &TerminalResolutionScope) -> bool {
        let Some(info) = self.files.get(file_pos) else {
            return false;
        };
        match scope {
            TerminalResolutionScope::SameFile(expected) => file_pos == *expected,
            TerminalResolutionScope::AssemblyRef(expected) => info
                .assembly
                .as_ref()
                .is_some_and(|assembly| expected.matches(assembly)),
            TerminalResolutionScope::Unverified => false,
        }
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
    pub const fn all() -> Self {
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
    OpaquePointerHandle,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawHandleConstant {
    Signed(i64),
    Unsigned(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawConstantValue {
    Bool(bool),
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Isize(i64),
    Usize(u64),
    F32Bits(u32),
    F64Bits(u64),
    String(String),
    Handle {
        namespace: String,
        name: String,
        value: RawHandleConstant,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawConstant {
    pub name: String,
    pub value: RawConstantValue,
    pub architectures: RawArchitectures,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawApis {
    pub namespace: String,
    pub class_name: String,
    pub functions: Vec<RawFunction>,
    pub constants: Vec<RawConstant>,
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
    parse_apis_with_context(&index, namespace, class_name)
}

pub(crate) fn parse_apis_with_context(
    index: &MetadataContext,
    namespace: &str,
    class_name: &str,
) -> Option<RawApis> {
    let definition = index.get(namespace, class_name).next()?;
    let functions = definition
        .methods()
        .filter_map(|method| parse_function(index, namespace, class_name, &method))
        .collect::<Vec<_>>();
    let constants = parse_container_constants(index, &definition);
    (!functions.is_empty()).then(|| RawApis {
        namespace: namespace.to_string(),
        class_name: class_name.to_string(),
        functions,
        constants,
    })
}

pub fn parse_all_apis(winmd_paths: &str) -> Option<Vec<RawApis>> {
    let index = MetadataContext::load(winmd_paths).ok()?;
    let mut containers = std::collections::BTreeMap::<(String, String), RawApis>::new();
    for definition in index.all() {
        let namespace = definition.namespace().to_string();
        let container = definition.name().to_string();
        let functions = definition
            .methods()
            .filter_map(|method| parse_function(&index, &namespace, &container, &method))
            .collect::<Vec<_>>();
        if functions.is_empty() {
            continue;
        }
        let constants = parse_container_constants(&index, &definition);
        let entry = containers
            .entry((namespace.clone(), container.clone()))
            .or_insert_with(|| RawApis {
                namespace,
                class_name: container,
                functions: Vec::new(),
                constants: Vec::new(),
            });
        entry.functions.extend(functions);
        entry.constants.extend(constants);
    }
    Some(containers.into_values().collect())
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

fn parse_container_constants(
    index: &MetadataContext,
    definition: &reader::TypeDef,
) -> Vec<RawConstant> {
    let mut raw = Vec::new();
    for field in definition.fields() {
        if let Some(constant) = parse_constant_field(index, &field) {
            raw.push(constant);
        }
    }
    // Deduplicate identical constants across architecture variants and fail closed
    // (drop the name completely) if two x64/arm64-applicable entries disagree.
    let mut by_name = std::collections::BTreeMap::<String, Option<RawConstant>>::new();
    for constant in raw {
        if !constant.architectures.x64 || !constant.architectures.arm64 {
            continue;
        }
        match by_name.get_mut(&constant.name) {
            None => {
                by_name.insert(constant.name.clone(), Some(constant));
            }
            Some(slot) => {
                if let Some(existing) = slot.as_ref()
                    && existing.value != constant.value
                {
                    *slot = None;
                }
            }
        }
    }
    by_name.into_values().flatten().collect()
}

fn parse_constant_field(index: &MetadataContext, field: &reader::Field) -> Option<RawConstant> {
    let flags = field.flags();
    if !flags.contains(windows_metadata::FieldAttributes::Public)
        || !flags.contains(windows_metadata::FieldAttributes::Static)
    {
        return None;
    }
    let name = field.name();
    if name.is_empty() || name == "value__" {
        return None;
    }
    let arch = architectures(field);
    if !arch.x64 || !arch.arm64 {
        return None;
    }

    if let Some(constant) = field.constant() {
        let value = parse_ecma_constant(index, field, &constant)?;
        return Some(RawConstant {
            name: name.to_string(),
            value,
            architectures: arch,
        });
    }

    if let Some(attribute) = field.find_attribute("ConstantAttribute") {
        let bytes = drain_blob(attribute.blob(2));
        let raw_text = decode_constant_attribute_blob(&bytes)?;
        let value = parse_constant_attribute(index, field, &raw_text)?;
        return Some(RawConstant {
            name: name.to_string(),
            value,
            architectures: arch,
        });
    }

    None
}

fn drain_blob(mut blob: reader::Blob<'_>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(blob.len());
    while !blob.is_empty() {
        bytes.push(blob.read_u8());
    }
    bytes
}

fn read_compressed_u32(bytes: &[u8], cursor: &mut usize) -> Option<usize> {
    let &b0 = bytes.get(*cursor)?;
    if (b0 & 0x80) == 0 {
        *cursor += 1;
        Some(usize::from(b0))
    } else if (b0 & 0xC0) == 0x80 {
        let &b1 = bytes.get(*cursor + 1)?;
        *cursor += 2;
        Some(((usize::from(b0 & 0x3F)) << 8) | usize::from(b1))
    } else if (b0 & 0xE0) == 0xC0 {
        let tail = bytes.get(*cursor + 1..*cursor + 4)?;
        *cursor += 4;
        Some(
            ((usize::from(b0 & 0x1F)) << 24)
                | (usize::from(tail[0]) << 16)
                | (usize::from(tail[1]) << 8)
                | usize::from(tail[2]),
        )
    } else {
        None
    }
}

/// Validates the full ECMA-335 field-signature byte shape (prolog `0x06`,
/// optional `CMOD_REQD`/`CMOD_OPT` modifiers with in-bounds TypeDefOrRef tokens,
/// and exact primitive or `VALUETYPE`/`CLASS` TypeDef/TypeRef token with no
/// trailing bytes) before invoking `field.ty()`.
fn field_signature_valid(index: &MetadataContext, field: &reader::Field) -> bool {
    let bytes = drain_blob(field.blob(2));
    let file_pos = field.to_row().file;
    let mut cursor = 0usize;
    if bytes.get(cursor) != Some(&0x06) {
        return false;
    }
    cursor += 1;
    while matches!(bytes.get(cursor), Some(0x1F | 0x20)) {
        cursor += 1;
        let Some(coded) = read_compressed_u32(&bytes, &mut cursor) else {
            return false;
        };
        if !matches!(
            index.decode_type_def_or_ref(file_pos, coded),
            Ok(reader::TypeDefOrRef::TypeDef(_) | reader::TypeDefOrRef::TypeRef(_))
        ) {
            return false;
        }
    }
    let Some(&tag) = bytes.get(cursor) else {
        return false;
    };
    cursor += 1;
    match tag {
        // Supported 1-byte ECMA-335 primitive & string element types.
        0x02..=0x0E | 0x18 | 0x19 => cursor == bytes.len(),
        // ELEMENT_TYPE_VALUETYPE (0x11) / ELEMENT_TYPE_CLASS (0x12) + TypeDef/TypeRef token.
        0x11 | 0x12 => {
            let Some(coded) = read_compressed_u32(&bytes, &mut cursor) else {
                return false;
            };
            if cursor != bytes.len() {
                return false;
            }
            matches!(
                index.decode_type_def_or_ref(file_pos, coded),
                Ok(reader::TypeDefOrRef::TypeDef(_) | reader::TypeDefOrRef::TypeRef(_))
            )
        }
        _ => false,
    }
}

fn decode_ecma_constant_bytes(element_type: usize, bytes: &[u8]) -> Option<RawConstantValue> {
    match element_type {
        // ELEMENT_TYPE_BOOLEAN (0x02): 1-byte boolean (0 or 1).
        0x02 => {
            let &[byte] = bytes else { return None };
            match byte {
                0 => Some(RawConstantValue::Bool(false)),
                1 => Some(RawConstantValue::Bool(true)),
                _ => None,
            }
        }
        // ELEMENT_TYPE_CHAR (0x03) / ELEMENT_TYPE_U2 (0x07): exact 2-byte UTF-16 code unit / u16.
        0x03 | 0x07 => Some(RawConstantValue::U16(u16::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        // ELEMENT_TYPE_I1 (0x04)
        0x04 => Some(RawConstantValue::I8(i8::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        // ELEMENT_TYPE_U1 (0x05)
        0x05 => Some(RawConstantValue::U8(u8::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        // ELEMENT_TYPE_I2 (0x06)
        0x06 => Some(RawConstantValue::I16(i16::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        // ELEMENT_TYPE_I4 (0x08)
        0x08 => Some(RawConstantValue::I32(i32::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        // ELEMENT_TYPE_U4 (0x09)
        0x09 => Some(RawConstantValue::U32(u32::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        // ELEMENT_TYPE_I8 (0x0A)
        0x0A => Some(RawConstantValue::I64(i64::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        // ELEMENT_TYPE_U8 (0x0B)
        0x0B => Some(RawConstantValue::U64(u64::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        // ELEMENT_TYPE_R4 (0x0C)
        0x0C => {
            let value = f32::from_le_bytes(bytes.try_into().ok()?);
            value
                .is_finite()
                .then(|| RawConstantValue::F32Bits(value.to_bits()))
        }
        // ELEMENT_TYPE_R8 (0x0D)
        0x0D => {
            let value = f64::from_le_bytes(bytes.try_into().ok()?);
            value
                .is_finite()
                .then(|| RawConstantValue::F64Bits(value.to_bits()))
        }
        // ELEMENT_TYPE_STRING (0x0E): even-length valid UTF-16LE payload.
        0x0E => {
            if bytes.len() % 2 != 0 {
                return None;
            }
            let units = bytes
                .chunks_exact(2)
                .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
                .collect::<Vec<_>>();
            String::from_utf16(&units)
                .ok()
                .map(RawConstantValue::String)
        }
        _ => None,
    }
}

/// Decodes an ECMA-335 II.23.3 CustomAttrib blob for `ConstantAttribute(string)`
/// directly from its bounded byte slice without invoking `windows_metadata`'s
/// panicking / unchecked blob readers.
fn decode_constant_attribute_blob(bytes: &[u8]) -> Option<String> {
    // Prolog must be 0x0001 (little-endian [0x01, 0x00]).
    if bytes.len() < 4 || bytes[0] != 0x01 || bytes[1] != 0x00 {
        return None;
    }
    let b0 = bytes[2];
    // ECMA-335 II.23.3 SerString: 0xFF denotes a null string literal.
    if b0 == 0xFF {
        return None;
    }
    let (str_len, header_len) = if (b0 & 0x80) == 0 {
        (usize::from(b0), 1usize)
    } else if (b0 & 0xC0) == 0x80 {
        let &b1 = bytes.get(3)?;
        ((((usize::from(b0 & 0x3F)) << 8) | usize::from(b1)), 2usize)
    } else if (b0 & 0xE0) == 0xC0 {
        let tail = bytes.get(3..6)?;
        (
            ((usize::from(b0 & 0x1F)) << 24)
                | (usize::from(tail[0]) << 16)
                | (usize::from(tail[1]) << 8)
                | usize::from(tail[2]),
            4usize,
        )
    } else {
        return None;
    };
    let str_start = 2usize.checked_add(header_len)?;
    let str_end = str_start.checked_add(str_len)?;
    let num_named_end = str_end.checked_add(2)?;
    if num_named_end != bytes.len() {
        return None;
    }
    let num_named = u16::from_le_bytes([bytes[str_end], bytes[str_end + 1]]);
    if num_named != 0 {
        return None;
    }
    std::str::from_utf8(&bytes[str_start..str_end])
        .ok()
        .map(str::to_owned)
}

fn parse_ecma_constant(
    index: &MetadataContext,
    field: &reader::Field,
    constant: &reader::Constant,
) -> Option<RawConstantValue> {
    let bytes = drain_blob(constant.blob(2));
    let raw_value = decode_ecma_constant_bytes(constant.usize(0), &bytes)?;

    if !field_signature_valid(index, field) {
        return None;
    }
    // Preserve handle branding if a literal field is explicitly typed as a handle.
    let mapped = map_type(index, &field.ty());
    if mapped.pointer_depth == 0
        && let RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::Handle { .. },
        } = mapped.base
    {
        let canonical_signed = |v: i64| {
            if v < 0 {
                RawHandleConstant::Signed(v)
            } else {
                RawHandleConstant::Unsigned(v as u64)
            }
        };
        let handle_value = match raw_value {
            RawConstantValue::I8(v) => canonical_signed(i64::from(v)),
            RawConstantValue::I16(v) => canonical_signed(i64::from(v)),
            RawConstantValue::I32(v) => canonical_signed(i64::from(v)),
            RawConstantValue::I64(v) => canonical_signed(v),
            RawConstantValue::U8(v) => RawHandleConstant::Unsigned(u64::from(v)),
            RawConstantValue::U16(v) => RawHandleConstant::Unsigned(u64::from(v)),
            RawConstantValue::U32(v) => RawHandleConstant::Unsigned(u64::from(v)),
            RawConstantValue::U64(v) => RawHandleConstant::Unsigned(v),
            _ => return None,
        };
        return Some(RawConstantValue::Handle {
            namespace,
            name,
            value: handle_value,
        });
    }
    Some(raw_value)
}

fn parse_signed_integer_literal(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed
        .strip_prefix("-0x")
        .or_else(|| trimmed.strip_prefix("-0X"))
    {
        let magnitude = u64::from_str_radix(rest, 16).ok()?;
        if magnitude == (i64::MAX as u64) + 1 {
            return Some(i64::MIN);
        }
        return i64::try_from(magnitude).ok().map(|value| -value);
    }
    if let Some(rest) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return i64::from_str_radix(rest, 16).ok();
    }
    trimmed.parse::<i64>().ok()
}

fn parse_unsigned_integer_literal(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u64::from_str_radix(rest, 16).ok();
    }
    trimmed.parse::<u64>().ok()
}

fn parse_scalar_constant_text(scalar: RawScalar, text: &str) -> Option<RawConstantValue> {
    match scalar {
        RawScalar::Bool8 | RawScalar::Bool32 => match text {
            "0" | "false" => Some(RawConstantValue::Bool(false)),
            "1" | "true" => Some(RawConstantValue::Bool(true)),
            _ => None,
        },
        RawScalar::I8 => parse_signed_integer_literal(text)
            .and_then(|v| i8::try_from(v).ok())
            .map(RawConstantValue::I8),
        RawScalar::U8 => parse_unsigned_integer_literal(text)
            .and_then(|v| u8::try_from(v).ok())
            .map(RawConstantValue::U8),
        RawScalar::I16 => parse_signed_integer_literal(text)
            .and_then(|v| i16::try_from(v).ok())
            .map(RawConstantValue::I16),
        RawScalar::U16 | RawScalar::Char16 => parse_unsigned_integer_literal(text)
            .and_then(|v| u16::try_from(v).ok())
            .map(RawConstantValue::U16),
        RawScalar::I32 => {
            if let Some(v) = parse_signed_integer_literal(text).and_then(|v| i32::try_from(v).ok())
            {
                return Some(RawConstantValue::I32(v));
            }
            // Win32Metadata encodes some HRESULT/NTSTATUS hex constants as unsigned 32-bit
            // patterns (e.g. "0x80004005" or "2147500037"). Reinterpret exact u32 bit patterns
            // only when they fit u32.
            parse_unsigned_integer_literal(text)
                .and_then(|v| u32::try_from(v).ok())
                .map(|v| RawConstantValue::I32(v as i32))
        }
        RawScalar::U32 => parse_unsigned_integer_literal(text)
            .and_then(|v| u32::try_from(v).ok())
            .map(RawConstantValue::U32),
        RawScalar::I64 => parse_signed_integer_literal(text).map(RawConstantValue::I64),
        RawScalar::U64 => parse_unsigned_integer_literal(text).map(RawConstantValue::U64),
        RawScalar::NativeIsize => parse_signed_integer_literal(text).map(RawConstantValue::Isize),
        RawScalar::NativeUsize => parse_unsigned_integer_literal(text).map(RawConstantValue::Usize),
        RawScalar::F32 => text
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| RawConstantValue::F32Bits(v.to_bits())),
        RawScalar::F64 => text
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| RawConstantValue::F64Bits(v.to_bits())),
    }
}

fn parse_constant_attribute(
    index: &MetadataContext,
    field: &reader::Field,
    raw_text: &str,
) -> Option<RawConstantValue> {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() || trimmed.contains(',') || trimmed.contains('{') {
        return None;
    }
    if !field_signature_valid(index, field) {
        return None;
    }
    let mapped = map_type(index, &field.ty());
    if mapped.pointer_depth > 0 {
        return None;
    }
    match mapped.base {
        RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::Handle { .. },
        } => {
            let value = if trimmed.starts_with('-') {
                let signed = parse_signed_integer_literal(trimmed)?;
                if signed < 0 {
                    RawHandleConstant::Signed(signed)
                } else {
                    RawHandleConstant::Unsigned(signed as u64)
                }
            } else {
                RawHandleConstant::Unsigned(parse_unsigned_integer_literal(trimmed)?)
            };
            Some(RawConstantValue::Handle {
                namespace,
                name,
                value,
            })
        }
        RawBaseType::Scalar(scalar) => parse_scalar_constant_text(scalar, trimmed),
        RawBaseType::Named {
            kind: RawNamedKind::Enum { underlying, .. },
            ..
        } => parse_scalar_constant_text(underlying, trimmed),
        // StringPointer (PCWSTR/PCSTR) fields carrying [ConstantAttribute("32512")] in
        // Win32Metadata are MAKEINTRESOURCE integer atoms, NOT string literals; fail closed
        // unless backed by an actual ECMA-335 string Constant row.
        RawBaseType::Named {
            kind:
                RawNamedKind::OpaquePointerHandle
                | RawNamedKind::StringPointer { .. }
                | RawNamedKind::Guid
                | RawNamedKind::NativeStruct { .. }
                | RawNamedKind::DataPointer
                | RawNamedKind::FunctionPointer
                | RawNamedKind::ComInterface { .. }
                | RawNamedKind::Unknown,
            ..
        }
        | RawBaseType::Void
        | RawBaseType::Unknown(_) => None,
    }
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
    if let Some(factory) = dynwinrt_win32_contracts::ComFactory::lookup(
        import.import_scope().name(),
        import.import_name(),
    ) {
        let target = map_named(index, namespace, factory.interface, &mut Vec::new());
        if !matches!(target.base, RawBaseType::Named { kind: RawNamedKind::ComInterface { iid }, .. }
            if iid.replace('-', "") == format!("{:032x}", u128::from_be_bytes(factory.iid)))
        {
            return Some(invalid_function(
                namespace,
                container,
                method.name(),
                import.import_scope().name(),
                import.import_name(),
                "missing or mismatched factory interface IID",
            ));
        }
    }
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
            TypeMeaning::OpaquePointerHandle {} => {
                let Some(def) = index.get(namespace, name).next() else {
                    return raw_base(RawBaseType::Unknown(
                        "opaque pointer handle contract refers to missing type".into(),
                    ));
                };
                let is_valuetype = def
                    .extends()
                    .is_some_and(|e| e.namespace() == "System" && e.name() == "ValueType");
                let instance_fields: Vec<_> = def
                    .fields()
                    .filter(|field| {
                        !field
                            .flags()
                            .contains(windows_metadata::FieldAttributes::Static)
                    })
                    .collect();
                let is_valid_marker = is_valuetype
                    && (instance_fields.is_empty()
                        || (instance_fields.len() == 1
                            && instance_fields[0].name() == "Value"
                            && instance_fields[0].ty() == windows_metadata::Type::ISize));
                if !is_valid_marker {
                    return raw_base(RawBaseType::Unknown(
                        "opaque pointer handle contract requires an empty or opaque-handle marker struct"
                            .into(),
                    ));
                }
                return named(namespace, name, RawNamedKind::OpaquePointerHandle);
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
    let iid = match crate::meta::extract_iid(&definition) {
        Ok(iid) => iid,
        Err(error) => return raw_base(RawBaseType::Unknown(error)),
    };
    if definition.extends().is_none()
        && let Some(iid) = iid
    {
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

    #[derive(Debug, Clone)]
    enum FieldSigType<'a> {
        Void,
        Scalar(RawScalar),
        TypeDefOrRef(reader::TypeDefOrRef<'a>),
        Pointer {
            inner: Box<FieldSigType<'a>>,
            depth: u8,
            constness: RawConstness,
        },
        Unknown(String),
    }

    struct BlobCursor<'a> {
        bytes: &'a [u8],
    }

    impl<'a> BlobCursor<'a> {
        fn is_empty(&self) -> bool {
            self.bytes.is_empty()
        }

        fn peek_u8(&self) -> Option<u8> {
            self.bytes.first().copied()
        }

        fn read_u8(&mut self) -> Result<u8, String> {
            let (&first, rest) = self
                .bytes
                .split_first()
                .ok_or_else(|| "truncated field signature blob".to_string())?;
            self.bytes = rest;
            Ok(first)
        }

        fn read_compressed(&mut self) -> Result<usize, String> {
            let b0 = usize::from(self.read_u8()?);
            if b0 & 0x80 == 0 {
                Ok(b0)
            } else if b0 & 0xC0 == 0x80 {
                let b1 = usize::from(self.read_u8()?);
                Ok(((b0 & 0x3F) << 8) | b1)
            } else if b0 & 0xE0 == 0xC0 {
                let b1 = usize::from(self.read_u8()?);
                let b2 = usize::from(self.read_u8()?);
                let b3 = usize::from(self.read_u8()?);
                Ok(((b0 & 0x1F) << 24) | (b1 << 16) | (b2 << 8) | b3)
            } else {
                Err(format!("invalid compressed integer prefix 0x{b0:02x}"))
            }
        }
    }

    fn read_field_modifiers(
        cursor: &mut BlobCursor<'_>,
        index: &MetadataContext,
        file_pos: usize,
    ) -> Result<bool, String> {
        let mut is_const = false;
        while let Some(tag) = cursor.peek_u8() {
            if tag != 0x1F && tag != 0x20 {
                break;
            }
            cursor.read_u8()?;
            let coded = cursor.read_compressed()?;
            let modifier = index.decode_type_def_or_ref(file_pos, coded)?;
            if matches!(
                modifier,
                reader::TypeDefOrRef::TypeDef(_) | reader::TypeDefOrRef::TypeRef(_)
            ) && modifier.namespace() == "System.Runtime.CompilerServices"
                && modifier.name() == "IsConst"
            {
                is_const = true;
            }
        }
        Ok(is_const)
    }

    fn read_field_sig_type<'a>(
        cursor: &mut BlobCursor<'_>,
        index: &'a MetadataContext,
        file_pos: usize,
        allow_array: bool,
    ) -> Result<(FieldSigType<'a>, Option<usize>), String> {
        let mut is_const = read_field_modifiers(cursor, index, file_pos)?;
        let mut pointer_depth = 0u8;
        while cursor.peek_u8() == Some(0x0F) {
            cursor.read_u8()?;
            pointer_depth = pointer_depth
                .checked_add(1)
                .ok_or_else(|| "pointer depth overflow in field signature".to_string())?;
            is_const |= read_field_modifiers(cursor, index, file_pos)?;
        }
        if pointer_depth > 0 {
            let (inner, fixed_count) = read_field_sig_type(cursor, index, file_pos, false)?;
            if fixed_count.is_some() {
                return Err("pointer to fixed-size array is unsupported in field signature".into());
            }
            return Ok((
                FieldSigType::Pointer {
                    inner: Box::new(inner),
                    depth: pointer_depth,
                    constness: if is_const {
                        RawConstness::Const
                    } else {
                        RawConstness::Mutable
                    },
                },
                None,
            ));
        }

        let tag = cursor.read_u8()?;
        let (typ, fixed_count) = match tag {
            0x01 => (FieldSigType::Void, None),
            0x02 => (FieldSigType::Scalar(RawScalar::Bool8), None),
            0x03 => (FieldSigType::Scalar(RawScalar::Char16), None),
            0x04 => (FieldSigType::Scalar(RawScalar::I8), None),
            0x05 => (FieldSigType::Scalar(RawScalar::U8), None),
            0x06 => (FieldSigType::Scalar(RawScalar::I16), None),
            0x07 => (FieldSigType::Scalar(RawScalar::U16), None),
            0x08 => (FieldSigType::Scalar(RawScalar::I32), None),
            0x09 => (FieldSigType::Scalar(RawScalar::U32), None),
            0x0A => (FieldSigType::Scalar(RawScalar::I64), None),
            0x0B => (FieldSigType::Scalar(RawScalar::U64), None),
            0x0C => (FieldSigType::Scalar(RawScalar::F32), None),
            0x0D => (FieldSigType::Scalar(RawScalar::F64), None),
            0x18 => (FieldSigType::Scalar(RawScalar::NativeIsize), None),
            0x19 => (FieldSigType::Scalar(RawScalar::NativeUsize), None),
            0x11 | 0x12 => {
                let coded = cursor.read_compressed()?;
                let token = index.decode_type_def_or_ref(file_pos, coded)?;
                (FieldSigType::TypeDefOrRef(token), None)
            }
            0x14 if allow_array => {
                // ECMA-335 II.23.2.13 ArrayShape: rank == 1, single upper size, zero/omitted lo-bound.
                let (element, nested_count) = read_field_sig_type(cursor, index, file_pos, false)?;
                if nested_count.is_some() {
                    return Err("nested fixed-size arrays are unsupported".into());
                }
                let rank = cursor.read_compressed()?;
                let num_sizes = cursor.read_compressed()?;
                if rank != 1 || num_sizes != 1 {
                    return Err(format!(
                        "unsupported fixed array shape (rank={rank}, num_sizes={num_sizes})"
                    ));
                }
                let size = cursor.read_compressed()?;
                let num_lo_bounds = cursor.read_compressed()?;
                if num_lo_bounds > 1 {
                    return Err(format!("unsupported fixed array lo-bounds {num_lo_bounds}"));
                }
                for _ in 0..num_lo_bounds {
                    let lo_bound = cursor.read_compressed()?;
                    if lo_bound != 0 {
                        return Err(format!("unsupported non-zero array lower bound {lo_bound}"));
                    }
                }
                (element, Some(size))
            }
            other => {
                return Err(format!("unsupported field signature element 0x{other:02x}"));
            }
        };
        Ok((typ, fixed_count))
    }

    fn parse_field_signature<'a>(
        index: &'a MetadataContext,
        field: reader::Field<'a>,
    ) -> (FieldSigType<'a>, Option<usize>) {
        let mut blob = field.blob(2);
        let mut bytes = Vec::with_capacity(blob.len());
        while !blob.is_empty() {
            bytes.push(blob.read_u8());
        }
        let file_pos = field.to_row().file;
        let mut cursor = BlobCursor { bytes: &bytes };
        match (|| -> Result<(FieldSigType<'a>, Option<usize>), String> {
            let prolog = cursor.read_u8()?;
            if prolog != 0x06 {
                return Err(format!("invalid field signature prolog 0x{prolog:02x}"));
            }
            let result = read_field_sig_type(&mut cursor, index, file_pos, true)?;
            if !cursor.is_empty() {
                return Err("trailing bytes in field signature".into());
            }
            Ok(result)
        })() {
            Ok(parsed) => parsed,
            Err(reason) => (FieldSigType::Unknown(reason), None),
        }
    }

    fn intersect_architectures(
        left: RawArchitectures,
        right: RawArchitectures,
    ) -> RawArchitectures {
        RawArchitectures {
            x86: left.x86 && right.x86,
            x64: left.x64 && right.x64,
            arm64: left.arm64 && right.arm64,
        }
    }

    fn architectures_overlap(left: RawArchitectures, right: RawArchitectures) -> bool {
        (left.x86 && right.x86) || (left.x64 && right.x64) || (left.arm64 && right.arm64)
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
                let mut row_stack = vec![(definition.to_row().file, definition.to_row().pos)];
                parse_typedef_layout(
                    index,
                    definition,
                    architectures(&definition),
                    definition,
                    layout_stack,
                    &mut row_stack,
                )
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

    fn parse_typedef_layout<'a>(
        index: &'a MetadataContext,
        definition: reader::TypeDef<'a>,
        variant_architectures: RawArchitectures,
        enclosing_root: reader::TypeDef<'a>,
        layout_stack: &mut Vec<(String, String)>,
        row_stack: &mut Vec<(usize, usize)>,
    ) -> RawNativeLayout {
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
        let fields = definition
            .fields()
            .filter(|field| field.name() != "value__" && field.constant().is_none())
            .map(|field| {
                let (sig_type, fixed_count) = parse_field_signature(index, field);
                let typ =
                    map_field_sig_type(index, &sig_type, enclosing_root, layout_stack, row_stack);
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
    }

    fn map_field_sig_type<'a>(
        index: &'a MetadataContext,
        sig: &FieldSigType<'a>,
        enclosing_root: reader::TypeDef<'a>,
        layout_stack: &mut Vec<(String, String)>,
        row_stack: &mut Vec<(usize, usize)>,
    ) -> RawType {
        match sig {
            FieldSigType::TypeDefOrRef(token) => {
                map_type_def_or_ref(index, token, enclosing_root, layout_stack, row_stack)
            }
            FieldSigType::Pointer {
                inner,
                depth,
                constness,
            } => {
                let mut mapped =
                    map_field_sig_type(index, inner, enclosing_root, layout_stack, row_stack);
                mapped.pointer_depth = mapped.pointer_depth.saturating_add(*depth);
                mapped.constness = *constness;
                mapped
            }
            FieldSigType::Void => raw_base(RawBaseType::Void),
            FieldSigType::Scalar(scalar) => raw_scalar(*scalar),
            FieldSigType::Unknown(reason) => RawType {
                base: RawBaseType::Unknown(reason.clone()),
                pointer_depth: 0,
                constness: RawConstness::Unspecified,
            },
        }
    }

    fn map_type_def_or_ref<'a>(
        index: &'a MetadataContext,
        token: &reader::TypeDefOrRef<'a>,
        enclosing_root: reader::TypeDef<'a>,
        layout_stack: &mut Vec<(String, String)>,
        row_stack: &mut Vec<(usize, usize)>,
    ) -> RawType {
        match *token {
            reader::TypeDefOrRef::TypeDef(target) => {
                if let Some(chain) = index.enclosing_chain_of(target) {
                    return map_nested_typedef_chain(index, &chain, layout_stack, row_stack);
                }
                if target.namespace().is_empty() || target.flags().is_nested() {
                    return named("", target.name(), RawNamedKind::Unknown);
                }
                map_named(index, target.namespace(), target.name(), layout_stack)
            }
            reader::TypeDefOrRef::TypeRef(type_ref) => {
                let (terminal_scope, ref_chain) = match index.type_ref_chain(type_ref) {
                    Ok(chain) => chain,
                    Err(reason) => return raw_base(RawBaseType::Unknown(reason)),
                };
                let root_namespace = ref_chain[0].namespace();
                let path = ref_chain
                    .iter()
                    .map(|entry| entry.name())
                    .collect::<Vec<_>>();
                if root_namespace.is_empty() {
                    return named("", &path.join("+"), RawNamedKind::Unknown);
                }
                if path.len() == 1 {
                    return map_named(index, root_namespace, path[0], layout_stack);
                }
                if matches!(terminal_scope, TerminalResolutionScope::Unverified) {
                    return named(root_namespace, &path.join("+"), RawNamedKind::Unknown);
                }
                let mut resolved = Vec::new();
                for root_def in index.get(root_namespace, path[0]).filter(|root_def| {
                    index.file_matches_scope(root_def.to_row().file, &terminal_scope)
                }) {
                    let mut current = root_def;
                    let mut chain = vec![root_def];
                    let mut matched = true;
                    for segment in &path[1..] {
                        let children = index
                            .nested(current)
                            .filter(|child| child.name() == *segment)
                            .collect::<Vec<_>>();
                        match children.as_slice() {
                            [] => {
                                matched = false;
                                break;
                            }
                            [only] => {
                                current = *only;
                                chain.push(current);
                            }
                            _ => {
                                // Ambiguous same-named nested children under one enclosing TypeDef: fail closed.
                                return named(
                                    root_namespace,
                                    &path.join("+"),
                                    RawNamedKind::Unknown,
                                );
                            }
                        }
                    }
                    if matched {
                        resolved.push(chain);
                    }
                }
                match resolved.as_slice() {
                    [] => {
                        if path.len() == 2
                            && index
                                .file_matches_scope(enclosing_root.to_row().file, &terminal_scope)
                            && enclosing_root.namespace() == root_namespace
                            && enclosing_root.name() == path[0]
                            && let Some(known) = contract_anonymous_layout(
                                index,
                                enclosing_root,
                                path[1],
                                layout_stack,
                            )
                        {
                            return known;
                        }
                        named(root_namespace, &path.join("+"), RawNamedKind::Unknown)
                    }
                    [chain] => map_nested_typedef_chain(index, chain, layout_stack, row_stack),
                    chains => map_nested_typedef_variants(
                        index,
                        root_namespace,
                        &path.join("+"),
                        chains,
                        layout_stack,
                        row_stack,
                    ),
                }
            }
            reader::TypeDefOrRef::TypeSpec(_) => raw_base(RawBaseType::Unknown(
                "unsupported TypeSpec field type".into(),
            )),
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

    fn chain_effective_architectures(chain: &[reader::TypeDef<'_>]) -> RawArchitectures {
        chain
            .iter()
            .fold(RawArchitectures::all(), |acc, definition| {
                intersect_architectures(acc, architectures(definition))
            })
    }

    fn map_nested_typedef_chain<'a>(
        index: &'a MetadataContext,
        chain: &[reader::TypeDef<'a>],
        layout_stack: &mut Vec<(String, String)>,
        row_stack: &mut Vec<(usize, usize)>,
    ) -> RawType {
        let root = chain[0];
        let nested = *chain.last().expect("nonempty nested chain");
        let namespace = root.namespace();
        let identity = chain
            .iter()
            .map(|definition| definition.name())
            .collect::<Vec<_>>()
            .join("+");
        if namespace.is_empty() {
            return named("", &identity, RawNamedKind::Unknown);
        }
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
        let row_key = (nested.to_row().file, nested.to_row().pos);
        if row_stack.contains(&row_key) {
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
        row_stack.push(row_key);
        let layout = parse_typedef_layout(
            index,
            nested,
            chain_effective_architectures(chain),
            root,
            layout_stack,
            row_stack,
        );
        row_stack.pop();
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

    fn map_nested_typedef_variants<'a>(
        index: &'a MetadataContext,
        namespace: &str,
        identity: &str,
        chains: &[Vec<reader::TypeDef<'a>>],
        layout_stack: &mut Vec<(String, String)>,
        row_stack: &mut Vec<(usize, usize)>,
    ) -> RawType {
        let mut effective = Vec::with_capacity(chains.len());
        for chain in chains {
            let nested = *chain.last().expect("nonempty nested chain");
            if !nested
                .extends()
                .is_some_and(|base| base.namespace() == "System" && base.name() == "ValueType")
            {
                return named(namespace, identity, RawNamedKind::Unknown);
            }
            let arch = chain_effective_architectures(chain);
            if effective
                .iter()
                .any(|&existing| architectures_overlap(existing, arch))
            {
                // Ambiguous nested TypeRef matching multiple overlapping TypeDefs: fail closed.
                return named(namespace, identity, RawNamedKind::Unknown);
            }
            effective.push(arch);
        }
        let mut variants = Vec::with_capacity(chains.len());
        for (chain, arch) in chains.iter().zip(effective) {
            let root = chain[0];
            let nested = *chain.last().expect("nonempty nested chain");
            let row_key = (nested.to_row().file, nested.to_row().pos);
            if row_stack.contains(&row_key) {
                return named(
                    namespace,
                    identity,
                    RawNamedKind::NativeStruct {
                        layout: Box::new(RawNativeLayoutSet {
                            recursive: true,
                            variants: Vec::new(),
                            evidence: None,
                        }),
                    },
                );
            }
            row_stack.push(row_key);
            variants.push(parse_typedef_layout(
                index,
                nested,
                arch,
                root,
                layout_stack,
                row_stack,
            ));
            row_stack.pop();
        }
        named(
            namespace,
            identity,
            RawNamedKind::NativeStruct {
                layout: Box::new(RawNativeLayoutSet {
                    recursive: false,
                    variants,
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

    struct WinmdFixture {
        strings: Vec<u8>,
        blobs: Vec<u8>,
        module_name: u16,
        assembly: Option<((u16, u16, u16, u16), u16, u16, u16)>, // (version, public_key_blob, name_str, culture_str)
        module_refs: Vec<u16>,
        assembly_refs: Vec<((u16, u16, u16, u16), u32, u16, u16, u16)>, // (version, flags, pk_blob, name_str, culture_str)
        type_refs: Vec<(u16, u16, u16)>,
        type_defs: Vec<(u32, u16, u16, u16, u16, u16)>,
        fields: Vec<(u16, u16, u16)>,
        constants: Vec<(u8, u16, u16)>, // (element_type, HasConstant parent coded index, blob)
        type_specs: Vec<u16>,
        nested_classes: Vec<(u16, u16)>,
    }

    impl WinmdFixture {
        fn new() -> Self {
            let mut fixture = Self {
                strings: vec![0],
                blobs: vec![0],
                module_name: 0,
                assembly: None,
                module_refs: Vec::new(),
                assembly_refs: Vec::new(),
                type_refs: Vec::new(),
                type_defs: Vec::new(),
                fields: Vec::new(),
                constants: Vec::new(),
                type_specs: Vec::new(),
                nested_classes: Vec::new(),
            };
            let module_name = fixture.add_string("<Module>");
            fixture.type_defs.push((0, module_name, 0, 0, 1, 1));
            fixture
        }

        fn set_module_name(&mut self, name: &str) {
            self.module_name = self.add_string(name);
        }

        fn set_assembly(
            &mut self,
            name: &str,
            version: (u16, u16, u16, u16),
            culture: &str,
            public_key: &[u8],
        ) {
            let pk = if public_key.is_empty() {
                0
            } else {
                self.add_blob(public_key)
            };
            let nm = self.add_string(name);
            let cult = self.add_string(culture);
            self.assembly = Some((version, pk, nm, cult));
        }

        fn add_module_ref(&mut self, name: &str) -> u16 {
            let nm = self.add_string(name);
            self.module_refs.push(nm);
            self.module_refs.len() as u16
        }

        fn add_assembly_ref(
            &mut self,
            name: &str,
            version: (u16, u16, u16, u16),
            culture: &str,
            flags: u32,
            public_key_or_token: &[u8],
        ) -> u16 {
            let pk = if public_key_or_token.is_empty() {
                0
            } else {
                self.add_blob(public_key_or_token)
            };
            let nm = self.add_string(name);
            let cult = self.add_string(culture);
            self.assembly_refs.push((version, flags, pk, nm, cult));
            self.assembly_refs.len() as u16
        }

        fn add_string(&mut self, value: &str) -> u16 {
            if value.is_empty() {
                return 0;
            }
            let offset = u16::try_from(self.strings.len()).expect("string heap offset");
            self.strings.extend_from_slice(value.as_bytes());
            self.strings.push(0);
            offset
        }

        fn add_blob(&mut self, data: &[u8]) -> u16 {
            let offset = u16::try_from(self.blobs.len()).expect("blob heap offset");
            assert!(data.len() < 0x80, "test blob fits 1-byte compressed length");
            self.blobs.push(data.len() as u8);
            self.blobs.extend_from_slice(data);
            offset
        }

        fn add_type_ref(&mut self, scope: u16, namespace: &str, name: &str) -> u16 {
            let ns = self.add_string(namespace);
            let nm = self.add_string(name);
            self.type_refs.push((scope, nm, ns));
            self.type_refs.len() as u16
        }

        fn add_type_def(
            &mut self,
            flags: u32,
            namespace: &str,
            name: &str,
            extends_code: u16,
            fields: &[(&str, Vec<u8>)],
        ) -> u16 {
            let ns = self.add_string(namespace);
            let nm = self.add_string(name);
            let field_list = (self.fields.len() + 1) as u16;
            for (field_name, signature) in fields {
                let fnm = self.add_string(field_name);
                let sig = self.add_blob(signature);
                self.fields.push((0x0006, fnm, sig));
            }
            self.type_defs
                .push((flags, nm, ns, extends_code, field_list, 1));
            self.type_defs.len() as u16
        }

        fn add_nested(&mut self, inner_rid: u16, outer_rid: u16) {
            self.nested_classes.push((inner_rid, outer_rid));
        }

        fn add_type_def_with_field_flags(
            &mut self,
            flags: u32,
            namespace: &str,
            name: &str,
            extends_code: u16,
            fields: &[(u16, &str, Vec<u8>)],
        ) -> (u16, u16) {
            let ns = self.add_string(namespace);
            let nm = self.add_string(name);
            let first_field_rid = (self.fields.len() + 1) as u16;
            for (field_flags, field_name, signature) in fields {
                let fnm = self.add_string(field_name);
                let sig = self.add_blob(signature);
                self.fields.push((*field_flags, fnm, sig));
            }
            self.type_defs
                .push((flags, nm, ns, extends_code, first_field_rid, 1));
            (self.type_defs.len() as u16, first_field_rid)
        }

        fn add_field_constant(&mut self, element_type: u8, field_rid: u16, payload: &[u8]) {
            let blob = self.add_blob(payload);
            // ECMA-335 II.24.2.6 HasConstant: tag 0 = Field (2 tag bits).
            let parent = field_rid << 2;
            self.constants.push((element_type, parent, blob));
        }

        fn encode_typedef_or_ref_def(rid: u16) -> u8 {
            let code = (rid << 2) | 0;
            assert!(code < 0x80);
            code as u8
        }

        fn encode_typedef_or_ref_ref(rid: u16) -> u8 {
            let code = (rid << 2) | 1;
            assert!(code < 0x80);
            code as u8
        }

        fn encode_scope_module(rid: u16) -> u16 {
            (rid << 2) | 0
        }

        fn encode_scope_moduleref(rid: u16) -> u16 {
            (rid << 2) | 1
        }

        fn encode_scope_assemblyref(rid: u16) -> u16 {
            (rid << 2) | 2
        }

        fn encode_scope_typeref(rid: u16) -> u16 {
            (rid << 2) | 3
        }

        fn build_tables_stream(&self) -> Vec<u8> {
            let mut valid = 0u64;
            valid |= 1u64 << 0x00; // Module
            if !self.type_refs.is_empty() {
                valid |= 1u64 << 0x01;
            }
            if !self.type_defs.is_empty() {
                valid |= 1u64 << 0x02;
            }
            if !self.fields.is_empty() {
                valid |= 1u64 << 0x04;
            }
            if !self.constants.is_empty() {
                valid |= 1u64 << 0x0B;
            }
            if !self.module_refs.is_empty() {
                valid |= 1u64 << 0x1A;
            }
            if !self.type_specs.is_empty() {
                valid |= 1u64 << 0x1B;
            }
            if self.assembly.is_some() {
                valid |= 1u64 << 0x20;
            }
            if !self.assembly_refs.is_empty() {
                valid |= 1u64 << 0x23;
            }
            if !self.nested_classes.is_empty() {
                valid |= 1u64 << 0x29;
            }
            let mut out = Vec::new();
            out.extend_from_slice(&0u32.to_le_bytes()); // Reserved
            out.push(2); // MajorVersion
            out.push(0); // MinorVersion
            out.push(0); // HeapSizes (2-byte indices)
            out.push(1); // Reserved
            out.extend_from_slice(&valid.to_le_bytes());
            let sorted = if !self.constants.is_empty() {
                1u64 << 0x0B
            } else {
                0u64
            };
            out.extend_from_slice(&sorted.to_le_bytes()); // Sorted

            // Row counts in table-id order.
            out.extend_from_slice(&1u32.to_le_bytes()); // Module
            if !self.type_refs.is_empty() {
                out.extend_from_slice(&(self.type_refs.len() as u32).to_le_bytes());
            }
            if !self.type_defs.is_empty() {
                out.extend_from_slice(&(self.type_defs.len() as u32).to_le_bytes());
            }
            if !self.fields.is_empty() {
                out.extend_from_slice(&(self.fields.len() as u32).to_le_bytes());
            }
            if !self.constants.is_empty() {
                out.extend_from_slice(&(self.constants.len() as u32).to_le_bytes());
            }
            if !self.module_refs.is_empty() {
                out.extend_from_slice(&(self.module_refs.len() as u32).to_le_bytes());
            }
            if !self.type_specs.is_empty() {
                out.extend_from_slice(&(self.type_specs.len() as u32).to_le_bytes());
            }
            if self.assembly.is_some() {
                out.extend_from_slice(&1u32.to_le_bytes());
            }
            if !self.assembly_refs.is_empty() {
                out.extend_from_slice(&(self.assembly_refs.len() as u32).to_le_bytes());
            }
            if !self.nested_classes.is_empty() {
                out.extend_from_slice(&(self.nested_classes.len() as u32).to_le_bytes());
            }

            // Module row (10 bytes): Generation(2), Name(2), Mvid(2), EncId(2), EncBaseId(2).
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&self.module_name.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());

            // TypeRef rows.
            for &(scope, name, namespace) in &self.type_refs {
                out.extend_from_slice(&scope.to_le_bytes());
                out.extend_from_slice(&name.to_le_bytes());
                out.extend_from_slice(&namespace.to_le_bytes());
            }
            // TypeDef rows.
            for &(flags, name, namespace, extends, field_list, method_list) in &self.type_defs {
                out.extend_from_slice(&flags.to_le_bytes());
                out.extend_from_slice(&name.to_le_bytes());
                out.extend_from_slice(&namespace.to_le_bytes());
                out.extend_from_slice(&extends.to_le_bytes());
                out.extend_from_slice(&field_list.to_le_bytes());
                out.extend_from_slice(&method_list.to_le_bytes());
            }
            // Field rows.
            for &(flags, name, sig) in &self.fields {
                out.extend_from_slice(&flags.to_le_bytes());
                out.extend_from_slice(&name.to_le_bytes());
                out.extend_from_slice(&sig.to_le_bytes());
            }
            // Constant rows (6 bytes: Type(1), Padding(1), Parent(2), Value(2)).
            for &(element_type, parent, value_blob) in &self.constants {
                out.push(element_type);
                out.push(0);
                out.extend_from_slice(&parent.to_le_bytes());
                out.extend_from_slice(&value_blob.to_le_bytes());
            }
            // ModuleRef rows (2 bytes each).
            for &name in &self.module_refs {
                out.extend_from_slice(&name.to_le_bytes());
            }
            // TypeSpec rows (2 bytes each: Signature #Blob index).
            for &sig in &self.type_specs {
                out.extend_from_slice(&sig.to_le_bytes());
            }
            // Assembly row (22 bytes: HashAlgId(4), Version(8), Flags(4), PublicKey(2), Name(2), Culture(2)).
            if let Some(((major, minor, build, rev), pk, name, culture)) = self.assembly {
                out.extend_from_slice(&0x8004u32.to_le_bytes()); // CALG_SHA1
                out.extend_from_slice(&major.to_le_bytes());
                out.extend_from_slice(&minor.to_le_bytes());
                out.extend_from_slice(&build.to_le_bytes());
                out.extend_from_slice(&rev.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&pk.to_le_bytes());
                out.extend_from_slice(&name.to_le_bytes());
                out.extend_from_slice(&culture.to_le_bytes());
            }
            // AssemblyRef rows (20 bytes: Version(8), Flags(4), PublicKeyOrToken(2), Name(2), Culture(2), HashValue(2)).
            for &((major, minor, build, rev), flags, pk, name, culture) in &self.assembly_refs {
                out.extend_from_slice(&major.to_le_bytes());
                out.extend_from_slice(&minor.to_le_bytes());
                out.extend_from_slice(&build.to_le_bytes());
                out.extend_from_slice(&rev.to_le_bytes());
                out.extend_from_slice(&flags.to_le_bytes());
                out.extend_from_slice(&pk.to_le_bytes());
                out.extend_from_slice(&name.to_le_bytes());
                out.extend_from_slice(&culture.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
            }
            // NestedClass rows.
            for &(inner, outer) in &self.nested_classes {
                out.extend_from_slice(&inner.to_le_bytes());
                out.extend_from_slice(&outer.to_le_bytes());
            }
            while out.len() % 4 != 0 {
                out.push(0);
            }
            out
        }

        fn build_pe_with_streams(streams: &[(&[u8], Vec<u8>)]) -> Vec<u8> {
            let mut md = Vec::new();
            md.extend_from_slice(&0x424A_5342u32.to_le_bytes()); // BSJB
            md.extend_from_slice(&1u16.to_le_bytes());
            md.extend_from_slice(&1u16.to_le_bytes());
            md.extend_from_slice(&0u32.to_le_bytes());
            let version = b"v4.0.30319\0\0";
            md.extend_from_slice(&(version.len() as u32).to_le_bytes());
            md.extend_from_slice(version);
            md.extend_from_slice(&0u16.to_le_bytes()); // Flags
            md.extend_from_slice(&(streams.len() as u16).to_le_bytes());

            let header_bytes: usize = streams
                .iter()
                .map(|(name, _)| 8 + ((name.len() + 4) & !3))
                .sum();
            let mut data_offset = md.len() + header_bytes;
            let mut aligned_payloads = Vec::with_capacity(streams.len());
            for (name, payload) in streams {
                let mut padded = payload.clone();
                while padded.len() % 4 != 0 {
                    padded.push(0);
                }
                md.extend_from_slice(&(data_offset as u32).to_le_bytes());
                md.extend_from_slice(&(padded.len() as u32).to_le_bytes());
                md.extend_from_slice(name);
                let pad_len = ((name.len() + 4) & !3) - name.len();
                md.resize(md.len() + pad_len, 0);
                data_offset += padded.len();
                aligned_payloads.push(padded);
            }
            for payload in aligned_payloads {
                md.extend_from_slice(&payload);
            }

            let mut section = Vec::with_capacity(72 + md.len());
            section.extend_from_slice(&72u32.to_le_bytes()); // IMAGE_COR20_HEADER.cb
            section.extend_from_slice(&2u16.to_le_bytes());
            section.extend_from_slice(&5u16.to_le_bytes());
            section.extend_from_slice(&(0x2000u32 + 72).to_le_bytes()); // MetaData.VirtualAddress
            section.extend_from_slice(&(md.len() as u32).to_le_bytes()); // MetaData.Size
            section.resize(72, 0);
            section.extend_from_slice(&md);

            let mut pe = vec![0u8; 0x200];
            pe[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes());
            pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
            pe[0x80..0x84].copy_from_slice(&0x0000_4550u32.to_le_bytes());
            // COFF File Header at 0x84.
            pe[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
            pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections
            pe[0x94..0x96].copy_from_slice(&224u16.to_le_bytes()); // SizeOfOptionalHeader
            pe[0x96..0x98].copy_from_slice(&0x2102u16.to_le_bytes());
            // Optional Header PE32 at 0x98.
            pe[0x98..0x9A].copy_from_slice(&0x010Bu16.to_le_bytes());
            pe[0x98 + 92..0x98 + 96].copy_from_slice(&16u32.to_le_bytes());
            let com_dir = 0x98 + 96 + 14 * 8;
            pe[com_dir..com_dir + 4].copy_from_slice(&0x2000u32.to_le_bytes());
            pe[com_dir + 4..com_dir + 8].copy_from_slice(&72u32.to_le_bytes());
            // Section header at 0x178.
            pe[0x178..0x17E].copy_from_slice(b".text\0");
            pe[0x178 + 8..0x178 + 12].copy_from_slice(&(section.len() as u32).to_le_bytes());
            pe[0x178 + 12..0x178 + 16].copy_from_slice(&0x2000u32.to_le_bytes());
            pe[0x178 + 16..0x178 + 20].copy_from_slice(&(section.len() as u32).to_le_bytes());
            pe[0x178 + 20..0x178 + 24].copy_from_slice(&0x200u32.to_le_bytes());
            pe.extend_from_slice(&section);
            pe
        }

        fn build_pe(&self) -> Vec<u8> {
            let mut strings = self.strings.clone();
            while strings.len() % 4 != 0 {
                strings.push(0);
            }
            let mut blobs = self.blobs.clone();
            while blobs.len() % 4 != 0 {
                blobs.push(0);
            }
            Self::build_pe_with_streams(&[
                (b"#~", self.build_tables_stream()),
                (b"#Strings", strings),
                (b"#Blob", blobs),
                (b"#GUID", vec![0u8; 16]),
            ])
        }
    }

    #[test]
    fn nested_field_signatures_resolve_exact_typedef_and_typeref_across_shadowed_names() {
        let mut fixture = WinmdFixture::new();
        let value_type_ref = fixture.add_type_ref(0, "System", "ValueType");
        let extends_value_type = (value_type_ref << 2) | 1;
        let same_module = WinmdFixture::encode_scope_module(1);
        let outer_ref = fixture.add_type_ref(same_module, "Test", "Outer");
        let outer_union_ref = fixture.add_type_ref(
            WinmdFixture::encode_scope_typeref(outer_ref),
            "",
            "_Anonymous_e__Union",
        );
        let inner_ref =
            fixture.add_type_ref(WinmdFixture::encode_scope_typeref(outer_ref), "", "Inner");
        let inner_union_ref = fixture.add_type_ref(
            WinmdFixture::encode_scope_typeref(inner_ref),
            "",
            "_Anonymous_e__Union",
        );

        let amb_outer_ref = fixture.add_type_ref(same_module, "Test", "AmbiguousOuter");
        let amb_dup_ref =
            fixture.add_type_ref(WinmdFixture::encode_scope_typeref(amb_outer_ref), "", "Dup");

        let seq_public = 0x0000_0009u32; // Public | SequentialLayout
        let seq_nested = 0x0000_000Au32; // NestedPublic | SequentialLayout
        let exp_nested = 0x0000_0012u32; // NestedPublic | ExplicitLayout

        // Pre-allocate exact RIDs:
        // RID 2: Test.Outer
        // RID 3: Test.Outer+_Anonymous_e__Union { outer_u64: U64 }
        // RID 4: Test.Outer+Inner { inner_by_def, outer_by_def, outer_by_ref, inner_by_ref }
        // RID 5: Test.Outer+Inner+_Anonymous_e__Union { inner_u8: U8 }
        let outer_rid = fixture.add_type_def(
            seq_public,
            "Test",
            "Outer",
            extends_value_type,
            &[(
                "inner",
                vec![0x06, 0x11, WinmdFixture::encode_typedef_or_ref_def(4)],
            )],
        );
        assert_eq!(outer_rid, 2);
        let outer_union_rid = fixture.add_type_def(
            exp_nested,
            "",
            "_Anonymous_e__Union",
            extends_value_type,
            &[("outer_u64", vec![0x06, 0x0B])], // ELEMENT_TYPE_U8
        );
        assert_eq!(outer_union_rid, 3);
        let inner_rid = fixture.add_type_def(
            seq_nested,
            "",
            "Inner",
            extends_value_type,
            &[
                (
                    "inner_by_def",
                    vec![0x06, 0x11, WinmdFixture::encode_typedef_or_ref_def(5)],
                ),
                (
                    "outer_by_def",
                    vec![0x06, 0x11, WinmdFixture::encode_typedef_or_ref_def(3)],
                ),
                (
                    "outer_by_ref",
                    vec![
                        0x06,
                        0x11,
                        WinmdFixture::encode_typedef_or_ref_ref(outer_union_ref),
                    ],
                ),
                (
                    "inner_by_ref",
                    vec![
                        0x06,
                        0x11,
                        WinmdFixture::encode_typedef_or_ref_ref(inner_union_ref),
                    ],
                ),
            ],
        );
        assert_eq!(inner_rid, 4);
        let inner_union_rid = fixture.add_type_def(
            exp_nested,
            "",
            "_Anonymous_e__Union",
            extends_value_type,
            &[("inner_u8", vec![0x06, 0x05])], // ELEMENT_TYPE_U1
        );
        assert_eq!(inner_union_rid, 5);
        fixture.add_nested(outer_union_rid, outer_rid);
        fixture.add_nested(inner_rid, outer_rid);
        fixture.add_nested(inner_union_rid, inner_rid);

        // Ambiguous outer with two same-named nested children referenced via TypeRef.
        let amb_outer_rid = fixture.add_type_def(
            seq_public,
            "Test",
            "AmbiguousOuter",
            extends_value_type,
            &[(
                "amb",
                vec![
                    0x06,
                    0x11,
                    WinmdFixture::encode_typedef_or_ref_ref(amb_dup_ref),
                ],
            )],
        );
        let dup1_rid = fixture.add_type_def(
            seq_nested,
            "",
            "Dup",
            extends_value_type,
            &[("a", vec![0x06, 0x08])],
        );
        let dup2_rid = fixture.add_type_def(
            seq_nested,
            "",
            "Dup",
            extends_value_type,
            &[("b", vec![0x06, 0x0B])],
        );
        fixture.add_nested(dup1_rid, amb_outer_rid);
        fixture.add_nested(dup2_rid, amb_outer_rid);

        let context = MetadataContext::from_bytes(vec![fixture.build_pe()]).unwrap();
        let mapped = map_named(&context, "Test", "Outer", &mut Vec::new());
        let RawBaseType::Named {
            kind: RawNamedKind::NativeStruct {
                layout: outer_layout,
            },
            ..
        } = mapped.base
        else {
            panic!("Test.Outer must parse as NativeStruct");
        };
        let RawBaseType::Named {
            name: inner_name,
            kind: RawNamedKind::NativeStruct {
                layout: inner_layout,
            },
            ..
        } = &outer_layout.variants[0].fields[0].typ.base
        else {
            panic!("Outer.inner must resolve to Test.Outer+Inner");
        };
        assert_eq!(inner_name, "Outer+Inner");
        let inner_fields = &inner_layout.variants[0].fields;

        let check_field = |field_name: &str,
                           expected_identity: &str,
                           expected_member: &str,
                           expected_scalar: RawScalar| {
            let field = inner_fields
                .iter()
                .find(|candidate| candidate.name == field_name)
                .unwrap_or_else(|| panic!("missing field {field_name}"));
            let RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::NativeStruct { layout },
            } = &field.typ.base
            else {
                panic!(
                    "{field_name} must resolve to NativeStruct, got {:?}",
                    field.typ
                );
            };
            assert_eq!(namespace, "Test", "{field_name}");
            assert_eq!(name, expected_identity, "{field_name}");
            assert_eq!(layout.variants[0].fields.len(), 1, "{field_name}");
            assert_eq!(
                layout.variants[0].fields[0].name, expected_member,
                "{field_name}"
            );
            assert_eq!(
                layout.variants[0].fields[0].typ.base,
                RawBaseType::Scalar(expected_scalar),
                "{field_name}"
            );
        };

        check_field(
            "inner_by_def",
            "Outer+Inner+_Anonymous_e__Union",
            "inner_u8",
            RawScalar::U8,
        );
        check_field(
            "outer_by_def",
            "Outer+_Anonymous_e__Union",
            "outer_u64",
            RawScalar::U64,
        );
        check_field(
            "outer_by_ref",
            "Outer+_Anonymous_e__Union",
            "outer_u64",
            RawScalar::U64,
        );
        check_field(
            "inner_by_ref",
            "Outer+Inner+_Anonymous_e__Union",
            "inner_u8",
            RawScalar::U8,
        );

        // Ambiguous same-named nested TypeRef must fail closed to Unknown.
        let amb_mapped = map_named(&context, "Test", "AmbiguousOuter", &mut Vec::new());
        let RawBaseType::Named {
            kind: RawNamedKind::NativeStruct { layout: amb_layout },
            ..
        } = amb_mapped.base
        else {
            panic!("Test.AmbiguousOuter must parse as NativeStruct");
        };
        assert!(matches!(
            amb_layout.variants[0].fields[0].typ.base,
            RawBaseType::Named {
                kind: RawNamedKind::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn nested_typeref_enforces_terminal_resolution_scope_across_loaded_winmds() {
        // Verify standard ECMA-335 mscorlib public-key -> token test vector.
        let mscorlib_key = [0u8, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0];
        let mscorlib_token = [0xB7u8, 0x7A, 0x5C, 0x56, 0x19, 0x34, 0xE0, 0x89];
        assert_eq!(ecma335_public_key_token(&mscorlib_key), mscorlib_token);

        let seq_public = 0x0000_0009u32;
        let seq_nested = 0x0000_000Au32;

        // File B ("OtherAsm" v2.0.0.0 en-US, signed with mscorlib_key, Module="Other.winmd")
        // defines Test.Target + Test.Target+_Inner { from_other: U64 }.
        let mut other = WinmdFixture::new();
        other.set_module_name("Other.winmd");
        other.set_assembly("OtherAsm", (2, 0, 0, 0), "en-US", &mscorlib_key);
        let other_vt = other.add_type_ref(0, "System", "ValueType");
        let other_ext = (other_vt << 2) | 1;
        let target_rid = other.add_type_def(seq_public, "Test", "Target", other_ext, &[]);
        let inner_rid = other.add_type_def(
            seq_nested,
            "",
            "_Inner",
            other_ext,
            &[("from_other", vec![0x06, 0x0B])], // U64
        );
        other.add_nested(inner_rid, target_rid);

        // File C (secondary module "Part2.winmd" with no Assembly row) defines
        // Test.Target + Test.Target+_Inner; cross-file ModuleRef must fail closed.
        let mut part2 = WinmdFixture::new();
        part2.set_module_name("Part2.winmd");
        let p2_vt = part2.add_type_ref(0, "System", "ValueType");
        let p2_ext = (p2_vt << 2) | 1;
        let p2_target_rid = part2.add_type_def(seq_public, "Test", "Target", p2_ext, &[]);
        let p2_inner_rid = part2.add_type_def(
            seq_nested,
            "",
            "_Inner",
            p2_ext,
            &[("from_part2", vec![0x06, 0x07])], // U16
        );
        part2.add_nested(p2_inner_rid, p2_target_rid);

        // File A ("CallerAsm" v1.0.0.0, Module="Caller.winmd") exercises full
        // AssemblyRef identity checks (name, version, culture, token, full key),
        // cross-file ModuleRef fail-closed rejection, and same-file ModuleRef.
        let mut caller = WinmdFixture::new();
        caller.set_module_name("Caller.winmd");
        caller.set_assembly("CallerAsm", (1, 0, 0, 0), "", &[]);
        let missing_asm =
            caller.add_assembly_ref("MissingAsm", (2, 0, 0, 0), "en-US", 0, &mscorlib_token);
        let wrong_version_asm =
            caller.add_assembly_ref("OtherAsm", (1, 0, 0, 0), "en-US", 0, &mscorlib_token);
        let wrong_culture_asm =
            caller.add_assembly_ref("OtherAsm", (2, 0, 0, 0), "fr-FR", 0, &mscorlib_token);
        let wrong_token_asm = caller.add_assembly_ref(
            "OtherAsm",
            (2, 0, 0, 0),
            "en-US",
            0,
            &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88],
        );
        let unsigned_ref_to_signed_asm =
            caller.add_assembly_ref("OtherAsm", (2, 0, 0, 0), "en-US", 0, &[]);
        let matching_asm_token =
            caller.add_assembly_ref("OtherAsm", (2, 0, 0, 0), "en-US", 0, &mscorlib_token);
        let matching_asm_full_key =
            caller.add_assembly_ref("OtherAsm", (2, 0, 0, 0), "en-US", 0x0001, &mscorlib_key);
        let missing_mod = caller.add_module_ref("Missing.winmd");
        let cross_asm_mod = caller.add_module_ref("Other.winmd");
        let cross_file_mod = caller.add_module_ref("Part2.winmd");
        let self_mod = caller.add_module_ref("Caller.winmd");
        let caller_vt = caller.add_type_ref(0, "System", "ValueType");
        let caller_ext = (caller_vt << 2) | 1;
        let self_target_rid =
            caller.add_type_def(seq_public, "Test", "LocalTarget", caller_ext, &[]);
        let self_inner_rid = caller.add_type_def(
            seq_nested,
            "",
            "_LocalInner",
            caller_ext,
            &[("from_self", vec![0x06, 0x07])], // U16
        );
        caller.add_nested(self_inner_rid, self_target_rid);

        let make_nested_ref = |fixture: &mut WinmdFixture,
                               scope: u16,
                               outer_name: &str,
                               inner_name: &str|
         -> Vec<u8> {
            let outer = fixture.add_type_ref(scope, "Test", outer_name);
            let leaf =
                fixture.add_type_ref(WinmdFixture::encode_scope_typeref(outer), "", inner_name);
            vec![0x06, 0x11, WinmdFixture::encode_typedef_or_ref_ref(leaf)]
        };
        let specs = [
            (
                "missing_asm",
                WinmdFixture::encode_scope_assemblyref(missing_asm),
                "Target",
                "_Inner",
            ),
            (
                "wrong_version_asm",
                WinmdFixture::encode_scope_assemblyref(wrong_version_asm),
                "Target",
                "_Inner",
            ),
            (
                "wrong_culture_asm",
                WinmdFixture::encode_scope_assemblyref(wrong_culture_asm),
                "Target",
                "_Inner",
            ),
            (
                "wrong_token_asm",
                WinmdFixture::encode_scope_assemblyref(wrong_token_asm),
                "Target",
                "_Inner",
            ),
            (
                "unsigned_ref_to_signed_asm",
                WinmdFixture::encode_scope_assemblyref(unsigned_ref_to_signed_asm),
                "Target",
                "_Inner",
            ),
            (
                "matching_asm_token",
                WinmdFixture::encode_scope_assemblyref(matching_asm_token),
                "Target",
                "_Inner",
            ),
            (
                "matching_asm_full_key",
                WinmdFixture::encode_scope_assemblyref(matching_asm_full_key),
                "Target",
                "_Inner",
            ),
            (
                "missing_mod",
                WinmdFixture::encode_scope_moduleref(missing_mod),
                "Target",
                "_Inner",
            ),
            (
                "cross_asm_mod",
                WinmdFixture::encode_scope_moduleref(cross_asm_mod),
                "Target",
                "_Inner",
            ),
            (
                "cross_file_mod",
                WinmdFixture::encode_scope_moduleref(cross_file_mod),
                "Target",
                "_Inner",
            ),
            (
                "self_mod",
                WinmdFixture::encode_scope_moduleref(self_mod),
                "LocalTarget",
                "_LocalInner",
            ),
            (
                "same_file",
                WinmdFixture::encode_scope_module(1),
                "Target",
                "_Inner",
            ),
            ("null_scope", 0u16, "Target", "_Inner"),
        ];
        let caller_fields = specs
            .iter()
            .map(|&(name, scope, outer_name, inner_name)| {
                (
                    name,
                    make_nested_ref(&mut caller, scope, outer_name, inner_name),
                )
            })
            .collect::<Vec<_>>();
        caller.add_type_def(seq_public, "Test", "Caller", caller_ext, &caller_fields);

        let context = MetadataContext::from_bytes(vec![
            caller.build_pe(),
            other.build_pe(),
            part2.build_pe(),
        ])
        .unwrap();
        let mapped = map_named(&context, "Test", "Caller", &mut Vec::new());
        let RawBaseType::Named {
            kind: RawNamedKind::NativeStruct { layout },
            ..
        } = mapped.base
        else {
            panic!("Test.Caller must parse as NativeStruct");
        };
        let fields = &layout.variants[0].fields;
        let field = |name: &str| {
            fields
                .iter()
                .find(|candidate| candidate.name == name)
                .unwrap_or_else(|| panic!("missing field {name}"))
        };

        // Absent assembly, version/culture/key mismatch, any cross-file ModuleRef,
        // same-file Module (target not in File A), and null scope MUST fail closed.
        for name in [
            "missing_asm",
            "wrong_version_asm",
            "wrong_culture_asm",
            "wrong_token_asm",
            "unsigned_ref_to_signed_asm",
            "missing_mod",
            "cross_asm_mod",
            "cross_file_mod",
            "same_file",
            "null_scope",
        ] {
            assert!(
                matches!(
                    field(name).typ.base,
                    RawBaseType::Named {
                        kind: RawNamedKind::Unknown,
                        ..
                    }
                ),
                "{name} must fail closed, got {:?}",
                field(name).typ
            );
        }

        // Exact matching AssemblyRef (both 8-byte SHA-1 token and full key) resolves to File B.
        for name in ["matching_asm_token", "matching_asm_full_key"] {
            assert!(
                matches!(
                    &field(name).typ.base,
                    RawBaseType::Named {
                        namespace,
                        name: resolved_name,
                        kind: RawNamedKind::NativeStruct { layout },
                    } if namespace == "Test"
                        && resolved_name == "Target+_Inner"
                        && layout.variants[0].fields.len() == 1
                        && layout.variants[0].fields[0].name == "from_other"
                        && layout.variants[0].fields[0].typ.base == RawBaseType::Scalar(RawScalar::U64)
                ),
                "{name} must resolve to File B's Test.Target+_Inner, got {:?}",
                field(name).typ
            );
        }

        // ModuleRef naming the same file's own Module.Name resolves within File A.
        assert!(
            matches!(
                &field("self_mod").typ.base,
                RawBaseType::Named {
                    namespace,
                    name: resolved_name,
                    kind: RawNamedKind::NativeStruct { layout },
                } if namespace == "Test"
                    && resolved_name == "LocalTarget+_LocalInner"
                    && layout.variants[0].fields.len() == 1
                    && layout.variants[0].fields[0].name == "from_self"
                    && layout.variants[0].fields[0].typ.base == RawBaseType::Scalar(RawScalar::U16)
            ),
            "self_mod must resolve to File A's Test.LocalTarget+_LocalInner, got {:?}",
            field("self_mod").typ
        );
    }

    #[test]
    fn pe_metadata_table_count_parser_rejects_malformed_inputs_without_panicking() {
        assert!(parse_pe_metadata_info(&[]).is_err());
        assert!(parse_pe_metadata_info(b"MZ").is_err());
        assert!(parse_pe_metadata_info(&vec![0u8; 256]).is_err());
        let mut fake_mz = vec![0u8; 128];
        fake_mz[0] = b'M';
        fake_mz[1] = b'Z';
        fake_mz[0x3C..0x40].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        assert!(parse_pe_metadata_info(&fake_mz).is_err());

        let base = WinmdFixture::new();
        let tables = base.build_tables_stream();

        // 1. Uncompressed `#-` stream is rejected cleanly instead of panicking in reader::File::new.
        let minus_pe = WinmdFixture::build_pe_with_streams(&[
            (b"#-", tables.clone()),
            (b"#Strings", vec![0u8; 4]),
            (b"#Blob", vec![0u8; 4]),
            (b"#GUID", vec![0u8; 16]),
        ]);
        let err = MetadataContext::from_bytes(vec![minus_pe.clone()])
            .err()
            .unwrap();
        assert!(err.contains("#-"), "{err}");

        // 2. Duplicate `#~` streams are rejected cleanly.
        let dup_pe = WinmdFixture::build_pe_with_streams(&[
            (b"#~", tables.clone()),
            (b"#~", tables.clone()),
            (b"#Strings", vec![0u8; 4]),
            (b"#Blob", vec![0u8; 4]),
            (b"#GUID", vec![0u8; 16]),
        ]);
        let err = MetadataContext::from_bytes(vec![dup_pe]).err().unwrap();
        assert!(err.contains("duplicate #~"), "{err}");

        // 3. Truncated `#~` header is rejected cleanly.
        let trunc_pe = WinmdFixture::build_pe_with_streams(&[
            (b"#~", tables[..16].to_vec()),
            (b"#Strings", vec![0u8; 4]),
            (b"#Blob", vec![0u8; 4]),
            (b"#GUID", vec![0u8; 16]),
        ]);
        let err = MetadataContext::from_bytes(vec![trunc_pe]).err().unwrap();
        assert!(err.contains("truncated #~"), "{err}");

        // 4. Truncated TypeDef table with 0 NestedClass rows fails closed in BOTH
        //    MetadataContext and FlatFunctionIndex (shared validated intake).
        let mut with_typedefs = WinmdFixture::new();
        let vt = with_typedefs.add_type_ref(0, "System", "ValueType");
        let ext = (vt << 2) | 1;
        with_typedefs.add_type_def(0x09, "Test", "TruncatedA", ext, &[]);
        with_typedefs.add_type_def(0x09, "Test", "TruncatedB", ext, &[]);
        let full_tables = with_typedefs.build_tables_stream();
        // Keep the 24-byte header + 12-byte row-count array + Module(10) + TypeRef(6),
        // then cut off mid-TypeDef table (3 TypeDef rows need 42 bytes, leave only 12).
        let truncated_typedef_tables = full_tables[..(24 + 12 + 10 + 6 + 12)].to_vec();
        let mut strings = with_typedefs.strings.clone();
        while strings.len() % 4 != 0 {
            strings.push(0);
        }
        let truncated_typedef_pe = WinmdFixture::build_pe_with_streams(&[
            (b"#~", truncated_typedef_tables),
            (b"#Strings", strings),
            (b"#Blob", vec![0u8; 4]),
            (b"#GUID", vec![0u8; 16]),
        ]);
        let err = MetadataContext::from_bytes(vec![truncated_typedef_pe.clone()])
            .err()
            .unwrap();
        assert!(err.contains("truncated #~ table 0x02"), "{err}");

        let temp_path = std::env::temp_dir().join(format!(
            "dynwinrt-win32-truncated-typedef-{}.winmd",
            std::process::id()
        ));
        std::fs::write(&temp_path, &truncated_typedef_pe).unwrap();
        let routing_err = FlatFunctionIndex::new(temp_path.to_str().unwrap())
            .has_flat_functions("Test", "TruncatedA")
            .unwrap_err();
        let _ = std::fs::remove_file(&temp_path);
        assert!(
            routing_err.contains("truncated #~ table 0x02"),
            "{routing_err}"
        );

        let minus_path = std::env::temp_dir().join(format!(
            "dynwinrt-win32-uncompressed-minus-{}.winmd",
            std::process::id()
        ));
        std::fs::write(&minus_path, &minus_pe).unwrap();
        let minus_routing_err = FlatFunctionIndex::new(minus_path.to_str().unwrap())
            .has_flat_functions("Test", "Apis")
            .unwrap_err();
        let _ = std::fs::remove_file(&minus_path);
        assert!(minus_routing_err.contains("#-"), "{minus_routing_err}");

        // 5. Out-of-bounds TypeDef.TypeNamespace #Strings index (in an otherwise well-sized
        //    #~ table) fails closed cleanly in BOTH MetadataContext and FlatFunctionIndex
        //    instead of panicking inside windows_metadata::reader::Index::new.
        let mut bad_str_fixture = WinmdFixture::new();
        let vt = bad_str_fixture.add_type_ref(0, "System", "ValueType");
        let ext = (vt << 2) | 1;
        bad_str_fixture.add_type_def(0x09, "Test", "BadNs", ext, &[]);
        // Corrupt TypeDef row 1's TypeNamespace index (column 2) past #Strings length.
        bad_str_fixture.type_defs[1].2 = 0x7FFF;
        let bad_str_pe = bad_str_fixture.build_pe();
        let err = MetadataContext::from_bytes(vec![bad_str_pe.clone()])
            .err()
            .unwrap();
        assert!(err.contains("string heap index out of bounds"), "{err}");

        let bad_str_path = std::env::temp_dir().join(format!(
            "dynwinrt-win32-oob-typedef-str-{}.winmd",
            std::process::id()
        ));
        std::fs::write(&bad_str_path, &bad_str_pe).unwrap();
        let bad_str_routing_err = FlatFunctionIndex::new(bad_str_path.to_str().unwrap())
            .has_flat_functions("Test", "BadNs")
            .unwrap_err();
        let _ = std::fs::remove_file(&bad_str_path);
        assert!(
            bad_str_routing_err.contains("string heap index out of bounds"),
            "{bad_str_routing_err}"
        );

        // 4. Out-of-bounds stream extent exceeding CLR metadata directory size is rejected.
        let mut oob_stream = base.build_pe();
        // First stream header is at section(0x200) + clr(72) + bsjb(32) = 0x268; +4 is stream_len.
        let stream_len_off = 0x200 + 72 + 32 + 4;
        oob_stream[stream_len_off..stream_len_off + 4]
            .copy_from_slice(&0x0010_0000u32.to_le_bytes());
        let err = MetadataContext::from_bytes(vec![oob_stream]).err().unwrap();
        assert!(err.contains("beyond CLR metadata directory"), "{err}");

        // 5. Out-of-bounds CLR metadata directory exceeding section/file size is rejected.
        let mut oob_dir = base.build_pe();
        let md_size_off = 0x200 + 12;
        oob_dir[md_size_off..md_size_off + 4].copy_from_slice(&0x0010_0000u32.to_le_bytes());
        let err = MetadataContext::from_bytes(vec![oob_dir]).err().unwrap();
        assert!(err.contains("exceeds section/file bounds"), "{err}");

        // 5b. Non-standard PE SizeOfOptionalHeader (e.g., 228 != 224 for PE32) is rejected
        //     so preflight never reads a different section table than windows-metadata.
        let mut odd_opt = base.build_pe();
        odd_opt[0x94..0x96].copy_from_slice(&228u16.to_le_bytes());
        let err = MetadataContext::from_bytes(vec![odd_opt]).err().unwrap();
        assert!(
            err.contains("PE optional header size does not match"),
            "{err}"
        );

        // 5c. RVA range exceeding section VirtualSize (even when SizeOfRawData is larger)
        //     is rejected to match windows-metadata's VirtualSize-only section lookup.
        let mut small_vsize = base.build_pe();
        small_vsize[0x178 + 8..0x178 + 12].copy_from_slice(&80u32.to_le_bytes());
        let err = MetadataContext::from_bytes(vec![small_vsize])
            .err()
            .unwrap();
        assert!(err.contains("exceeds section/file bounds"), "{err}");

        // 6. Malformed NestedClass rows (zero RID, out-of-range RID, self-enclosing, duplicate, cycle)
        //    all return explicit Err instead of silently skipping rows.
        for (label, rows) in [
            ("zero inner RID", vec![(0u16, 1u16)]),
            ("zero outer RID", vec![(2u16, 0u16)]),
            ("out-of-range inner RID", vec![(99u16, 2u16)]),
            ("out-of-range outer RID", vec![(2u16, 99u16)]),
            ("self-enclosing", vec![(2u16, 2u16)]),
            ("duplicate inner", vec![(3u16, 2u16), (3u16, 2u16)]),
            ("cyclic hierarchy", vec![(2u16, 3u16), (3u16, 2u16)]),
        ] {
            let mut bad = WinmdFixture::new();
            let vt = bad.add_type_ref(0, "System", "ValueType");
            let ext = (vt << 2) | 1;
            bad.add_type_def(0x09, "Test", "A", ext, &[]);
            bad.add_type_def(0x0A, "", "B", ext, &[]);
            for (inner, outer) in rows {
                bad.add_nested(inner, outer);
            }
            let result = MetadataContext::from_bytes(vec![bad.build_pe()]);
            assert!(
                result.is_err(),
                "{label} must fail closed instead of silently skipping NestedClass rows"
            );
        }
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

    #[test]
    fn apis_constants_extract_literals_handles_and_strings_from_winmd() {
        let Some(winmd) = configured_winmd() else {
            return;
        };
        let all = parse_all_apis(&winmd).unwrap();
        let find = |ns: &str, name: &str| {
            all.iter()
                .find(|a| a.namespace == ns && a.class_name == "Apis")
                .and_then(|a| a.constants.iter().find(|c| c.name == name))
                .cloned()
        };

        // Registry predefined HKEY handle constants (exact signed value from [ConstantAttribute])
        let hklm = find("Windows.Win32.System.Registry", "HKEY_LOCAL_MACHINE")
            .expect("HKEY_LOCAL_MACHINE");
        assert_eq!(
            hklm.value,
            RawConstantValue::Handle {
                namespace: "Windows.Win32.System.Registry".into(),
                name: "HKEY".into(),
                value: RawHandleConstant::Signed(-2_147_483_646),
            }
        );
        let hkcu =
            find("Windows.Win32.System.Registry", "HKEY_CURRENT_USER").expect("HKEY_CURRENT_USER");
        assert_eq!(
            hkcu.value,
            RawConstantValue::Handle {
                namespace: "Windows.Win32.System.Registry".into(),
                name: "HKEY".into(),
                value: RawHandleConstant::Signed(-2_147_483_647),
            }
        );

        // Foundation constants
        let max_path = find("Windows.Win32.Foundation", "MAX_PATH").expect("MAX_PATH");
        assert_eq!(max_path.value, RawConstantValue::U32(260));
        let invalid_handle =
            find("Windows.Win32.Foundation", "INVALID_HANDLE_VALUE").expect("INVALID_HANDLE_VALUE");
        assert_eq!(
            invalid_handle.value,
            RawConstantValue::Handle {
                namespace: "Windows.Win32.Foundation".into(),
                name: "HANDLE".into(),
                value: RawHandleConstant::Signed(-1),
            }
        );

        // Threading constants
        let infinite = find("Windows.Win32.System.Threading", "INFINITE").expect("INFINITE");
        assert_eq!(infinite.value, RawConstantValue::U32(u32::MAX));

        // WindowsAndMessaging handle & integer constants
        let hwnd_top = find("Windows.Win32.UI.WindowsAndMessaging", "HWND_TOP").expect("HWND_TOP");
        assert_eq!(
            hwnd_top.value,
            RawConstantValue::Handle {
                namespace: "Windows.Win32.Foundation".into(),
                name: "HWND".into(),
                value: RawHandleConstant::Unsigned(0),
            }
        );
        let hwnd_topmost =
            find("Windows.Win32.UI.WindowsAndMessaging", "HWND_TOPMOST").expect("HWND_TOPMOST");
        assert_eq!(
            hwnd_topmost.value,
            RawConstantValue::Handle {
                namespace: "Windows.Win32.Foundation".into(),
                name: "HWND".into(),
                value: RawHandleConstant::Signed(-1),
            }
        );
        let s_ok = find("Windows.Win32.Foundation", "S_OK").expect("S_OK");
        assert_eq!(s_ok.value, RawConstantValue::I32(0));
        let e_fail = find("Windows.Win32.Foundation", "E_FAIL").expect("E_FAIL");
        assert_eq!(e_fail.value, RawConstantValue::I32(-2_147_467_259));

        // Complex / GUID-only constants fail closed (skipped, never misprojected).
        assert!(
            find(
                "Windows.Win32.Storage.FileSystem",
                "PARTITION_BASIC_DATA_GUID"
            )
            .is_none()
        );
        assert!(find("Windows.Win32.System.Threading", "CONDITION_VARIABLE_INIT").is_none());
        assert!(find("Windows.Win32.System.Threading", "SRWLOCK_INIT").is_none());

        let total: usize = all.iter().map(|a| a.constants.len()).sum();
        let handles: usize = all
            .iter()
            .flat_map(|a| &a.constants)
            .filter(|c| matches!(c.value, RawConstantValue::Handle { .. }))
            .count();
        let strings: usize = all
            .iter()
            .flat_map(|a| &a.constants)
            .filter(|c| matches!(c.value, RawConstantValue::String(_)))
            .count();
        let bigints: usize = all
            .iter()
            .flat_map(|a| &a.constants)
            .filter(|c| {
                matches!(
                    c.value,
                    RawConstantValue::I64(_)
                        | RawConstantValue::U64(_)
                        | RawConstantValue::Isize(_)
                        | RawConstantValue::Usize(_)
                )
            })
            .count();
        assert!(
            total > 70_000,
            "expected >70,000 Win32 Apis constants, got {total}"
        );
        assert!(
            handles > 100,
            "expected >100 branded handle constants, got {handles}"
        );
        assert!(
            strings > 6_000,
            "expected >6,000 string constants, got {strings}"
        );
        assert!(
            bigints > 400,
            "expected >400 64-bit constants, got {bigints}"
        );
    }

    #[test]
    fn malformed_constant_and_attribute_blobs_fail_closed_without_panicking() {
        // Direct bounded decoder checks for every truncated / malformed shape.
        assert_eq!(decode_ecma_constant_bytes(0x02, &[]), None);
        assert_eq!(decode_ecma_constant_bytes(0x02, &[2]), None);
        assert_eq!(decode_ecma_constant_bytes(0x02, &[1, 0]), None);
        assert_eq!(
            decode_ecma_constant_bytes(0x02, &[1]),
            Some(RawConstantValue::Bool(true))
        );
        assert_eq!(decode_ecma_constant_bytes(0x08, &[1, 2]), None);
        assert_eq!(decode_ecma_constant_bytes(0x09, &[1, 2, 3]), None);
        assert_eq!(decode_ecma_constant_bytes(0x0B, &[1, 2, 3, 4]), None);
        assert_eq!(
            decode_ecma_constant_bytes(0x0C, &f32::NAN.to_le_bytes()),
            None
        );
        assert_eq!(
            decode_ecma_constant_bytes(0x0D, &f64::INFINITY.to_le_bytes()),
            None
        );
        assert_eq!(decode_ecma_constant_bytes(0x0E, &[0x41, 0x00, 0x42]), None);
        assert_eq!(decode_ecma_constant_bytes(0x0E, &[0x00, 0xD8]), None);
        assert_eq!(decode_ecma_constant_bytes(0x12, &[0, 0, 0, 0]), None);

        assert_eq!(decode_constant_attribute_blob(&[]), None);
        assert_eq!(decode_constant_attribute_blob(&[0x01, 0x00]), None);
        assert_eq!(
            decode_constant_attribute_blob(&[0x02, 0x00, 0x01, b'0', 0x00, 0x00]),
            None
        );
        assert_eq!(
            decode_constant_attribute_blob(&[0x01, 0x00, 0xFF, 0x00, 0x00]),
            None
        );
        assert_eq!(
            decode_constant_attribute_blob(&[0x01, 0x00, 0x05, b'1', b'2']),
            None
        );
        assert_eq!(
            decode_constant_attribute_blob(&[0x01, 0x00, 0x02, 0xFF, 0xFE, 0x00, 0x00]),
            None
        );
        assert_eq!(
            decode_constant_attribute_blob(&[0x01, 0x00, 0x01, b'1', 0x01, 0x00]),
            None
        );
        assert_eq!(
            decode_constant_attribute_blob(&[0x01, 0x00, 0x02, b'-', b'1', 0x00, 0x00]),
            Some("-1".to_string())
        );

        // End-to-end synthetic WinMD with truncated Constant #Blob rows and
        // truncated/malformed Field signatures alongside valid constants.
        let mut fixture = WinmdFixture::new();
        let object_ref =
            fixture.add_type_ref(WinmdFixture::encode_scope_module(1), "System", "Object");
        let extends_object = u16::from(WinmdFixture::encode_typedef_or_ref_ref(object_ref));
        let ts_sig = fixture.add_blob(&[0x09]);
        fixture.type_specs.push(ts_sig);
        // TypeDefOrRef coded token for TypeSpec RID 1: (1 << 2) | 2 = 0x06
        let cmod_typespec_sig = vec![0x06, 0x20, 0x06, 0x09];
        // Public (0x0006) | Static (0x0010) | Literal (0x0040) | HasDefault (0x8000) = 0x8056
        let const_flags = 0x8056u16;
        let (_apis_rid, first_field_rid) = fixture.add_type_def_with_field_flags(
            0x0000_0001,
            "Tests.Malformed",
            "Apis",
            extends_object,
            &[
                (const_flags, "TRUNCATED_I32", vec![0x06, 0x08]),
                (const_flags, "TRUNCATED_U64", vec![0x06, 0x0B]),
                (const_flags, "ODD_UTF16", vec![0x06, 0x0E]),
                (const_flags, "TRUNCATED_VALUETYPE", vec![0x06, 0x11]),
                (
                    const_flags,
                    "TRUNCATED_VALUETYPE_TOKEN",
                    vec![0x06, 0x11, 0x80],
                ),
                (const_flags, "OOB_VALUETYPE_RID", vec![0x06, 0x11, 0x7C]),
                (const_flags, "TRAILING_SIG_BYTES", vec![0x06, 0x09, 0x00]),
                (const_flags, "TRUNCATED_CMOD", vec![0x06, 0x20, 0x80]),
                (const_flags, "CMOD_TYPESPEC", cmod_typespec_sig),
                (const_flags, "VALID_U32", vec![0x06, 0x09]),
                (const_flags, "VALID_STR", vec![0x06, 0x0E]),
            ],
        );
        fixture.add_field_constant(0x08, first_field_rid, &[0x01, 0x02]);
        fixture.add_field_constant(0x0B, first_field_rid + 1, &[0x01, 0x02, 0x03, 0x04]);
        fixture.add_field_constant(0x0E, first_field_rid + 2, &[b'A', 0x00, b'B']);
        fixture.add_field_constant(0x08, first_field_rid + 3, &1i32.to_le_bytes());
        fixture.add_field_constant(0x08, first_field_rid + 4, &2i32.to_le_bytes());
        fixture.add_field_constant(0x08, first_field_rid + 5, &3i32.to_le_bytes());
        fixture.add_field_constant(0x09, first_field_rid + 6, &4u32.to_le_bytes());
        fixture.add_field_constant(0x09, first_field_rid + 7, &5u32.to_le_bytes());
        fixture.add_field_constant(0x09, first_field_rid + 8, &6u32.to_le_bytes());
        fixture.add_field_constant(0x09, first_field_rid + 9, &260u32.to_le_bytes());
        fixture.add_field_constant(0x0E, first_field_rid + 10, &[b'O', 0x00, b'K', 0x00]);

        let bytes = fixture.build_pe();
        let dir =
            std::env::temp_dir().join(format!("dynwinrt-malformed-const-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let winmd_path = dir.join("malformed_constants.winmd");
        std::fs::write(&winmd_path, &bytes).unwrap();
        let context = MetadataContext::load(winmd_path.to_str().unwrap()).unwrap();
        let apis = context.get("Tests.Malformed", "Apis").next().unwrap();
        let constants = parse_container_constants(&context, &apis);

        let names: Vec<_> = constants.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["VALID_STR", "VALID_U32"]);
        assert_eq!(constants[0].value, RawConstantValue::String("OK".into()));
        assert_eq!(constants[1].value, RawConstantValue::U32(260));

        // OOB #Blob offset on Constant.Value fails cleanly in parse_pe_metadata_info before File::blob().
        let mut oob_const_fixture = WinmdFixture::new();
        let obj = oob_const_fixture.add_type_ref(
            WinmdFixture::encode_scope_module(1),
            "System",
            "Object",
        );
        let ext = u16::from(WinmdFixture::encode_typedef_or_ref_ref(obj));
        let (_, rid) = oob_const_fixture.add_type_def_with_field_flags(
            0x0000_0001,
            "Tests.BadBlob",
            "Apis",
            ext,
            &[(const_flags, "BAD_CONST_BLOB", vec![0x06, 0x09])],
        );
        oob_const_fixture.constants.push((0x09, rid << 2, 0x7FFF));
        let oob_const_err = parse_pe_metadata_info(&oob_const_fixture.build_pe())
            .expect_err("OOB Constant.Value #Blob index must return Err");
        assert!(oob_const_err.contains("#Blob"), "{oob_const_err}");

        // Truncated #Blob entry (compressed length extending beyond #Blob heap) on Constant.Value fails cleanly.
        let mut trunc_blob_fixture = WinmdFixture::new();
        let obj = trunc_blob_fixture.add_type_ref(
            WinmdFixture::encode_scope_module(1),
            "System",
            "Object",
        );
        let ext = u16::from(WinmdFixture::encode_typedef_or_ref_ref(obj));
        let (_, rid) = trunc_blob_fixture.add_type_def_with_field_flags(
            0x0000_0001,
            "Tests.TruncBlob",
            "Apis",
            ext,
            &[(const_flags, "TRUNC_CONST_BLOB", vec![0x06, 0x09])],
        );
        let bad_blob_offset = trunc_blob_fixture.blobs.len() as u16;
        trunc_blob_fixture.blobs.push(0x40); // claims 64 bytes, only 2 follow
        trunc_blob_fixture.blobs.extend_from_slice(&[0x01, 0x02]);
        trunc_blob_fixture
            .constants
            .push((0x09, rid << 2, bad_blob_offset));
        let trunc_blob_err = parse_pe_metadata_info(&trunc_blob_fixture.build_pe())
            .expect_err("truncated Constant.Value #Blob payload must return Err");
        assert!(trunc_blob_err.contains("#Blob"), "{trunc_blob_err}");

        // OOB #Blob offset on Field.Signature fails cleanly in parse_pe_metadata_info before File::blob().
        let mut oob_field_fixture = WinmdFixture::new();
        let obj = oob_field_fixture.add_type_ref(
            WinmdFixture::encode_scope_module(1),
            "System",
            "Object",
        );
        let ext = u16::from(WinmdFixture::encode_typedef_or_ref_ref(obj));
        let _ = oob_field_fixture.add_type_def_with_field_flags(
            0x0000_0001,
            "Tests.BadFieldSig",
            "Apis",
            ext,
            &[(const_flags, "BAD_SIG_BLOB", vec![0x06, 0x09])],
        );
        oob_field_fixture.fields[0].2 = 0x7FFF;
        let oob_field_err = parse_pe_metadata_info(&oob_field_fixture.build_pe())
            .expect_err("OOB Field.Signature #Blob index must return Err");
        assert!(oob_field_err.contains("#Blob"), "{oob_field_err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
