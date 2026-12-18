// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scoped bitmap selection and bounded, top-down DIB copies.

use super::{
    Cleanup, OwnedResource, SystemModule, invalid_argument, out_of_memory,
    resource::SelectionLease, win32_failure,
};
use crate::result::Result;
use std::sync::{Arc, OnceLock};
use windows::Win32::{
    Foundation::SetLastError,
    Graphics::Gdi::{
        BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, OBJ_BITMAP, OBJ_DC, OBJ_ENHMETADC,
        OBJ_MEMDC,
    },
};

struct Api {
    object_type: unsafe extern "system" fn(usize) -> u32,
    select: unsafe extern "system" fn(usize, usize) -> usize,
    get_object: unsafe extern "system" fn(usize, i32, *mut BITMAP) -> i32,
    get_bits:
        unsafe extern "system" fn(usize, usize, u32, u32, *mut u8, *mut BITMAPINFO, u32) -> i32,
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<Api> = OnceLock::new();
    if API.get().is_none() {
        // The cached System32 reference outlives all guards and function pointers.
        unsafe {
            let module = SystemModule::cached("gdi32.dll")?;
            let _ = API.set(Api {
                object_type: std::mem::transmute(module.export(c"GetObjectType")?),
                select: std::mem::transmute(module.export(c"SelectObject")?),
                get_object: std::mem::transmute(module.export(c"GetObjectW")?),
                get_bits: std::mem::transmute(module.export(c"GetDIBits")?),
            });
        }
    }
    Ok(API.get().expect("published GDI API"))
}

impl Api {
    fn validate_memory_dc(&self, dc: usize) -> Result<()> {
        if unsafe { (self.object_type)(dc) } != OBJ_MEMDC.0 as u32 {
            return Err(invalid_argument("expected a memory DC (OBJ_MEMDC)"));
        }
        Ok(())
    }

    fn validate_bitmap(&self, bitmap: usize) -> Result<()> {
        if unsafe { (self.object_type)(bitmap) } != OBJ_BITMAP.0 as u32 {
            return Err(invalid_argument("expected a valid HBITMAP (OBJ_BITMAP)"));
        }
        Ok(())
    }

    fn select_object(&self, dc: usize, bitmap: usize) -> Result<usize> {
        let old = unsafe {
            SetLastError(Default::default());
            (self.select)(dc, bitmap)
        };
        if old == 0 || old == usize::MAX {
            return Err(win32_failure("SelectObject failed").into());
        }
        Ok(old)
    }
}

struct Selection {
    api: &'static Api,
    dc: SelectionLease,
    _bitmap: SelectionLease,
    previous: usize,
}

#[must_use = "dropping the guard restores the previous bitmap"]
pub struct SelectedBitmap(Option<Selection>);

pub fn select_bitmap(
    dc: &Arc<OwnedResource>,
    bitmap: &Arc<OwnedResource>,
) -> Result<SelectedBitmap> {
    let dc = dc.selection_lease(Cleanup::DeleteDC)?;
    let bitmap = bitmap.selection_lease(Cleanup::DeleteObject)?;
    let api = api()?;
    api.validate_memory_dc(dc.raw)?;
    api.validate_bitmap(bitmap.raw)?;
    let previous = api.select_object(dc.raw, bitmap.raw)?;
    bitmap.mark_bitmap_selected();
    Ok(SelectedBitmap(Some(Selection {
        api,
        dc,
        _bitmap: bitmap,
        previous,
    })))
}

impl SelectedBitmap {
    pub fn restored(&self) -> bool {
        self.0.is_none()
    }

    pub fn restore(&mut self) -> Result<()> {
        if let Some(selection) = &self.0 {
            selection
                .api
                .select_object(selection.dc.raw, selection.previous)?;
            self.0 = None;
        }
        Ok(())
    }
}

impl Drop for SelectedBitmap {
    fn drop(&mut self) {
        if self.restore().is_err() {
            // A failed final restore cannot safely authorize deletion of either object.
            std::mem::forget(self.0.take());
        }
    }
}

// FromHBITMAP forbids even previously selected bitmaps. Check under the
// call's borrow, which excludes a new selection through output retention.
pub(super) fn validate_image_parent(owner: &OwnedResource) -> Result<()> {
    if owner.bitmap_was_selected() {
        return Err(invalid_argument(
            "GDI+ requires a bitmap that was never selected into a DC",
        ));
    }
    api()?.validate_bitmap(owner.raw())
}

pub enum BitmapDc<'a> {
    Managed(&'a OwnedResource),
    Borrowed(usize),
}

pub struct BitmapBgra {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixels: Vec<u8>,
}

