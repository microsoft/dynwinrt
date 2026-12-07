// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::mem::size_of;
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use windows::Win32::Foundation::{
    APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, FreeLibrary, HMODULE,
};
use windows::Win32::Storage::Packaging::Appx::{
    GetCurrentPackageFullName, GetCurrentPackageInfo2, PACKAGE_FILTER_DIRECT,
    PACKAGE_FILTER_DYNAMIC, PACKAGE_INFO, PACKAGE_VERSION, PACKAGE_VERSION_0,
    PackagePathType_Install,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::PCWSTR;
use windows_core::{Error, HRESULT, HSTRING, s};

/// Query process identity without activating WinRT or requiring a COM apartment.
pub fn has_package_identity() -> windows::core::Result<bool> {
    let mut length = 0;
    let status = unsafe { GetCurrentPackageFullName(&mut length, None) };
    match status {
        APPMODEL_ERROR_NO_PACKAGE => Ok(false),
        ERROR_INSUFFICIENT_BUFFER => Ok(true),
        _ => status.ok().map(|()| true),
    }
}

const E_FAIL: HRESULT = HRESULT(0x80004005_u32 as i32);
const E_INVALIDARG: HRESULT = HRESULT(0x80070057_u32 as i32);
const WINAPPSDK_BOOTSTRAP_DLL_PATH_ENV: &str = "WINAPPSDK_BOOTSTRAP_DLL_PATH";
const WINAPPSDK_RUNTIME_PACKAGE_PREFIX: &str = "Microsoft.WindowsAppRuntime.";

/// Option flags for `MddBootstrapInitialize2` (`MddBootstrapInitializeOptions` in `MddBootstrap.h`).
pub struct WinAppSdkInitializeOptions;

impl WinAppSdkInitializeOptions {
    /// Default behavior.
    pub const NONE: u32 = 0x0000;
    /// If initialization fails, call `DebugBreak()`.
    pub const ON_ERROR_DEBUG_BREAK: u32 = 0x0001;
    /// If initialization fails and a debugger is attached, call `DebugBreak()`.
    pub const ON_ERROR_DEBUG_BREAK_IF_DEBUGGER_ATTACHED: u32 = 0x0002;
    /// If initialization fails, perform a fail-fast.
    pub const ON_ERROR_FAIL_FAST: u32 = 0x0004;
    /// If a compatible Windows App Runtime framework package is not found, show UI.
    pub const ON_NO_MATCH_SHOW_UI: u32 = 0x0008;
    /// Do nothing (do not error) if the process already has package identity.
    pub const ON_PACKAGE_IDENTITY_NOOP: u32 = 0x0010;
}

/// Pack `(major, minor, build, revision)` into a Win32 `PACKAGE_VERSION` (`UINT64`)
/// matching `appmodel.h`: `(major << 48) | (minor << 32) | (build << 16) | revision`.
pub const fn pack_package_version(major: u16, minor: u16, build: u16, revision: u16) -> u64 {
    ((major as u64) << 48) | ((minor as u64) << 32) | ((build as u64) << 16) | (revision as u64)
}

/// Parse a `"major.minor.build.revision"` version string (four `u16` components) into
/// a packed Win32 `PACKAGE_VERSION` (`UINT64`).
pub fn parse_package_version(text: &str) -> windows::core::Result<u64> {
    let mut parts = text.split('.');
    let mut components = [0u16; 4];
    for slot in &mut components {
        let Some(part) = parts.next() else {
            return Err(Error::new(
                E_INVALIDARG,
                format!(
                    "Windows App SDK min_version '{text}' must have four dot-separated components (major.minor.build.revision)"
                ),
            ));
        };
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::new(
                E_INVALIDARG,
                format!(
                    "Windows App SDK min_version '{text}' contains invalid component '{part}'; expected integers 0..=65535"
                ),
            ));
        }
        *slot = part.parse::<u16>().map_err(|_| {
            Error::new(
                E_INVALIDARG,
                format!(
                    "Windows App SDK min_version '{text}' component '{part}' must be between 0 and 65535"
                ),
            )
        })?;
    }
    if parts.next().is_some() {
        return Err(Error::new(
            E_INVALIDARG,
            format!(
                "Windows App SDK min_version '{text}' must have exactly four dot-separated components (major.minor.build.revision)"
            ),
        ));
    }
    Ok(pack_package_version(
        components[0],
        components[1],
        components[2],
        components[3],
    ))
}

