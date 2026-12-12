// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::ErrorKind;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DIRECTORY, ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND,
    FreeLibrary, HMODULE,
};
use windows::Win32::System::LibraryLoader::{
    AddDllDirectory, GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW, LoadLibraryW,
};
use windows::Win32::System::WinRT::{IActivationFactory, RoGetActivationFactory};
use windows_core::{Error, HRESULT, HSTRING, IUnknown, Interface, PCSTR, PCWSTR};

use crate::value::WinRTValue;
use crate::winui_module::{ModuleReference, WinUiProcessModules};

static COMPONENT_DLL_DIRS: LazyLock<RwLock<Vec<(String, PathBuf)>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));

fn normalize_component_dir(canonical: PathBuf) -> PathBuf {
    if let Some(raw) = canonical.to_str()
        && let Some(stripped) = raw.strip_prefix(r"\\?\")
        && !stripped.starts_with(r"UNC\")
        && stripped.len() < 248
    {
        return PathBuf::from(stripped);
    }
    canonical
}

fn io_error_to_windows_error(error: &std::io::Error, context: String) -> Error {
    let code = match error.raw_os_error() {
        Some(raw) if raw > 0 => HRESULT::from_win32(raw as u32),
        _ if error.kind() == ErrorKind::PermissionDenied => {
            HRESULT::from_win32(ERROR_ACCESS_DENIED.0)
        }
        _ => HRESULT::from_win32(ERROR_PATH_NOT_FOUND.0),
    };
    Error::new(code, context)
}

fn is_safe_dll_filename(dll_name: &str) -> bool {
    if dll_name.is_empty()
        || dll_name.starts_with('.')
        || dll_name.contains(['/', '\\', ':', '\0'])
        || dll_name.contains("..")
    {
        return false;
    }
    let mut components = Path::new(dll_name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn fallback_dll_names(class_name: &str) -> Vec<String> {
    if class_name.contains(['/', '\\', ':', '\0']) || class_name.contains("..") {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut path = class_name.to_string();
    while let Some(pos) = path.rfind('.') {
        path.truncate(pos);
        if path.is_empty() {
            continue;
        }
        let dll_name = format!("{path}.dll");
        if is_safe_dll_filename(&dll_name) {
            names.push(dll_name);
        }
    }
    names
}

/// Register a directory to search when resolving regfree WinRT component DLLs
/// via `DllGetActivationFactory` fallback.
///
/// The directory must exist on disk. Registered directories are searched in
/// registration order using `LoadLibraryExW` with
/// `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS`
/// before falling back to standard `LoadLibraryW`, and are also added via
/// `AddDllDirectory` so sibling dependencies across registered component
/// directories resolve cleanly without changing default `LoadLibraryW` order.
pub fn add_component_dll_directory(path: impl AsRef<Path>) -> windows_core::Result<()> {
    let path = path.as_ref();
    let os_str = path.as_os_str();
    if os_str.is_empty()
        || path.to_str().is_some_and(|s| s.trim().is_empty())
        || os_str.encode_wide().any(|unit| unit == 0)
    {
        return Err(Error::new(
            HRESULT::from_win32(ERROR_INVALID_PARAMETER.0),
            "Component DLL directory path must be a non-empty path without NUL characters",
        ));
    }

    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(io_error_to_windows_error(
                &error,
                format!("Component DLL directory does not exist: {}", path.display()),
            ));
        }
        Err(error) => {
            return Err(io_error_to_windows_error(
                &error,
                format!(
                    "Cannot inspect component DLL directory {}: {error}",
                    path.display()
                ),
            ));
        }
    };
    if !metadata.is_dir() {
        return Err(Error::new(
            HRESULT::from_win32(ERROR_DIRECTORY.0),
            format!("Component DLL path is not a directory: {}", path.display()),
        ));
    }

    let canonical = std::fs::canonicalize(path).map_err(|error| {
        io_error_to_windows_error(
            &error,
            format!(
                "Cannot resolve component DLL directory {}: {error}",
                path.display()
            ),
        )
    })?;
    let normalized = normalize_component_dir(canonical);
    let key = normalized.to_string_lossy().to_ascii_lowercase();

    let mut dirs = COMPONENT_DLL_DIRS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if dirs.iter().any(|(existing_key, _)| existing_key == &key) {
        return Ok(());
    }

    let mut wide: Vec<u16> = normalized.as_os_str().encode_wide().collect();
    wide.push(0);
    // Register with Windows user DLL directories so transitive dependencies
    // across registered component directories resolve under
    // LOAD_LIBRARY_SEARCH_DEFAULT_DIRS without altering plain LoadLibraryW.
    let cookie = unsafe { AddDllDirectory(PCWSTR(wide.as_ptr())) };
    if cookie.is_null() {
        return Err(Error::from_thread());
    }

    dirs.push((key, normalized));
    Ok(())
}

/// Return a snapshot of registered component DLL search directories in
/// registration order.
pub fn component_dll_directories() -> Vec<PathBuf> {
    let dirs = COMPONENT_DLL_DIRS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    dirs.iter().map(|(_, path)| path.clone()).collect()
}

#[allow(dead_code)]
pub fn ro_get_activation_factory(class_name: &HSTRING) -> windows_core::Result<IActivationFactory> {
    crate::apartment::ensure_winrt_apartment_win32()?;
    unsafe { RoGetActivationFactory::<IActivationFactory>(class_name) }
}
pub fn ro_get_activation_factory_2(class_name: &HSTRING) -> crate::result::Result<WinRTValue> {
    activation_factory_with_modules(class_name, None)
}

pub(crate) fn activation_factory_with_modules(
    class_name: &HSTRING,
    modules: Option<&'static WinUiProcessModules>,
) -> crate::result::Result<WinRTValue> {
    crate::apartment::ensure_winrt_apartment()?;
    let r = unsafe { RoGetActivationFactory::<IActivationFactory>(class_name) };
    match r {
        Ok(factory) => {
            if let Some(modules) = modules {
                modules.retain_factory(class_name, &factory, &mut None)?;
            }
            let ukn = unsafe { IUnknown::from_raw(factory.as_raw()) };
            std::mem::forget(factory);
            Ok(WinRTValue::object_with_iid(
                ukn,
                IActivationFactory::IID,
                true,
            ))
        }
        Err(_) => {
            // Fallback: C++/WinRT-style DLL probing.
            // For class "A.B.C.ClassName", try loading "A.B.C.dll", "A.B.dll", "A.dll"
            // and call DllGetActivationFactory to obtain the factory.
            if let Some(val) = dll_get_activation_factory_fallback(class_name, modules)? {
                return Ok(val);
            }
            // If fallback also failed, return the original error
            let r2 = unsafe { RoGetActivationFactory::<IActivationFactory>(class_name) };
            match r2 {
                Ok(factory) => {
                    if let Some(modules) = modules {
                        modules.retain_factory(class_name, &factory, &mut None)?;
                    }
                    let ukn = unsafe { IUnknown::from_raw(factory.as_raw()) };
                    std::mem::forget(factory);
                    Ok(WinRTValue::object_with_iid(
                        ukn,
                        IActivationFactory::IID,
                        true,
                    ))
                }
                Err(e) => Err(crate::result::Error::WindowsError(e)),
            }
        }
    }
}

fn try_get_factory_from_module(
    module: HMODULE,
    dll_label: &str,
    class_name: &HSTRING,
    modules: Option<&'static WinUiProcessModules>,
) -> crate::result::Result<Option<WinRTValue>> {
    type DllGetActivationFactoryFn = unsafe extern "system" fn(
        class_id: *mut std::ffi::c_void,     // HSTRING
        factory: *mut *mut std::ffi::c_void, // IActivationFactory**
    ) -> HRESULT;

    let mut owned_module = modules.map(|_| unsafe { ModuleReference::adopt(module) });

    let proc = unsafe {
        GetProcAddress(
            module,
            PCSTR::from_raw(b"DllGetActivationFactory\0".as_ptr()),
        )
    };
    let Some(proc) = proc else {
        if modules.is_none() {
            unsafe {
                let _ = FreeLibrary(module);
            }
        }
        return Ok(None);
    };

    let dll_get_factory: DllGetActivationFactoryFn = unsafe { std::mem::transmute(proc) };
    let mut factory_ptr: *mut std::ffi::c_void = std::ptr::null_mut();

    // HSTRING is a transparent wrapper around a pointer; pass it as the raw handle value.
    let class_id: *mut std::ffi::c_void = unsafe { std::mem::transmute_copy(class_name) };
    let hr = unsafe { dll_get_factory(class_id, &mut factory_ptr) };

    if hr.is_ok() && !factory_ptr.is_null() {
        if let Some(modules) = modules {
            let factory = unsafe { IActivationFactory::from_raw(factory_ptr) };
            modules.retain_factory(class_name, &factory, &mut owned_module)?;
            return Ok(Some(WinRTValue::object_with_iid(
                factory.into(),
                IActivationFactory::IID,
                true,
            )));
        }
        // Success — keep the DLL loaded (don't FreeLibrary) so the factory
        // and any objects it creates remain valid for the process lifetime.
        let factory_unk = unsafe { IUnknown::from_raw(factory_ptr) };
        return Ok(Some(WinRTValue::object_with_iid(
            factory_unk,
            IActivationFactory::IID,
            true,
        )));
    }

    if modules.is_some()
        && hr != windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE
        && hr != windows::Win32::Foundation::REGDB_E_CLASSNOTREG
    {
        let code = if hr.is_ok() {
            windows::Win32::Foundation::E_POINTER
        } else {
            hr
        };
        return Err(windows_core::Error::new(
            code,
            format!("WinUI DLL `{dll_label}` failed to create factory `{class_name}`"),
        )
        .into());
    }

    // Factory not found in this DLL — unload and try next
    if modules.is_none() {
        unsafe {
            let _ = FreeLibrary(module);
        }
    }

    Ok(None)
}

/// C++/WinRT-style fallback: probe DLLs by trimming the class name at each '.'
/// and calling DllGetActivationFactory. This enables regfree WinRT activation
/// for WinAppSDK and third-party component classes whose factories aren't in
/// the COM registry.
///
/// Mirrors the logic in C++/WinRT base.h `get_runtime_activation_factory_impl`
/// (lines 6116-6156): for class "A.B.C.Name", tries loading "A.B.C.dll",
/// "A.B.dll", "A.dll" in order and calls DllGetActivationFactory on each.
fn dll_get_activation_factory_fallback(
    class_name: &HSTRING,
    modules: Option<&'static WinUiProcessModules>,
) -> crate::result::Result<Option<WinRTValue>> {
    let dll_names = fallback_dll_names(&class_name.to_string());
    if dll_names.is_empty() {
        return Ok(None);
    }
    let search_dirs = component_dll_directories();

    for dll_name in dll_names {
        // Probe explicitly registered component DLL directories first so
        // package-bundled component DLLs and their sibling dependencies load
        // deterministically via LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR.
        for dir in &search_dirs {
            let candidate = dir.join(&dll_name);
            if !candidate.is_file() {
                continue;
            }
            let candidate_hstring = HSTRING::from(candidate.as_os_str());
            let module = match unsafe {
                LoadLibraryExW(
                    PCWSTR(candidate_hstring.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                )
            } {
                Ok(m) => m,
                Err(_) => continue,
            };
            if let Some(factory) = try_get_factory_from_module(
                module,
                &candidate.to_string_lossy(),
                class_name,
                modules,
            )? {
                return Ok(Some(factory));
            }
        }

        let dll_hstring = HSTRING::from(&dll_name);
        let module = match unsafe { LoadLibraryW(&dll_hstring) } {
            Ok(m) => m,
            Err(_) => continue,
        };
        if let Some(factory) = try_get_factory_from_module(module, &dll_name, class_name, modules)?
        {
            return Ok(Some(factory));
        }
    }

    Ok(None)
}

#[allow(dead_code)]
pub fn query_interface(
    obj: WinRTValue,
    iid: &windows_core::GUID,
) -> windows_core::Result<WinRTValue> {
    let mut result = std::ptr::null_mut();
    let unk = obj.as_object().unwrap();
    unsafe {
        (unk.query(iid, &mut result)).ok()?;
    }
    Ok(WinRTValue::object_with_iid(
        unsafe { IUnknown::from_raw(result) },
        *iid,
        *iid == windows_core::IInspectable::IID,
    ))
}

#[cfg(test)]
mod tests {
    use windows::{
        Foundation::{IUriRuntimeClassFactory, Uri},
        Win32::System::WinRT::{
            IActivationFactory, RO_INIT_MULTITHREADED, RoGetActivationFactory, RoInitialize,
        },
    };
    use windows_core::{IInspectable, Interface, h};

    use crate::value::WinRTValue;

    #[test]
    fn call_get_activation_factory() -> windows::core::Result<()> {
        // Ignore error if already initialized
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let _esu = Uri::EscapeComponent(h!("1 + 1"))?;
        let factory =
            unsafe { RoGetActivationFactory::<IActivationFactory>(h!("Windows.Foundation.Uri")) }?;
        let uri_factory = factory.cast::<IUriRuntimeClassFactory>()?;

        let reg = crate::metadata_table::MetadataTable::new();
        let mut uri_factory_iface = crate::signature::InterfaceSignature::define_from_iinspectable(
            "",
            Default::default(),
            &reg,
        );
        uri_factory_iface.add_method(
            crate::signature::MethodSignature::new(&reg)
                .add_in(reg.hstring())
                .add_out(reg.object()),
        );
        let result = uri_factory_iface.methods[6].call_dynamic(
            uri_factory.as_raw(),
            &[WinRTValue::HString(
                h!("https://www.example.com/anotherpath?query=2#fragment2").clone(),
            )],
        )?;
        let rv1 = &result[0];
        let uri: Uri = rv1.as_object().unwrap().cast()?;
        println!("Result from dynamic call: {:?}", uri);
        println!("Uri: {}", uri.Path()?);

        let inspect: IInspectable = factory.cast()?;
        let _activate_factory: IActivationFactory = inspect.cast()?;
        Ok(())
    }

    #[test]
    fn add_component_dll_directory_validates_and_deduplicates() {
        use super::*;

        assert!(add_component_dll_directory("").is_err());
        assert!(add_component_dll_directory("   ").is_err());
        assert!(add_component_dll_directory("C:\\bad\0dir").is_err());

        let unique = std::env::temp_dir().join(format!(
            "dynwinrt-comp-dir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let missing = unique.join("does-not-exist");
        let missing_err = add_component_dll_directory(&missing).unwrap_err();
        assert_eq!(
            missing_err.code(),
            HRESULT::from_win32(ERROR_PATH_NOT_FOUND.0)
        );

        std::fs::create_dir_all(&unique).unwrap();
        let file_path = unique.join("not-a-dir.dll");
        std::fs::write(&file_path, b"not a directory").unwrap();
        let file_err = add_component_dll_directory(&file_path).unwrap_err();
        assert_eq!(file_err.code(), HRESULT::from_win32(ERROR_DIRECTORY.0));

        let expected = normalize_component_dir(std::fs::canonicalize(&unique).unwrap());
        let expected_key = expected.to_string_lossy().to_ascii_lowercase();

        add_component_dll_directory(&unique).unwrap();
        let count_after_first = component_dll_directories()
            .iter()
            .filter(|dir| dir.to_string_lossy().to_ascii_lowercase() == expected_key)
            .count();
        assert_eq!(count_after_first, 1);

        // Registering again via a different casing / relative segment is a no-op.
        add_component_dll_directory(unique.join(".")).unwrap();
        let count_after_second = component_dll_directories()
            .iter()
            .filter(|dir| dir.to_string_lossy().to_ascii_lowercase() == expected_key)
            .count();
        assert_eq!(count_after_second, 1);

        // Verify standard WinRT activation still works after registering custom dirs.
        let uri_factory = ro_get_activation_factory_2(h!("Windows.Foundation.Uri")).unwrap();
        assert!(uri_factory.as_object().is_some());

        // Cleanup directory (leave registry entry harmlessly inert for non-existent path).
        let _ = std::fs::remove_dir_all(&unique);
    }

    #[test]
    fn fallback_dll_names_rejects_path_traversal_and_absolute_paths() {
        use super::*;

        assert_eq!(
            fallback_dll_names("Contoso.Widgets.Button"),
            vec!["Contoso.Widgets.dll", "Contoso.dll"]
        );
        assert_eq!(fallback_dll_names("NoDotClass"), Vec::<String>::new());

        for malicious in [
            r"C:\Windows\System32\kernel32.Foo",
            r"..\..\evil.Bar",
            r"..\outside.Foo",
            "foo/bar.Baz",
            r"foo.bar\..\baz.Qux",
            ".Hidden.Foo",
            ".Foo",
            "A..B.Foo",
            "A\0B.Foo",
            "C:evil.Foo",
        ] {
            assert!(
                fallback_dll_names(malicious).is_empty(),
                "expected no fallback DLL candidates for {malicious:?}"
            );
            assert!(
                dll_get_activation_factory_fallback(&HSTRING::from(malicious), None)
                    .unwrap()
                    .is_none(),
                "fallback must not resolve {malicious:?}"
            );
        }
    }

    #[test]
    fn io_error_to_windows_error_preserves_os_error_codes() {
        use super::*;
        use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;

        let access_denied = io_error_to_windows_error(
            &std::io::Error::from_raw_os_error(ERROR_ACCESS_DENIED.0 as i32),
            "access denied".into(),
        );
        assert_eq!(
            access_denied.code(),
            HRESULT::from_win32(ERROR_ACCESS_DENIED.0)
        );

        let file_not_found = io_error_to_windows_error(
            &std::io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND.0 as i32),
            "file not found".into(),
        );
        assert_eq!(
            file_not_found.code(),
            HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)
        );

        let synthetic_perm = io_error_to_windows_error(
            &std::io::Error::new(ErrorKind::PermissionDenied, "denied"),
            "denied".into(),
        );
        assert_eq!(
            synthetic_perm.code(),
            HRESULT::from_win32(ERROR_ACCESS_DENIED.0)
        );
    }
}
