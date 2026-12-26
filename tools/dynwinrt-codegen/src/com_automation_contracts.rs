// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exact caller-storage contracts. Fingerprints are from the pre-projection
//! Win32Metadata 71.0.14-preview input pinned by the evidence catalog.

use super::{RawComMethod, RawEvidence, raw_method_fingerprint};
use crate::contract_registry::{ContractKind, ExactFamilyId, exact_method_entry_id};

#[derive(Clone, Copy)]
struct Declaration {
    namespace: &'static str,
    name: &'static str,
    iid: &'static str,
    header: &'static str,
}

const CLASS: Declaration = Declaration {
    namespace: "Windows.Win32.System.Wmi",
    name: "IWbemClassObject",
    iid: "dc12a681-737f-11cf-884d-00aa004b2e24",
    header: "wbemcli",
};
const QUALIFIERS: Declaration = Declaration {
    name: "IWbemQualifierSet",
    iid: "dc12a680-737f-11cf-884d-00aa004b2e24",
    ..CLASS
};
const LOCATOR: Declaration = Declaration {
    name: "IWbemLocator",
    iid: "dc12a687-737f-11cf-884d-00aa004b2e24",
    ..CLASS
};
const BAG: Declaration = Declaration {
    namespace: "Windows.Win32.System.Com.StructuredStorage",
    name: "IPropertyBag",
    iid: "55272a00-42cb-11ce-8135-00aa004bb851",
    header: "oaidl",
};
const READER: Declaration = Declaration {
    namespace: "Windows.Win32.Graphics.Imaging",
    name: "IWICMetadataReader",
    iid: "9204fe99-d8fc-4fd5-a001-9536b067a899",
    header: "wincodecsdk",
};
const WRITER: Declaration = Declaration {
    name: "IWICMetadataWriter",
    iid: "f7836e16-3be0-470b-86bb-160d0aecd7de",
    ..READER
};

#[derive(Clone, Copy, Default)]
pub(crate) struct Contract {
    pub outputs: &'static [usize],
    // Caller-selected VT_EMPTY only, never a caller's mutable Automation value.
    pub empty_inout: &'static [usize],
    pub nullable_inputs: &'static [usize],
    pub reserved_zero: Option<usize>,
    pub empty_status: Option<i32>,
    pub preserve_status: bool,
    pub qualifier_filter: bool,
    pub fingerprint: &'static str,
    reason: &'static str,
    header: &'static str,
}

impl Contract {
    fn classification(&self) -> (ExactFamilyId, ContractKind) {
        if self.preserve_status {
            (
                ExactFamilyId::SemanticHresult,
                ContractKind::SemanticHresult,
            )
        } else if self.outputs.is_empty()
            && self.empty_inout.is_empty()
            && !self.nullable_inputs.is_empty()
        {
            (ExactFamilyId::NullableInput, ContractKind::NullInput)
        } else {
            (
                ExactFamilyId::ParameterDirection,
                ContractKind::ParameterDirection,
            )
        }
    }

    pub(super) fn evidence(&self, raw: &RawComMethod) -> RawEvidence {
        let (family, kind) = self.classification();
        RawEvidence::exact_registry(
            exact_method_entry_id(
                family,
                &raw.declaring_namespace,
                &raw.declaring_interface,
                &raw.declaring_iid,
                &raw.metadata_name,
                raw.vtable_index,
            ),
            family,
            kind,
            self.reason,
            format!(
                "https://learn.microsoft.com/windows/win32/api/{0}/nf-{0}-{1}-{2}",
                self.header,
                raw.declaring_interface.to_ascii_lowercase(),
                raw.metadata_name.to_ascii_lowercase()
            ),
        )
    }
}

const DECLARATIONS: &[(Declaration, usize)] = &[
    (CLASS, 26),
    (QUALIFIERS, 9),
    (LOCATOR, 3),
    (BAG, 4),
    (READER, 8),
    (WRITER, 12),
];

fn contracts(
    decl: Declaration,
    last: usize,
) -> impl Iterator<Item = (usize, &'static str, Contract)> {
    (3..=last).filter_map(move |slot| contract(decl, slot).map(|(name, plan)| (slot, name, plan)))
}

pub(crate) fn entry_ids() -> impl Iterator<Item = String> {
    DECLARATIONS.iter().flat_map(|&(decl, last)| {
        contracts(decl, last).map(move |(slot, name, plan)| {
            exact_method_entry_id(
                plan.classification().0,
                decl.namespace,
                decl.name,
                decl.iid,
                name,
                slot,
            )
        })
    })
}