#[derive(Debug, Clone, Default)]
pub struct WinAppSdkBootstrapOptions {
    pub major_version: u32,
    pub minor_version: u32,
    pub build_version: u32,
    pub revision_version: u32,
    /// Optional pre-release version tag passed as `versionTag` to `MddBootstrapInitialize2`
    /// (for example `"prerelease"` or `"preview1"`). `None` or `""` passes `NULL`.
    pub version_tag: Option<String>,
    /// Optional packed Win32 `PACKAGE_VERSION` minimum runtime version passed as `minVersion`
    /// to `MddBootstrapInitialize2`. When `None` and `build_version`/`revision_version` are
    /// both `0`, passes `0` (any runtime matching `major_version.minor_version`).
    pub min_version: Option<u64>,
    /// Bitmask of [`WinAppSdkInitializeOptions`] flags passed to `MddBootstrapInitialize2`.
    pub options: u32,
    /// Explicit path to `Microsoft.WindowsAppRuntime.Bootstrap.dll`.
    /// When `None`, `WINAPPSDK_BOOTSTRAP_DLL_PATH` is required.
    pub bootstrap_dll_path: Option<String>,
}

struct BootstrapModule(HMODULE);

// `HMODULE` is a process-wide Win32 loader handle safe to free from any thread
// after `MddBootstrapShutdown()` completes.
unsafe impl Send for BootstrapModule {}

impl Drop for BootstrapModule {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

type MddBootstrapInitialize2Fn =
    unsafe extern "system" fn(u32, PCWSTR, PACKAGE_VERSION, u32) -> HRESULT;
type MddBootstrapShutdownFn = unsafe extern "system" fn();

struct BootstrapLease {
    id: u64,
    _module: Option<BootstrapModule>,
    shutdown_fn: MddBootstrapShutdownFn,
}

struct ActiveBootstrap {
    generation: u64,
    leases: Vec<BootstrapLease>,
}

static ACTIVE_BOOTSTRAP: Mutex<Option<ActiveBootstrap>> = Mutex::new(None);
static NEXT_BOOTSTRAP_GENERATION: AtomicU64 = AtomicU64::new(1);
static NEXT_LEASE_ID: AtomicU64 = AtomicU64::new(1);

struct ContextLeaseState {
    generation: u64,
    lease_id: u64,
    shutdown: AtomicBool,
}

/// Handle representing one active Windows App SDK bootstrap initialization lease.
///
/// Dropping `WinAppSdkContext` does **not** automatically call `MddBootstrapShutdown()`
/// so callers that ignore the return value keep the runtime active for the process
/// lifetime. Call [`WinAppSdkContext::shutdown`] explicitly or convert to a scoped
/// RAII guard via [`WinAppSdkContext::into_guard`].
pub struct WinAppSdkContext {
    state: Arc<ContextLeaseState>,
}

/// Scoped RAII guard for Windows App SDK bootstrap that calls `MddBootstrapShutdown()`
/// on [`Drop`] unless already shut down explicitly.
pub struct WinAppSdkGuard {
    context: WinAppSdkContext,
}

pub fn initialize_winappsdk(major: u32, minor: u32) -> crate::result::Result<WinAppSdkContext> {
    let options = WinAppSdkBootstrapOptions {
        major_version: major,
        minor_version: minor,
        ..Default::default()
    };
    initialize(options).map_err(|e| e.into())
}

pub fn initialize(options: WinAppSdkBootstrapOptions) -> windows::core::Result<WinAppSdkContext> {
    let args = resolve_bootstrap_args(&options)?;
    let dll_path = options
        .bootstrap_dll_path
        .or_else(|| std::env::var(WINAPPSDK_BOOTSTRAP_DLL_PATH_ENV).ok())
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| {
            Error::new(
                E_INVALIDARG,
                format!(
                    "Windows App SDK bootstrap DLL path is required; set {WINAPPSDK_BOOTSTRAP_DLL_PATH_ENV} or provide bootstrap_dll_path"
                ),
            )
        })?;
    if dll_path.contains('\0') {
        return Err(Error::new(
            E_INVALIDARG,
            "Windows App SDK bootstrap_dll_path must not contain NUL characters",
        ));
    }

