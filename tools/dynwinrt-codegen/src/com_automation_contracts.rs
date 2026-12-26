// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exact call and storage contracts. Fingerprints are from the pre-projection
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
const UIA: Declaration = Declaration {
    namespace: "Windows.Win32.UI.Accessibility",
    name: "IUIAutomation",
    iid: "30cbe57d-d9d0-452a-ab13-7ac5ac4825ee",
    header: "uiautomationclient",
};
const SHELL: Declaration = Declaration {
    namespace: "Windows.Win32.UI.Shell",
    name: "IShellItem",
    iid: "43826d1e-e718-42ee-bc55-a1e261c37bfe",
    header: "shobjidl_core",
};
const SHELL2: Declaration = Declaration {
    name: "IShellItem2",
    iid: "7e9fb0d3-919f-4307-ab2e-9b1860310c93",
    ..SHELL
};
const TASK: Declaration = Declaration {
    namespace: "Windows.Win32.System.TaskScheduler",
    name: "IRegisteredTask",
    iid: "9c86f320-dee3-4dd1-b972-a303f26b061e",
    header: "taskschd",
};

#[derive(Clone, Copy)]
pub(crate) struct CalleeArray {
    pub buffer: usize,
    pub count: usize,
    pub release_elements: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Contract {
    pub callee_array: Option<CalleeArray>,
    pub dynamic_iid_input_array: bool,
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
        if self.callee_array.is_some() || self.dynamic_iid_input_array {
            (ExactFamilyId::CountedBuffer, ContractKind::CountedBuffer)
        } else if self.preserve_status {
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

const UIA_CHAIN: &[(Declaration, usize)] = &[
    (UIA, 57),
    (
        Declaration {
            name: "IUIAutomation2",
            iid: "34723aff-0c9d-49d0-9896-7ab52df8cd8a",
            ..UIA
        },
        63,
    ),
    (
        Declaration {
            name: "IUIAutomation3",
            iid: "73d768da-9b51-4b89-936e-c209290973e7",
            ..UIA
        },
        65,
    ),
    (
        Declaration {
            name: "IUIAutomation4",
            iid: "1189c02a-05f8-4319-8e21-e817e3db2860",
            ..UIA
        },
        67,
    ),
    (
        Declaration {
            name: "IUIAutomation5",
            iid: "25f700c8-d816-4057-a9dc-3cbdee77e256",
            ..UIA
        },
        69,
    ),
    (
        Declaration {
            name: "IUIAutomation6",
            iid: "aae072da-29e3-413d-87a7-192dbf81ed10",
            ..UIA
        },
        78,
    ),
];

const DECLARATIONS: &[(Declaration, usize)] = &[
    (CLASS, 26),
    (QUALIFIERS, 9),
    (LOCATOR, 3),
    (BAG, 4),
    (READER, 8),
    (WRITER, 12),
    (
        Declaration {
            name: "IUIAutomationAndCondition",
            iid: "a7d0af36-b912-45fe-9855-091ddc174aec",
            ..UIA
        },
        5,
    ),
    (
        Declaration {
            name: "IUIAutomationOrCondition",
            iid: "8753f032-3db1-47b5-a1fc-6e34a266c712",
            ..UIA
        },
        5,
    ),
    (SHELL, 7),
    (SHELL2, 20),
    (TASK, 24),
];

fn contracts(
    decl: Declaration,
    last: usize,
) -> impl Iterator<Item = (usize, &'static str, Contract)> {
    (3..=last).filter_map(move |slot| contract(decl, slot).map(|(name, plan)| (slot, name, plan)))
}

pub(crate) fn entry_ids() -> impl Iterator<Item = String> {
    DECLARATIONS
        .iter()
        .chain(UIA_CHAIN)
        .flat_map(|&(decl, last)| {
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
    if let Some(base) = UIA_CHAIN
        .iter()
        .position(|(d, _)| d.name == raw.declaring_interface)
    {
        return UIA_CHAIN[base..].iter().any(|(d, _)| {
            namespace == d.namespace && name == d.name && iid.eq_ignore_ascii_case(d.iid)
        });
    }
    let target = if raw.declaring_interface == READER.name && name == WRITER.name {
        WRITER
    } else if raw.declaring_interface == SHELL.name && name == SHELL2.name {
        SHELL2
    } else {
        return namespace == raw.declaring_namespace
            && name == raw.declaring_interface
            && iid.eq_ignore_ascii_case(&raw.declaring_iid);
    };
    namespace == target.namespace && iid.eq_ignore_ascii_case(target.iid)
}

pub(crate) fn inherited_dispatch_invoke(
    raw: &RawComMethod,
    target: &super::InterfaceMeta,
) -> Result<bool, String> {
    if (raw.vtable_index != 6 && raw.metadata_name != "Invoke")
        || !((target.namespace == TASK.namespace && target.name == TASK.name)
            || target.iid.eq_ignore_ascii_case(TASK.iid))
    {
        return Ok(false);
    }
    // A drifted Invoke must not fall back to unconditional output cells.
    if target.namespace != TASK.namespace
        || target.name != TASK.name
        || !target.iid.eq_ignore_ascii_case(TASK.iid)
        || raw_method_fingerprint(raw)
            != "6EE2940B2EA4E632C182E595119E0E45A6C92656470779AA93BFCBCC0CF0844C"
    {
        return Err(
            "IRegisteredTask requires the exact inherited IDispatch::Invoke contract".into(),
        );
    }
    Ok(true)
}

pub(crate) fn lookup(raw: &RawComMethod) -> Result<Option<Contract>, String> {
    let Some(&(decl, last)) = DECLARATIONS.iter().chain(UIA_CHAIN).find(|(d, _)| {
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
        ("IUIAutomation", 32 | 34 | 35 | 37 | 39)
        | ("IUIAutomation3", 64)
        | ("IUIAutomation4", 66)
        | ("IUIAutomation5", 68)
        | ("IUIAutomation6", 77) => {
            let (name, cache, hash) = match slot {
                32 => (
                    "AddAutomationEventHandler",
                    3,
                    "9B31E2D47416430FD3501690B6C942C47AE362A01ADD23722E128B7BFEF36B9E",
                ),
                34 => (
                    "AddPropertyChangedEventHandlerNativeArray",
                    2,
                    "4A856011D7776A2BDC299BAC41DD16F1ACB07068C8839295FEEC74B3BF845776",
                ),
                35 => (
                    "AddPropertyChangedEventHandler",
                    2,
                    "272298650254448BB9D8AC03745068D477462375E65A4C1A17BD944409D4B154",
                ),
                37 => (
                    "AddStructureChangedEventHandler",
                    2,
                    "07545F7DAC7B083A55B35BA265A5592942E2709C2946E84F8CB9C28336E41311",
                ),
                39 => (
                    "AddFocusChangedEventHandler",
                    0,
                    "F73D7C6DA7D0D1E6BE0AF0EF458DD7D0012EF21FE59DD570D9038A2DC2C0A8C0",
                ),
                64 => (
                    "AddTextEditTextChangedEventHandler",
                    3,
                    "3BA22A8E9A92386116056AC01D93DC17CA0430CA04BEB2665EF727ED3BC67CFA",
                ),
                66 => (
                    "AddChangesEventHandler",
                    4,
                    "A6099608B5814083E69472D5C41DE8C4A5EA042FAD782617F1F10CBC0EA9F652",
                ),
                68 => (
                    "AddNotificationEventHandler",
                    2,
                    "25C538BEEBE8864A6B6F802D87D857EF1F7A2CF0BCFD24B8673F850691B7F3FC",
                ),
                77 => (
                    "AddActiveTextPositionChangedEventHandler",
                    2,
                    "A6E7AF4B0C1B5835D39EBC197C952753A17E418B01E935F82F3147E2918C2ABE",
                ),
                _ => unreachable!(),
            };
            plan.nullable_inputs = match cache {
                0 => &[0],
                2 => &[2],
                3 => &[3],
                4 => &[4],
                _ => unreachable!(),
            };
            (
                name,
                hash,
                "Pass NULL for the cache request when event caching is not wanted.",
            )
        }
        ("IUIAutomation", 43 | 46) => {
            plan.callee_array = Some(CalleeArray {
                buffer: 1,
                count: 2,
                release_elements: false,
            });
            if slot == 43 {
                (
                    "IntSafeArrayToNativeArray",
                    "17B8C3F39CC4F681AC3927ACEED77F31350D6CABAE1432F66511CBFCB33CA3DA",
                    "Copy arrayCount integers; free the COM task allocation with CoTaskMemFree.",
                )
            } else {
                (
                    "SafeArrayToRectNativeArray",
                    "74D7AB4E9FE4140956DCF27906B6D0C24D65D4D33574064CB210F1FC2303D31A",
                    "Copy rectArrayCount RECT records; free the COM task allocation with CoTaskMemFree.",
                )
            }
        }
        ("IUIAutomationAndCondition" | "IUIAutomationOrCondition", 4) => {
            plan.callee_array = Some(CalleeArray {
                buffer: 0,
                count: 1,
                release_elements: true,
            });
            (
                "GetChildrenAsNativeArray",
                if decl.name == "IUIAutomationAndCondition" {
                    "0CDC5386905B9FA5FC8BCD99B2FCAC640F6B36DF758F446CBC9097F1C53AE589"
                } else {
                    "81C379AB2BA4C2C1523E513BDAE3236071FCF814A91AFB6847B44825C39948D0"
                },
                "Each of childArrayCount IUIAutomationCondition references transfers +1; Release each and CoTaskMemFree the table.",
            )
        }
        ("IShellItem", 3) => {
            plan.nullable_inputs = &[0];
            (
                "BindToHandler",
                "12F822D38D15C0F2B9794B0BBB788FE9C9E5A762F3489C27C8B9F99C01215AAC",
                "ShObjIdl_core.h marks the borrowed bind context [unique].",
            )
        }
        ("IShellItem", 6) => {
            plan.preserve_status = true;
            (
                "GetAttributes",
                "987427804E1DF829BB74EC3A2878AE82B76B6433E0613C1F9E74C62A4B0E102A",
                "S_FALSE returns the subset of requested attributes.",
            )
        }
        ("IShellItem", 7) => {
            plan.preserve_status = true;
            (
                "Compare",
                "32E7AEAFBAB749C6A6922CC09C4F41F7D69084193B3A02E3D301553AF7CD18C7",
                "S_FALSE returns a nonzero ordering for different items.",
            )
        }
        ("IShellItem2", 10) => {
            plan.dynamic_iid_input_array = true;
            (
                "GetPropertyStoreForKeys",
                "337E69BFAC8FC1DF5325074FAEF8A4F8105DA6E025A7D79DD5114E9CBC7CAC2A",
                "Borrow cKeys PROPERTYKEY records; riid selects the owned ppv result.",
            )
        }
        ("IShellItem2", 12) => {
            plan.nullable_inputs = &[0];
            (
                "Update",
                "1C407E85A9B85D0A434C8532AF528056B00AA7F6E2302A0727991AFF1B7C9BDC",
                "ShObjIdl_core.h marks the borrowed bind context [unique].",
            )
        }
        ("IRegisteredTask", 13) => {
            plan.nullable_inputs = &[3];
            (
                "RunEx",
                "987FE092595C7528EA031043D76BFF67F3913A0E19BD8664E3A93A6CD004F84A",
                "A null user BSTR selects the session user. Always request the initially null running-task cell.",
            )
        }
        ("IRegisteredTask", 14) => {
            plan.reserved_zero = Some(0);
            (
                "GetInstances",
                "6786803380980AE3AD68739795026F8DF335D391F0ADBEFCFE844F97CA6D17BC",
                "The flags argument is reserved and must be zero.",
            )
        }
        ("IRegisteredTask", 23) => {
            plan.reserved_zero = Some(0);
            plan.preserve_status = true;
            (
                "Stop",
                "D1AE541A24DFA8B5F50970243F77FBBAB54834F91E7C036CC2A08D46E40C880F",
                "Flags must be zero; S_FALSE means the instances could not be stopped.",
            )
        }
        ("IRegisteredTask", 24) => {
            plan.callee_array = Some(CalleeArray {
                buffer: 3,
                count: 2,
                release_elements: false,
            });
            plan.preserve_status = true;
            (
                "GetRunTimes",
                "D5203A2674784A0F34D4C26FEA39F8AB3BB232928F3DD8FBC908E0E91D20DF00",
                "pCount requests and receives the run count; S_OK and S_FALSE return that many SYSTEMTIMEs for CoTaskMemFree.",
            )
        }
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