// A proven inherited slot is not evidence for a derived interface's additional
// methods (notably IWbemObjectAccess's property-handle buffers).
pub(crate) fn audited_target(raw: &RawComMethod, namespace: &str, name: &str, iid: &str) -> bool {
    let target = if raw.declaring_interface == READER.name && name == WRITER.name {
        WRITER
    } else {
        return namespace == raw.declaring_namespace
            && name == raw.declaring_interface
            && iid.eq_ignore_ascii_case(&raw.declaring_iid);
    };
    namespace == target.namespace && iid.eq_ignore_ascii_case(target.iid)
}

pub(crate) fn lookup(raw: &RawComMethod) -> Result<Option<Contract>, String> {
    let Some(&(decl, last)) = DECLARATIONS.iter().find(|(d, _)| {
        (raw.declaring_namespace == d.namespace && raw.declaring_interface == d.name)
            || raw.declaring_iid.eq_ignore_ascii_case(d.iid)
    }) else {
        return Ok(None);
    };
    let Some((slot, name, plan)) = contracts(decl, last)
        .find(|(slot, name, _)| *slot == raw.vtable_index || *name == raw.metadata_name)
    else {
        return Ok(None);
    };
    if raw.declaring_namespace != decl.namespace
        || raw.declaring_interface != decl.name
        || !raw.declaring_iid.eq_ignore_ascii_case(decl.iid)
        || name != raw.metadata_name
        || slot != raw.vtable_index
        || raw_method_fingerprint(raw) != plan.fingerprint
    {
        return Err(format!(
            "{}.{} requires exact contract evidence for its Automation call",
            raw.declaring_interface, raw.metadata_name
        ));
    }
    Ok(Some(plan))
}