    let dll_path_hstring = HSTRING::from(dll_path);
    let dp = PCWSTR::from_raw(dll_path_hstring.as_ptr());
    let module = BootstrapModule(unsafe { LoadLibraryW(dp) }?);

    let init_proc =
        unsafe { GetProcAddress(module.0, s!("MddBootstrapInitialize2")) }.ok_or_else(|| {
            Error::new(
                E_FAIL,
                "MddBootstrapInitialize2 was not found in the Windows App SDK bootstrap DLL",
            )
        })?;

    let shutdown_proc = unsafe { GetProcAddress(module.0, s!("MddBootstrapShutdown")) }
        .ok_or_else(|| {
            Error::new(
                E_FAIL,
                "MddBootstrapShutdown was not found in the Windows App SDK bootstrap DLL",
            )
        })?;

    let init_fn: MddBootstrapInitialize2Fn = unsafe { std::mem::transmute(init_proc) };
    let shutdown_fn: MddBootstrapShutdownFn = unsafe { std::mem::transmute(shutdown_proc) };

    initialize_with_fns(args, Some(module), init_fn, shutdown_fn)
}

fn initialize_with_fns(
    args: ResolvedBootstrapArgs,
    module: Option<BootstrapModule>,
    init_fn: MddBootstrapInitialize2Fn,
    shutdown_fn: MddBootstrapShutdownFn,
) -> windows::core::Result<WinAppSdkContext> {
    let version_tag_ptr = args
        .version_tag_utf16
        .as_ref()
        .map_or_else(PCWSTR::null, |buf| PCWSTR::from_raw(buf.as_ptr()));

    let hr = unsafe {
        init_fn(
            args.major_minor,
            version_tag_ptr,
            args.min_version,
            args.options,
        )
    };
    hr.ok()?;

    let lease_id = NEXT_LEASE_ID.fetch_add(1, Ordering::Relaxed);
    let lease = BootstrapLease {
        id: lease_id,
        _module: module,
        shutdown_fn,
    };

    let generation = {
        let mut guard = ACTIVE_BOOTSTRAP
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = guard.as_mut() {
            active.leases.push(lease);
            active.generation
        } else {
            let generation = NEXT_BOOTSTRAP_GENERATION.fetch_add(1, Ordering::Relaxed);
            *guard = Some(ActiveBootstrap {
                generation,
                leases: vec![lease],
            });
            generation
        }
    };

    Ok(WinAppSdkContext {
        state: Arc::new(ContextLeaseState {
            generation,
            lease_id,
            shutdown: AtomicBool::new(false),
        }),
    })
}

/// Balance one active Windows App SDK bootstrap initialization via `MddBootstrapShutdown()`.
///
/// Safe and idempotent when the Windows App SDK bootstrap is not currently initialized.
pub fn shutdown_winappsdk() -> windows::core::Result<()> {
    shutdown_lease(None)
}

/// Return the initialized Windows App SDK framework `resources.pri` path from the
/// current process package graph.
pub fn winappsdk_resource_pri_path() -> windows::core::Result<String> {
    let (buffer, count) = current_package_graph()?;
    let package_info = buffer.as_ptr().cast::<PACKAGE_INFO>();

    for index in 0..count {
        let info = unsafe { package_info.add(index).read_unaligned() };
        let package_full_name_ptr = info.packageFullName;
        let package_full_name = unsafe { package_full_name_ptr.to_string() }?;
        if !package_full_name.starts_with(WINAPPSDK_RUNTIME_PACKAGE_PREFIX) {
            continue;
        }

        let package_path_ptr = info.path;
        let package_path = unsafe { package_path_ptr.to_string() }?;
        let resource_pri = Path::new(&package_path).join("resources.pri");
        if resource_pri.is_file() {
            return Ok(resource_pri.to_string_lossy().into_owned());
        }
    }

    Err(Error::new(
        E_FAIL,
        "The initialized Windows App SDK runtime package was not found in the current package graph",
    ))
}

