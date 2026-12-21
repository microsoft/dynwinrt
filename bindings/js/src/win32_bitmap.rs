// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{boundary, extract_handle_bits, win32_error, DynWin32, DynWin32Resource};
use dynwinrt::win32::{self, BitmapDc, SelectedBitmap};
use napi::bindgen_prelude::{Buffer, FromNapiValue, Unknown};
use napi::{Env, JsValue};
use napi_derive::napi;
use std::cell::RefCell;

pub struct DynWin32SelectedBitmap(RefCell<SelectedBitmap>);
boundary::carrier!(DynWin32SelectedBitmap, 10, "DynWin32SelectedBitmap");

#[napi]
pub fn win32_restore_bitmap(env: Env, selection: &DynWin32SelectedBitmap) -> napi::Result<()> {
  let mut guard = selection
    .0
    .try_borrow_mut()
    .map_err(|_| napi::Error::from_reason("Bitmap restoration already in progress"))?;
  guard.restore().map_err(win32_error(env))
}

#[napi]
pub fn win32_bitmap_restored(selection: &DynWin32SelectedBitmap) -> napi::Result<bool> {
  Ok(
    selection
      .0
      .try_borrow()
      .map_err(|_| napi::Error::from_reason("Bitmap restoration in progress"))?
      .restored(),
  )
}

#[napi(object)]
pub struct DynWin32BitmapBgra {
  pub width: u32,
  pub height: u32,
  pub stride: u32,
  pub pixels: Buffer,
}

#[napi]
impl DynWin32 {
  #[napi]
  pub fn select_bitmap(
    env: Env,
    #[napi(ts_arg_type = "DynWin32Resource<'HDC'>")] dc: &DynWin32Resource,
    #[napi(ts_arg_type = "DynWin32Resource<'HBITMAP'>")] bitmap: &DynWin32Resource,
  ) -> napi::Result<DynWin32SelectedBitmap> {
    win32::select_bitmap(&dc.0, &bitmap.0)
      .map(|selection| DynWin32SelectedBitmap(RefCell::new(selection)))
      .map_err(win32_error(env))
  }

  #[napi]
  pub fn read_bitmap_bgra(
    env: Env,
    #[napi(ts_arg_type = "import('./win32-handles.js').DynWin32HandleInput<'HDC'>")] dc: Unknown,
    #[napi(ts_arg_type = "DynWin32Resource<'HBITMAP'>")] bitmap: &DynWin32Resource,
  ) -> napi::Result<DynWin32BitmapBgra> {
    let dc = match unsafe { <&DynWin32Resource>::from_napi_value(dc.value().env, dc.raw()) } {
      Ok(resource) => BitmapDc::Managed(&resource.0),
      Err(_) => BitmapDc::Borrowed(extract_handle_bits(&dc, false)?),
    };
    let image = win32::read_bitmap_bgra(dc, &bitmap.0).map_err(win32_error(env))?;
    Ok(DynWin32BitmapBgra {
      width: image.width,
      height: image.height,
      stride: image.stride,
      pixels: image.pixels.into(),
    })
  }
}
