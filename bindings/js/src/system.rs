// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use napi::Env;
use napi_derive::napi;

#[napi]
pub fn has_package_identity(env: Env) -> napi::Result<bool> {
  dynwinrt::has_package_identity()
    .map_err(|error| crate::winrt_error::throw_windows_with_message(env, &error, error.to_string()))
}

#[napi]
pub fn get_computer_name(env: Env) -> napi::Result<String> {
  #[cfg(target_os = "windows")]
  {
    use windows::core::PWSTR;
    use windows::Win32::System::WindowsProgramming::GetComputerNameW;

    let mut buffer = [0u16; 256];
    let mut size = buffer.len() as u32;

    unsafe {
      GetComputerNameW(Some(PWSTR(buffer.as_mut_ptr())), &mut size).map_err(|error| {
        crate::winrt_error::throw_windows_with_message(env, &error, "Failed to get computer name")
      })?;
      Ok(String::from_utf16_lossy(&buffer[..size as usize]))
    }
  }

  #[cfg(not(target_os = "windows"))]
  {
    Err(napi::Error::from_reason(
      "This function is only available on Windows",
    ))
  }
}

#[napi]
pub fn get_windows_directory(env: Env) -> napi::Result<String> {
  #[cfg(target_os = "windows")]
  {
    use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;

    let mut buffer = [0u16; 260]; // MAX_PATH

    unsafe {
      let len = GetWindowsDirectoryW(Some(&mut buffer));
      if len > 0 {
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        Ok(path)
      } else {
        Err(crate::winrt_error::throw_windows_with_message(
          env,
          &windows::core::Error::from_thread(),
          "Failed to get Windows directory",
        ))
      }
    }
  }

  #[cfg(not(target_os = "windows"))]
  {
    Err(napi::Error::from_reason(
      "This function is only available on Windows",
    ))
  }
}