fn shutdown_lease(expected: Option<(u64, u64)>) -> windows::core::Result<()> {
    let (lease, is_final) = {
        let mut guard = ACTIVE_BOOTSTRAP
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(active) = guard.as_mut() else {
            return Ok(());
        };
        let lease = match expected {
            Some((generation, lease_id)) => {
                if active.generation != generation {
                    // A global shutdown already tore down this generation.
                    return Ok(());
                }
                let Some(index) = active.leases.iter().position(|item| item.id == lease_id) else {
                    return Ok(());
                };
                active.leases.remove(index)
            }
            None => {
                let Some(lease) = active.leases.pop() else {
                    *guard = None;
                    return Ok(());
                };
                lease
            }
        };
        let is_final = active.leases.is_empty();
        if is_final {
            *guard = None;
        }
        (lease, is_final)
    };

    let _udk_teardown = is_final.then(crate::interop::begin_framework_udk_teardown);
    // Keep `lease._module` alive across the shutdown call, then FreeLibrary on drop.
    // `_udk_teardown` suppresses FrameworkUdk cache publication until after shutdown returns.
    unsafe { (lease.shutdown_fn)() };
    drop(lease);
    Ok(())
}

impl WinAppSdkContext {
    /// Return whether this bootstrap context lease has been shut down.
    pub fn is_shutdown(&self) -> bool {
        if self.state.shutdown.load(Ordering::Acquire) {
            return true;
        }
        let guard = ACTIVE_BOOTSTRAP
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !matches!(
            guard.as_ref(),
            Some(active)
                if active.generation == self.state.generation
                    && active.leases.iter().any(|lease| lease.id == self.state.lease_id)
        )
    }

    /// Explicitly balance this bootstrap lease by calling `MddBootstrapShutdown()`.
    ///
    /// Idempotent: subsequent calls on the same context are no-ops.
    pub fn shutdown(&self) -> windows::core::Result<()> {
        if self.state.shutdown.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        shutdown_lease(Some((self.state.generation, self.state.lease_id)))
    }

    /// Convert this context into an RAII guard whose [`Drop`] calls [`Self::shutdown`].
    pub fn into_guard(self) -> WinAppSdkGuard {
        WinAppSdkGuard { context: self }
    }

    pub fn resource_pri_path(&self) -> windows::core::Result<String> {
        if self.is_shutdown() {
            return Err(Error::new(
                E_FAIL,
                "Windows App SDK bootstrap context has been shut down",
            ));
        }
        winappsdk_resource_pri_path()
    }
}

impl WinAppSdkGuard {
    pub fn is_shutdown(&self) -> bool {
        self.context.is_shutdown()
    }

    pub fn shutdown(&self) -> windows::core::Result<()> {
        self.context.shutdown()
    }

    pub fn resource_pri_path(&self) -> windows::core::Result<String> {
        self.context.resource_pri_path()
    }
}

impl Drop for WinAppSdkGuard {
    fn drop(&mut self) {
        let _ = self.context.shutdown();
    }
}

fn current_package_graph() -> windows::core::Result<(Vec<usize>, usize)> {
    // Identityless bootstrap dependencies are visible only through the dynamic filter.
    let flags = PACKAGE_FILTER_DIRECT | PACKAGE_FILTER_DYNAMIC;
    let mut buffer_length = 0;
    let mut count = 0;
    let status = unsafe {
        GetCurrentPackageInfo2(
            flags,
            PackagePathType_Install,
            &mut buffer_length,
            None,
            Some(&mut count),
        )
    };
    if status != ERROR_INSUFFICIENT_BUFFER {
        status.ok()?;
    }

    let word_count = (buffer_length as usize).div_ceil(size_of::<usize>());
    let mut buffer = vec![0usize; word_count];
    let status = unsafe {
        GetCurrentPackageInfo2(
            flags,
            PackagePathType_Install,
            &mut buffer_length,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut count),
        )
    };
    status.ok()?;

    Ok((buffer, count as usize))
}

fn package_version_from_u64(version: u64) -> PACKAGE_VERSION {
    PACKAGE_VERSION {
        Anonymous: PACKAGE_VERSION_0 { Version: version },
    }
}