fn layout(width: i32, height: i32) -> Result<(u32, usize)> {
    if width <= 0 || height <= 0 {
        return Err(invalid_argument("bitmap dimensions must be positive"));
    }
    let stride = (width as u32)
        .checked_mul(4)
        .ok_or_else(|| invalid_argument("bitmap stride overflow"))?;
    let len = (stride as usize)
        .checked_mul(height as usize)
        .filter(|&n| n <= 256 * 1024 * 1024)
        .ok_or_else(|| invalid_argument("bitmap exceeds the 256 MiB readback limit"))?;
    Ok((stride, len))
}

pub fn read_bitmap_bgra(dc: BitmapDc<'_>, bitmap: &Arc<OwnedResource>) -> Result<BitmapBgra> {
    let lease;
    let dc = match dc {
        BitmapDc::Managed(owner) => {
            lease = owner.lease(Cleanup::DeleteDC)?;
            lease.raw()
        }
        BitmapDc::Borrowed(raw) => raw,
    };
    let bitmap = bitmap.lease(Cleanup::DeleteObject)?;
    let api = api()?;
    if dc == 0
        || ![OBJ_DC.0, OBJ_MEMDC.0, OBJ_ENHMETADC.0]
            .contains(&unsafe { (api.object_type)(dc) as i32 })
    {
        return Err(invalid_argument("expected a valid HDC"));
    }
    api.validate_bitmap(bitmap.raw())?;
    let mut bm = BITMAP::default();
    let size = size_of::<BITMAP>() as i32;
    unsafe {
        SetLastError(Default::default());
        if (api.get_object)(bitmap.raw(), size, &mut bm) != size {
            return Err(win32_failure("GetObjectW failed to read BITMAP").into());
        }
    }
    let (stride, len) = layout(bm.bmWidth, bm.bmHeight)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(len)
        .map_err(|_| out_of_memory("bitmap pixels"))?;
    pixels.resize(len, 0);
    // 32-bit BI_RGB has no palette or trailing masks. Request top-down rows.
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bm.bmWidth,
            biHeight: -bm.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let height = bm.bmHeight as u32;
    let lines = unsafe {
        SetLastError(Default::default());
        (api.get_bits)(
            dc,
            bitmap.raw(),
            0,
            height,
            pixels.as_mut_ptr(),
            &mut info,
            DIB_RGB_COLORS.0,
        )
    };
    if lines != bm.bmHeight {
        return Err(win32_failure("GetDIBits did not copy every scanline").into());
    }
    Ok(BitmapBgra {
        width: bm.bmWidth as u32,
        height,
        stride,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::ResourceAccess;
    use windows::Win32::{Foundation::COLORREF, Graphics::Gdi::*};

    fn memory_dc() -> Arc<OwnedResource> {
        unsafe {
            OwnedResource::adopt(CreateCompatibleDC(None).0 as usize, Cleanup::DeleteDC).unwrap()
        }
    }

    fn bitmap() -> Arc<OwnedResource> {
        unsafe {
            OwnedResource::adopt(
                CreateBitmap(1, 2, 1, 32, None).0 as usize,
                Cleanup::DeleteObject,
            )
            .unwrap()
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn dc_stack_cannot_capture_or_replace_a_scoped_bitmap() {
        use crate::win32::{
            CallPlan, CallPlanSpec, CallingConvention, Parameter, SuccessRule, Type, Value,
        };

        let stack_plan = |entry: &str, result: Type| {
            let mut parameters = vec![Parameter {
                resource_cleanup: Cleanup::DeleteDC,
                ..Parameter::input(Type::Handle, false)
            }];
            if entry == "RestoreDC" {
                parameters.push(Parameter::input(Type::I32, false));
            }
            unsafe {
                CallPlan::new(CallPlanSpec {
                    dll: "GDI32.dll".into(),
                    entry_point: entry.into(),
                    parameter_aggregates: vec![None; parameters.len()],
                    parameters,
                    return_type: Some(result),
                    return_cleanup: Cleanup::None,
                    success_rule: SuccessRule::Always,
                    capture_last_error: false,
                    calling_convention: CallingConvention::System,
                    return_aggregate: None,
                })
                .unwrap()
            }
        };
        let save = stack_plan("SaveDC", Type::I32);
        let restore = stack_plan("RestoreDC", Type::Bool32);
        let dc = memory_dc();
        let bm = bitmap();
        let native = HDC(dc.raw() as _);
        let current = || unsafe { GetCurrentObject(native, OBJ_BITMAP) }.0 as usize;
        let original = current();
        let save_dc = || unsafe { save.invoke(&[Value::Resource(dc.clone())]) };
        let Some(Value::I32(level)) = save_dc().unwrap().return_value else {
            panic!("expected SaveDC level")
        };
        assert!(level > 0);
        let restore_dc =
            || unsafe { restore.invoke(&[Value::Resource(dc.clone()), Value::I32(level)]) };
        let mut selected = select_bitmap(&dc, &bm).unwrap();
        assert!(save_dc().unwrap_err().message().contains("in use"));
        assert!(restore_dc().unwrap_err().message().contains("in use"));
        assert_eq!(current(), bm.raw());
        unsafe {
            assert_eq!(
                SetPixel(native, 0, 0, COLORREF(0x123456)),
                COLORREF(0x123456)
            )
        };
        selected.restore().unwrap();
        assert!(matches!(
            restore_dc().unwrap().return_value,
            Some(Value::Bool(true))
        ));
        assert_eq!(current(), original);
        let copy = read_bitmap_bgra(BitmapDc::Managed(&dc), &bm).unwrap();
        assert_eq!(&copy.pixels[..3], &[0x12, 0x34, 0x56]);
    }

    #[test]
    fn selection_blocks_consumption_and_restores_before_readback() {
        let dc = memory_dc();
        let bm = bitmap();
        let native = HDC(dc.raw() as _);
        let current = || unsafe { GetCurrentObject(native, OBJ_BITMAP) }.0 as usize;
        let original = current();
        validate_image_parent(&bm).unwrap();
        let mut selected = select_bitmap(&dc, &bm).unwrap();
        assert!(!selected.restored());
        assert_eq!(current(), bm.raw());
        assert!(select_bitmap(&dc, &bitmap()).is_err());
        assert!(select_bitmap(&memory_dc(), &bm).is_err());
        for owner in [&dc, &bm] {
            assert!(owner.close().is_err());
            assert!(owner.lock_for_call(ResourceAccess::Consume).is_err());
            std::thread::scope(|s| s.spawn(|| assert!(owner.close().is_err())).join().unwrap());
        }
        assert!(bm.lock_for_call(ResourceAccess::Borrow).is_err());
        assert!(read_bitmap_bgra(BitmapDc::Managed(&dc), &bm).is_err());
        {
            let _draw = dc.lock_for_call(ResourceAccess::Borrow).unwrap();
            unsafe {
                assert_eq!(SetPixel(native, 0, 0, COLORREF(0xff)), COLORREF(0xff));
                assert_eq!(
                    SetPixel(native, 0, 1, COLORREF(0xff0000)),
                    COLORREF(0xff0000)
                );
            }
        }
        selected.restore().unwrap();
        assert_eq!(current(), original);
        assert!(selected.restored());
        assert!(validate_image_parent(&bm).is_err());
        let copy = read_bitmap_bgra(BitmapDc::Managed(&dc), &bm).unwrap();
        assert_eq!((copy.width, copy.height, copy.stride), (1, 2, 4));
        assert_eq!(copy.pixels, [0, 0, 255, 0, 255, 0, 0, 0]);
        {
            let _guard = select_bitmap(&dc, &bm).unwrap();
            selected.restore().unwrap();
            assert_eq!(current(), bm.raw());
        }
        assert_eq!(current(), original);
        bm.close().unwrap();
        assert!(select_bitmap(&dc, &bm).is_err());
        dc.close().unwrap();
    }

    #[test]
    fn rejects_non_bitmaps_and_screen_selection_without_changing_dc() {
        let dc = memory_dc();
        let bm = bitmap();
        let held = bm.lease(Cleanup::DeleteObject).unwrap();
        assert!(select_bitmap(&dc, &bm).is_err());
        drop(held);
        for raw in unsafe { [CreateRectRgn(0, 0, 1, 1).0, CreateSolidBrush(COLORREF(0)).0] } {
            let other =
                unsafe { OwnedResource::adopt(raw as usize, Cleanup::DeleteObject).unwrap() };
            assert!(select_bitmap(&dc, &other).is_err());
            assert!(read_bitmap_bgra(BitmapDc::Managed(&dc), &other).is_err());
            other.close().unwrap();
        }
        assert!(select_bitmap(&bm, &dc).is_err());
        assert!(read_bitmap_bgra(BitmapDc::Borrowed(0), &bm).is_err());
        assert!(read_bitmap_bgra(BitmapDc::Borrowed(bm.raw()), &bm).is_err());
        let screen = unsafe { GetDC(None) };
        let raw = screen.0 as usize;
        let rejected = api().unwrap().validate_memory_dc(raw).is_err();
        let copy = read_bitmap_bgra(BitmapDc::Borrowed(raw), &bm);
        assert_eq!(unsafe { ReleaseDC(None, screen) }, 1);
        assert!(rejected);
        assert_eq!(copy.unwrap().height, 2);
        drop(select_bitmap(&dc, &bm).unwrap());
    }

    #[test]
    fn readback_limits_precede_allocation() {
        assert_eq!(layout(8192, 8192).unwrap(), (32768, 256 * 1024 * 1024));
        for (w, h) in [(0, 1), (1, -1), (8192, 8193), (i32::MAX, 1), (65536, 65536)] {
            assert!(layout(w, h).is_err());
        }
    }
}