fn contract(decl: Declaration, slot: usize) -> Option<(&'static str, Contract)> {
    let mut plan = Contract {
        header: decl.header,
        ..Default::default()
    };
    let (name, fingerprint, reason) = match (decl.name, slot) {
        ("IWbemClassObject", 4) => {
            plan.outputs = &[2];
            plan.reserved_zero = Some(1);
            (
                "Get",
                "90C2B6F0406DDE745B594C78F01C465679D5711165A18D029B17521F9C411D10",
                "Request all outputs, including a fresh VariantInit cell; caller clears pVal.",
            )
        }
        ("IWbemClassObject", 5) => {
            plan.nullable_inputs = &[2];
            plan.reserved_zero = Some(1);
            (
                "Put",
                "5473AFF58408B147F31184EA7A14D2C988F0DCBE62AB88F62E287E4E4F495073",
                "Borrow pVal or pass native NULL to set a null property.",
            )
        }
        ("IWbemClassObject", 6) => {
            plan.preserve_status = true;
            (
                "Delete",
                "DE0668D5AB9DD35D69E00BB711383928D0202FA557513ACABCD3E92941601FA8",
                "Preserve WBEM_S_RESET_TO_DEFAULT.",
            )
        }
        ("IWbemClassObject", 7) => {
            plan.nullable_inputs = &[0, 2];
            plan.qualifier_filter = true;
            (
                "GetNames",
                "B2F652AECE5550768CA1210F01215E012B0C2D76E742F10399EC9AB4B003ED3A",
                "The condition flags select required qualifier name and value inputs.",
            )
        }
        ("IWbemClassObject", 9) => {
            plan.outputs = &[1, 2, 3, 4];
            plan.enumeration();
            (
                "Next",
                "1FF36C97BD8E7030F008333EA9EF66BC2B5517DB2202457D13D8FE3F02835FBD",
                "Only S_OK returns an owned name, owned value, CIM type and flavor.",
            )
        }
        ("IWbemClassObject", 14) => {
            plan.reserved_zero = Some(0);
            (
                "SpawnDerivedClass",
                "2630C3CF8FC2A6C0B086E5369FEE3DDDE94FDE254D15E42FC41A591A3BF7DFD7",
                "lFlags is reserved and must be zero.",
            )
        }
        ("IWbemClassObject", 15) => {
            plan.reserved_zero = Some(0);
            (
                "SpawnInstance",
                "2552A41B2D6811B38B4E5723E4CCD39176EB4D74F2C5A7B7A6E987BECF052220",
                "lFlags is reserved and must be zero.",
            )
        }
        ("IWbemClassObject", 16) => {
            plan.preserve_status = true;
            (
                "CompareTo",
                "822DC51735C00C7F263938FCB280CF517C0C148419B92860DE3658FF9ABA7D3B",
                "Preserve WBEM_S_SAME and WBEM_S_DIFFERENT.",
            )
        }
        ("IWbemClassObject", 18) => {
            plan.preserve_status = true;
            (
                "InheritsFrom",
                "FD83FF4B990339EE1BAF38EC2D9287F0B426797B41512EC4C428475241F825C0",
                "Preserve WBEM_S_NO_ERROR and WBEM_S_FALSE.",
            )
        }
        ("IWbemClassObject", 19) => {
            plan.reserved_zero = Some(1);
            (
                "GetMethod",
                "9423F8B02654C9E044DC45B4A8A14087261E4A969416117F741831662B8ADBCE",
                "Request both signatures with zero flags; a missing signature is a null COM value.",
            )
        }
        ("IWbemClassObject", 20) => {
            plan.reserved_zero = Some(1);
            plan.nullable_inputs = &[2, 3];
            (
                "PutMethod",
                "021D0E36304BB785A586EAAC0A15BF782DD619BEBEB1963C4EF93B6532A2538B",
                "Both signatures may be NULL; flags must be zero.",
            )
        }
        ("IWbemClassObject", 23) => {
            plan.outputs = &[1];
            plan.enumeration();
            (
                "NextMethod",
                "3765A2A6F4874D680C8A51A5228E4D6E802F04639AD2209C5DAB80DE9300FCA5",
                "Only S_OK returns an owned name and two signature cells.",
            )
        }
        ("IWbemQualifierSet", 3) => {
            plan.outputs = &[2, 3];
            plan.reserved_zero = Some(1);
            (
                "Get",
                "2E216C0B4D9E6C1494D904C20FCB745BEB6108617B3097C2E6E163EF1846E0DF",
                "Request both fresh value and flavor outputs.",
            )
        }
        ("IWbemQualifierSet", 8) => {
            plan.outputs = &[1, 2, 3];
            plan.enumeration();
            (
                "Next",
                "4E2352BF553DFEFABD1F417004663338583AF076691FC2030DAADD6E9DEC7282",
                "Only S_OK returns an owned name, owned value and flavor.",
            )
        }
        ("IWbemLocator", 3) => {
            plan.nullable_inputs = &[1, 2, 3, 5, 6];
            (
                "ConnectServer",
                "26BD38531AC8023D701DCB1FC0142EDC1E8D081A17A4EB9B1C8262D68A260109",
                "Local connections use NULL credentials, locale, authority and optional context.",
            )
        }
        ("IPropertyBag", 3) => {
            plan.empty_inout = &[1];
            plan.nullable_inputs = &[2];
            (
                "Read",
                "7B7578F174331D8AC328731B847792828801F361AC81D76BC75434903BA670BA",
                "Request the native type with a fresh VT_EMPTY cell; pErrorLog may be NULL.",
            )
        }
        ("IWICMetadataReader", 6) => {
            plan.empty_inout = &[1, 2, 3];
            (
                "GetValueByIndex",
                "AE01FDB008E74FDD4B986742A7A5C781ECFA7F1E95FB494944742BEA7625AB00",
                "Request schema, id and value in independent empty PROPVARIANT cells.",
            )
        }
        ("IWICMetadataReader", 7) => {
            plan.empty_inout = &[2];
            plan.nullable_inputs = &[0];
            (
                "GetValue",
                "604DB63A6248797D842E36C36ABF21663A8AEAF3CCDBB95EA2B57B4B1514C58C",
                "Optional borrowed schema; receive the value in an empty PROPVARIANT.",
            )
        }
        ("IWICMetadataWriter", 9) => {
            plan.nullable_inputs = &[0];
            (
                "SetValue",
                "6FB695DE5DE5EA9E2960E7F236F07CFB7D992F4A77AECBFD85748E47606009BB",
                "The SDK marks the borrowed schema __RPC__in_opt.",
            )
        }
        ("IWICMetadataWriter", 10) => {
            plan.nullable_inputs = &[1];
            (
                "SetValueByIndex",
                "5459A5CFA81604EF8A59E27DDEF4DECC23CBAACC1EF3543D94E2B3673AEA5FEE",
                "The SDK marks the borrowed schema __RPC__in_opt.",
            )
        }
        ("IWICMetadataWriter", 11) => {
            plan.nullable_inputs = &[0];
            (
                "RemoveValue",
                "8C443E8C087D19F6AC18A5A243BD97402E177AB59EDE22AC030D9EADE45BBE73",
                "The SDK marks the borrowed schema __RPC__in_opt.",
            )
        }
        _ => return None,
    };
    plan.fingerprint = fingerprint;
    plan.reason = reason;
    Some((name, plan))
}

impl Contract {
    fn enumeration(&mut self) {
        self.reserved_zero = Some(0);
        self.empty_status = Some(0x40005); // WBEM_S_NO_MORE_DATA
        self.preserve_status = true;
    }
}