struct ResolvedBootstrapArgs {
    major_minor: u32,
    version_tag_utf16: Option<Vec<u16>>,
    min_version: PACKAGE_VERSION,
    options: u32,
}

fn resolve_bootstrap_args(
    options: &WinAppSdkBootstrapOptions,
) -> windows::core::Result<ResolvedBootstrapArgs> {
    let major = version_component(options.major_version, "major")?;
    let minor = version_component(options.minor_version, "minor")?;

    let min_version = match options.min_version {
        Some(explicit) => {
            if options.build_version != 0 || options.revision_version != 0 {
                return Err(Error::new(
                    E_INVALIDARG,
                    "Specify either min_version or build_version/revision_version, not both",
                ));
            }
            package_version_from_u64(explicit)
        }
        None if options.build_version != 0 || options.revision_version != 0 => {
            let build = version_component(options.build_version, "build")?;
            let revision = version_component(options.revision_version, "revision")?;
            package_version_from_u64(pack_package_version(major, minor, build, revision))
        }
        None => package_version_from_u64(0),
    };

    let version_tag_utf16 = match options.version_tag.as_deref() {
        None | Some("") => None,
        Some(tag) => {
            if tag.contains('\0') {
                return Err(Error::new(
                    E_INVALIDARG,
                    "Windows App SDK version_tag must not contain NUL characters",
                ));
            }
            Some(tag.encode_utf16().chain(Some(0)).collect())
        }
    };

    Ok(ResolvedBootstrapArgs {
        major_minor: (u32::from(major) << 16) | u32::from(minor),
        version_tag_utf16,
        min_version,
        options: options.options,
    })
}

fn version_component(value: u32, name: &str) -> windows::core::Result<u16> {
    u16::try_from(value).map_err(|_| {
        Error::new(
            E_INVALIDARG,
            format!("Windows App SDK {name} version component must be between 0 and 65535"),
        )
    })
}

