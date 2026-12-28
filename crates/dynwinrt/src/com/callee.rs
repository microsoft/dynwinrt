// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Outbound CoTaskMem arrays with plain or owned interface elements.

use super::*;

const CONDITION: GUID = GUID::from_u128(0x352ffba8_0973_437c_a61f_f64cafd81df9);
const AND_CONDITION: GUID = GUID::from_u128(0xa7d0af36_b912_45fe_9855_091ddc174aec);
const OR_CONDITION: GUID = GUID::from_u128(0x8753f032_3db1_47b5_a1fc_6e34a266c712);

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
                relation: ComBufferRelation::CalleeAllocated { .. },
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
