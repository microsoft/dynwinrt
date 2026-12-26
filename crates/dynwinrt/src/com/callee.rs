// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Outbound CoTaskMem arrays with element ownership or a requested/actual count.

use super::*;

const CONDITION: GUID = GUID::from_u128(0x352ffba8_0973_437c_a61f_f64cafd81df9);
const AND_CONDITION: GUID = GUID::from_u128(0xa7d0af36_b912_45fe_9855_091ddc174aec);
const OR_CONDITION: GUID = GUID::from_u128(0x8753f032_3db1_47b5_a1fc_6e34a266c712);
pub(super) const REGISTERED_TASK: GUID = GUID::from_u128(0x9c86f320_dee3_4dd1_b972_a303f26b061e);

fn system_time(layout: &NativeStructLayout) -> bool {
    const FIELDS: [&str; 8] = [
        "wYear",
        "wMonth",
        "wDayOfWeek",
        "wDay",
        "wHour",
        "wMinute",
        "wSecond",
        "wMilliseconds",
    ];
    layout.name() == "Windows.Win32.Foundation.SYSTEMTIME"
        && layout.size() == 16
        && layout.alignment() == 2
        && layout.fields.len() == FIELDS.len()
        && layout.fields.iter().enumerate().all(|(i, field)| {
            field.name() == FIELDS[i]
                && field.offset == 2 * i
                && field.count == 1
                && field.typ == NativeStructFieldType::Scalar(NativeStructScalar::U16)
        })
}

impl MethodSignature {
    pub(super) fn validate_callee_registration(
        &self,
        iid: GUID,
        name: &str,
        slot: usize,
    ) -> result::Result<()> {
        for param in &self.parameters {
            let Some(ComBufferContract {
                element,
                relation: ComBufferRelation::CalleeAllocated { count_param, .. },
            }) = &param.buffer
            else {
                continue;
            };
            let children = (iid == AND_CONDITION || iid == OR_CONDITION) && slot == 4;
            if children != (element.cleanup == BufferElementCleanup::ComRelease)
                || (children && name != "GetChildrenAsNativeArray")
            {
                return Err(invalid_argument(
                    "callee interface arrays require the exact UI Automation children declaration",
                ));
            }
            let run_times = iid == REGISTERED_TASK && slot == 24;
            let requested = self
                .parameters
                .get(*count_param)
                .is_some_and(|p| p.direction == ComParameterDirection::InOut);
            if requested != run_times || (run_times && name != "GetRunTimes") {
                return Err(invalid_argument(
                    "callee InOut counts require IRegisteredTask::GetRunTimes",
                ));
            }
        }
        Ok(())
    }

    /// Only this exact two-cell ABI can publish the native count on failure.
    pub(super) fn validate_callee_arrays(&self) -> result::Result<bool> {
        for (index, param) in self.parameters.iter().enumerate() {
            let Some(ComBufferContract {
                element,
                relation:
                    ComBufferRelation::CalleeAllocated {
                        count_param, unit, ..
                    },
            }) = &param.buffer
            else {
                continue;
            };
            let Some(count) = self.parameters.get(*count_param) else {
                return Err(invalid_argument(
                    "invalid callee array count parameter index",
                ));
            };
            if element.cleanup != BufferElementCleanup::None {
                if index != 0
                    || *count_param != 1
                    || self.parameters.len() != 2
                    || !matches!(self.return_plan, ComReturnPlan::HResult)
                    || *unit != BufferCountUnit::Elements
                    || element.kind != BufferElementKind::ComInterface(CONDITION)
                    || count.direction != ComParameterDirection::Out
                    || !matches!(&count.typ.abi, ParameterType::WinRT(t) if matches!(t.kind(), TypeKind::I32))
                {
                    return Err(invalid_argument(
                        "owned callee arrays require IUIAutomationCondition +1 elements and a signed Out count",
                    ));
                }
                return Ok(true);
            }
            if count.direction == ComParameterDirection::InOut {
                if index != 3
                    || *count_param != 2
                    || self.parameters.len() != 4
                    || !matches!(self.return_plan, ComReturnPlan::SemanticHResult)
                    || *unit != BufferCountUnit::Elements
                    || count.nullable
                    || !matches!(&count.typ.abi, ParameterType::WinRT(t) if matches!(t.kind(), TypeKind::U32))
                    || !element.native_layout.as_ref().is_some_and(|layout| {
                        system_time(layout)
                            && self.parameters[..2].iter().all(|p| {
                                p.direction == ComParameterDirection::In
                                    && !p.nullable
                                    && matches!(&p.typ.abi, ParameterType::NativeStructPointer { layout: input, nullable: false } if Arc::ptr_eq(input, layout))
                            })
                    })
                {
                    return Err(invalid_argument(
                        "callee InOut counts require the exact SYSTEMTIME GetRunTimes ABI and semantic HRESULT",
                    ));
                }
            }
        }
        Ok(false)
    }
}

impl BufferAllocationGuard {
    pub(super) fn decode(
        self,
        element: &BufferElementPlan,
        unit: BufferCountUnit,
        count: &Value,
        requested: Option<&Value>,
        direct: Option<&Value>,
    ) -> result::Result<ComBufferValue> {
        let hr = match direct {
            Some(Value::WinRt(WinRTValue::HResult(hr))) => Some(*hr),
            _ => None,
        };
        let interfaces = element.cleanup == BufferElementCleanup::ComRelease;
        // Capture IErrorInfo before releasing any element or the outer allocation.
        let failure = hr
            .filter(|hr| interfaces && hr.is_err())
            .map(com_error_from_hresult);
        let validated = (|| {
            let count = count_from_value(count)?;
            if let Some(requested) = requested {
                if !matches!(hr, Some(HRESULT(0 | 1))) {
                    return Err(invalid_argument("unexpected GetRunTimes success HRESULT"));
                }
                if count > count_from_value(requested)? {
                    return Err(invalid_argument(
                        "callee array count exceeds requested count",
                    ));
                }
            }
            let bytes = count_bytes(count, element, unit)?;
            if bytes > 0 && self.ptr.is_null() {
                return Err(invalid_argument(
                    "callee returned a null buffer with a non-zero count",
                ));
            }
            if bytes > 0 && self.ptr as usize % element.alignment != 0 {
                return Err(invalid_argument("misaligned callee array"));
            }
            Ok((count, bytes))
        })();
        if let Some(error) = failure {
            // An invalid count cannot authorize even a partial element scan.
            if let Ok((count, bytes)) = validated {
                self.slots(element, bytes).cleanup_slots(element, 0, count);
            }
            return Err(result::Error::WindowsError(error));
        }
        let (count, bytes) = validated?;
        if interfaces {
            return self
                .slots(element, bytes)
                .take_owned_slots(element, count, count);
        }
        let mut copied = Vec::new();
        if bytes != 0 {
            copied
                .try_reserve_exact(bytes)
                .map_err(|_| invalid_argument("callee array allocation failed"))?;
            // SAFETY: the callee contract promises exactly count initialized elements.
            copied.extend_from_slice(unsafe {
                std::slice::from_raw_parts(self.ptr.cast::<u8>(), bytes)
            });
        }
        Ok(ComBufferValue::owned_array(
            copied,
            count,
            element.native_layout.clone(),
        ))
    }

    fn slots(&self, element: &BufferElementPlan, byte_len: usize) -> PreparedBuffer<'_> {
        PreparedBuffer {
            ptr: self.ptr.cast(),
            byte_len,
            element_kind: element.kind,
            _owned_input: None,
            _caller_output_guard: None,
        }
    }
}