#[allow(dead_code)]
pub fn find_winappsdk_package(
    major: u32,
    minor: u32,
) -> windows::core::Result<Vec<windows::ApplicationModel::Package>> {
    use windows::Management::Deployment::{PackageManager, PackageTypes};
    use windows_core::HSTRING;

    let manager = PackageManager::new()?;
    let family = format!("Microsoft.WindowsAppRuntime.{major}.{minor}_8wekyb3d8bbwe");
    let packages = manager.FindPackagesByUserSecurityIdPackageFamilyNameWithPackageTypes(
        &HSTRING::default(),
        &HSTRING::from(family),
        PackageTypes::Framework,
    )?;

    let packages: Vec<windows::ApplicationModel::Package> = packages.into_iter().collect();
    Ok(packages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static MOCK_TEST_LOCK: Mutex<()> = Mutex::new(());
    static MOCK_INIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static MOCK_SHUTDOWN_CALLS: AtomicUsize = AtomicUsize::new(0);
    static MOCK_LAST_MAJOR_MINOR: AtomicU32 = AtomicU32::new(0);
    static MOCK_LAST_MIN_VERSION: AtomicU64 = AtomicU64::new(0);
    static MOCK_LAST_OPTIONS: AtomicU32 = AtomicU32::new(0);
    static MOCK_LAST_TAG: Mutex<Option<String>> = Mutex::new(None);
    static MOCK_NEXT_HR: AtomicU32 = AtomicU32::new(0);

    use std::sync::atomic::AtomicU32;

    unsafe extern "system" fn mock_bootstrap_init(
        major_minor: u32,
        version_tag: PCWSTR,
        min_version: PACKAGE_VERSION,
        options: u32,
    ) -> HRESULT {
        MOCK_INIT_CALLS.fetch_add(1, Ordering::SeqCst);
        MOCK_LAST_MAJOR_MINOR.store(major_minor, Ordering::SeqCst);
        MOCK_LAST_MIN_VERSION.store(unsafe { min_version.Anonymous.Version }, Ordering::SeqCst);
        MOCK_LAST_OPTIONS.store(options, Ordering::SeqCst);
        let tag = if version_tag.is_null() {
            None
        } else {
            Some(unsafe { version_tag.to_string().expect("valid utf-16 tag") })
        };
        *MOCK_LAST_TAG.lock().unwrap() = tag;
        HRESULT(MOCK_NEXT_HR.load(Ordering::SeqCst) as i32)
    }

    unsafe extern "system" fn mock_bootstrap_shutdown() {
        MOCK_SHUTDOWN_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    fn reset_mock_bootstrap() {
        *ACTIVE_BOOTSTRAP.lock().unwrap() = None;
        MOCK_INIT_CALLS.store(0, Ordering::SeqCst);
        MOCK_SHUTDOWN_CALLS.store(0, Ordering::SeqCst);
        MOCK_LAST_MAJOR_MINOR.store(0, Ordering::SeqCst);
        MOCK_LAST_MIN_VERSION.store(0, Ordering::SeqCst);
        MOCK_LAST_OPTIONS.store(0, Ordering::SeqCst);
        *MOCK_LAST_TAG.lock().unwrap() = None;
        MOCK_NEXT_HR.store(0, Ordering::SeqCst);
    }

    #[test]
    fn win32_package_version_layout_matches_appmodel_header() {
        let packed = pack_package_version(5001, 70, 1338, 42);
        let pv = package_version_from_u64(packed);
        unsafe {
            assert_eq!(pv.Anonymous.Anonymous.Major, 5001);
            assert_eq!(pv.Anonymous.Anonymous.Minor, 70);
            assert_eq!(pv.Anonymous.Anonymous.Build, 1338);
            assert_eq!(pv.Anonymous.Anonymous.Revision, 42);
        }
        assert_eq!(parse_package_version("5001.70.1338.42").unwrap(), packed);
        assert_eq!(parse_package_version("0.0.0.0").unwrap(), 0);
        for bad in [
            "",
            "1.2.3",
            "1.2.3.4.5",
            "65536.0.0.0",
            "-1.0.0.0",
            "+1.0.0.0",
            "1.2.3.a",
            "1. 2.3.4",
        ] {
            assert_eq!(parse_package_version(bad).unwrap_err().code(), E_INVALIDARG);
        }
    }

    #[test]
    fn resolve_bootstrap_args_handles_defaults_min_version_tag_and_options() {
        let default_opts = WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            ..Default::default()
        };
        let resolved = resolve_bootstrap_args(&default_opts).unwrap();
        assert_eq!(resolved.major_minor, 0x0001_0008);
        assert_eq!(unsafe { resolved.min_version.Anonymous.Version }, 0);
        assert!(resolved.version_tag_utf16.is_none());
        assert_eq!(resolved.options, 0);

        let full_opts = WinAppSdkBootstrapOptions {
            major_version: 2,
            minor_version: 1,
            version_tag: Some("preview1".to_string()),
            min_version: Some(pack_package_version(8000, 616, 304, 0)),
            options: WinAppSdkInitializeOptions::ON_NO_MATCH_SHOW_UI
                | WinAppSdkInitializeOptions::ON_PACKAGE_IDENTITY_NOOP,
            ..Default::default()
        };
        let resolved = resolve_bootstrap_args(&full_opts).unwrap();
        assert_eq!(resolved.major_minor, 0x0002_0001);
        assert_eq!(
            unsafe { resolved.min_version.Anonymous.Version },
            pack_package_version(8000, 616, 304, 0)
        );
        assert_eq!(
            resolved.version_tag_utf16.as_deref(),
            Some("preview1\0".encode_utf16().collect::<Vec<_>>().as_slice())
        );
        assert_eq!(resolved.options, 0x0018);

        // Legacy build/revision fields still pack in proper Win32 PACKAGE_VERSION order.
        let legacy_opts = WinAppSdkBootstrapOptions {
            major_version: 2,
            minor_version: 2,
            build_version: 3,
            revision_version: 4,
            ..Default::default()
        };
        let resolved = resolve_bootstrap_args(&legacy_opts).unwrap();
        assert_eq!(
            unsafe { resolved.min_version.Anonymous.Version },
            pack_package_version(2, 2, 3, 4)
        );
    }

    #[test]
    fn resolve_bootstrap_args_rejects_invalid_inputs() {
        let overflow = WinAppSdkBootstrapOptions {
            major_version: u16::MAX as u32 + 1,
            ..Default::default()
        };
        assert_eq!(
            resolve_bootstrap_args(&overflow).err().unwrap().code(),
            E_INVALIDARG
        );

        let nul_tag = WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            version_tag: Some("pre\0view".to_string()),
            ..Default::default()
        };
        assert_eq!(
            resolve_bootstrap_args(&nul_tag).err().unwrap().code(),
            E_INVALIDARG
        );

        let conflicting = WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            build_version: 1,
            min_version: Some(pack_package_version(1, 8, 1, 0)),
            ..Default::default()
        };
        assert_eq!(
            resolve_bootstrap_args(&conflicting).err().unwrap().code(),
            E_INVALIDARG
        );
    }

    #[test]
    fn bootstrap_lifecycle_supports_full_params_refcounting_idempotent_shutdown_and_raii_guard() {
        let _guard = MOCK_TEST_LOCK.lock().unwrap();
        reset_mock_bootstrap();

        // Shutdown without prior initialize is a safe no-op.
        shutdown_winappsdk().unwrap();
        assert_eq!(MOCK_SHUTDOWN_CALLS.load(Ordering::SeqCst), 0);

        let opts = WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            version_tag: Some("experimental1".to_string()),
            min_version: Some(pack_package_version(8000, 10, 20, 30)),
            options: WinAppSdkInitializeOptions::ON_PACKAGE_IDENTITY_NOOP,
            ..Default::default()
        };
        let args = resolve_bootstrap_args(&opts).unwrap();
        let ctx1 =
            initialize_with_fns(args, None, mock_bootstrap_init, mock_bootstrap_shutdown).unwrap();
        assert_eq!(MOCK_INIT_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(MOCK_LAST_MAJOR_MINOR.load(Ordering::SeqCst), 0x0001_0008);
        assert_eq!(
            MOCK_LAST_MIN_VERSION.load(Ordering::SeqCst),
            pack_package_version(8000, 10, 20, 30)
        );
        assert_eq!(MOCK_LAST_OPTIONS.load(Ordering::SeqCst), 0x0010);
        assert_eq!(
            MOCK_LAST_TAG.lock().unwrap().as_deref(),
            Some("experimental1")
        );
        assert!(!ctx1.is_shutdown());

        // Second initialization shares generation and increments lease count.
        let args2 = resolve_bootstrap_args(&WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            version_tag: Some(String::new()),
            ..Default::default()
        })
        .unwrap();
        let ctx2 =
            initialize_with_fns(args2, None, mock_bootstrap_init, mock_bootstrap_shutdown).unwrap();
        assert_eq!(MOCK_LAST_TAG.lock().unwrap().as_deref(), None);

        // Dropping WinAppSdkContext must NOT shut down automatically.
        drop(ctx2);
        assert_eq!(MOCK_SHUTDOWN_CALLS.load(Ordering::SeqCst), 0);
        assert!(!ctx1.is_shutdown());

        // Explicit shutdown on ctx1 balances one lease and is idempotent.
        ctx1.shutdown().unwrap();
        assert!(ctx1.is_shutdown());
        assert_eq!(MOCK_SHUTDOWN_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(ctx1.resource_pri_path().unwrap_err().code(), E_FAIL);
        ctx1.shutdown().unwrap();
        assert_eq!(MOCK_SHUTDOWN_CALLS.load(Ordering::SeqCst), 1);

        // Global shutdown balances the remaining lease from dropped ctx2.
        shutdown_winappsdk().unwrap();
        assert_eq!(MOCK_SHUTDOWN_CALLS.load(Ordering::SeqCst), 2);
        shutdown_winappsdk().unwrap();
        assert_eq!(MOCK_SHUTDOWN_CALLS.load(Ordering::SeqCst), 2);

        // Scoped WinAppSdkGuard calls shutdown automatically on Drop.
        {
            let args3 = resolve_bootstrap_args(&WinAppSdkBootstrapOptions {
                major_version: 2,
                minor_version: 0,
                ..Default::default()
            })
            .unwrap();
            let guard =
                initialize_with_fns(args3, None, mock_bootstrap_init, mock_bootstrap_shutdown)
                    .unwrap()
                    .into_guard();
            assert!(!guard.is_shutdown());
            assert_eq!(MOCK_SHUTDOWN_CALLS.load(Ordering::SeqCst), 2);
        }
        assert_eq!(MOCK_SHUTDOWN_CALLS.load(Ordering::SeqCst), 3);

        // Failed init must not increment lease count or prevent retry.
        MOCK_NEXT_HR.store(E_FAIL.0 as u32, Ordering::SeqCst);
        let args4 = resolve_bootstrap_args(&WinAppSdkBootstrapOptions {
            major_version: 2,
            minor_version: 0,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            initialize_with_fns(args4, None, mock_bootstrap_init, mock_bootstrap_shutdown)
                .err()
                .unwrap()
                .code(),
            E_FAIL
        );
        assert!(ACTIVE_BOOTSTRAP.lock().unwrap().is_none());

        reset_mock_bootstrap();
    }

    #[test]
    fn initialize_missing_exports_cleans_up_loaded_module_and_returns_error() {
        let err = initialize(WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            bootstrap_dll_path: Some("kernel32.dll".to_string()),
            ..Default::default()
        })
        .err()
        .expect("kernel32.dll lacks MddBootstrapInitialize2");
        assert_eq!(err.code(), E_FAIL);
        assert!(
            err.message().contains("MddBootstrapInitialize2"),
            "unexpected error: {}",
            err.message()
        );
    }

    #[test]
    fn per_lease_shutdown_calls_exact_paired_provider_regardless_of_order() {
        static SHUTDOWN_A: AtomicUsize = AtomicUsize::new(0);
        static SHUTDOWN_B: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn shutdown_a() {
            SHUTDOWN_A.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "system" fn shutdown_b() {
            SHUTDOWN_B.fetch_add(1, Ordering::SeqCst);
        }

        let _guard = MOCK_TEST_LOCK.lock().unwrap();
        reset_mock_bootstrap();
        SHUTDOWN_A.store(0, Ordering::SeqCst);
        SHUTDOWN_B.store(0, Ordering::SeqCst);

        let args_a = resolve_bootstrap_args(&WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            ..Default::default()
        })
        .unwrap();
        let args_b = resolve_bootstrap_args(&WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            ..Default::default()
        })
        .unwrap();

        let ctx_a = initialize_with_fns(args_a, None, mock_bootstrap_init, shutdown_a).unwrap();
        let ctx_b = initialize_with_fns(args_b, None, mock_bootstrap_init, shutdown_b).unwrap();

        // Shut down A first (out of LIFO order): must invoke shutdown_a, leaving B live.
        ctx_a.shutdown().unwrap();
        assert!(ctx_a.is_shutdown());
        assert!(!ctx_b.is_shutdown());
        assert_eq!(SHUTDOWN_A.load(Ordering::SeqCst), 1);
        assert_eq!(SHUTDOWN_B.load(Ordering::SeqCst), 0);

        // Repeat shutdown on A is a no-op and must not touch B.
        ctx_a.shutdown().unwrap();
        assert!(!ctx_b.is_shutdown());
        assert_eq!(SHUTDOWN_A.load(Ordering::SeqCst), 1);
        assert_eq!(SHUTDOWN_B.load(Ordering::SeqCst), 0);

        // Shut down B: must invoke shutdown_b exactly once.
        ctx_b.shutdown().unwrap();
        assert!(ctx_b.is_shutdown());
        assert_eq!(SHUTDOWN_A.load(Ordering::SeqCst), 1);
        assert_eq!(SHUTDOWN_B.load(Ordering::SeqCst), 1);

        reset_mock_bootstrap();
    }

    #[test]
    #[ignore] // Requires WINAPPSDK_BOOTSTRAP_DLL_PATH env variable
    fn test_initialize() {
        let options = WinAppSdkBootstrapOptions {
            major_version: 1,
            minor_version: 8,
            ..Default::default()
        };
        let context = initialize(options).unwrap();
        assert!(Path::new(&context.resource_pri_path().unwrap()).is_file());
    }
}
