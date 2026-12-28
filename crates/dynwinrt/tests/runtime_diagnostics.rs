// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Isolated from unrelated owners in the parallel unit test executable.
use dynwinrt::delegate::{
    DelegateThreadingPolicy, try_create_delegate, try_create_delegate_with_signature,
};
use dynwinrt::win32::{
    Cleanup, OwnedResource, io::IocpRuntime, message_window::Win32MessageWindow,
};
use dynwinrt::win32_callback::{CallbackType, CallbackValue, Win32Callback};
use dynwinrt::{
    AsyncCompletion, AsyncInfo, CoreRuntimeDiagnostics as Diagnostics, MetadataTable, WinRTValue,
};
use std::sync::mpsc;
use std::time::Duration;
use windows::Foundation::MemoryBuffer;
use windows::System::Threading::{ThreadPool, WorkItemHandler};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Com::CoTaskMemAlloc;
use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS};
use windows_core::{GUID, HRESULT, HSTRING, Interface};

#[test]
fn native_owners_not_aliases_or_closed_shells() -> dynwinrt::Result<()> {
    let baseline = Diagnostics::snapshot();
    let iid = GUID::from_u128(0x2d687bc9_8072_4427_9e72_0ed043df65bc);
    let delegate = try_create_delegate(iid, vec![], Box::new(|_| HRESULT(0)))?;
    let alias = delegate.clone();
    let planned = try_create_delegate_with_signature(
        iid,
        dynwinrt::MethodSignature::new(&MetadataTable::new()),
        DelegateThreadingPolicy::Agile,
        Box::new(|_| Ok(vec![])),
    )?;
    drop(delegate);
    assert_eq!(Diagnostics::snapshot().delegates, baseline.delegates + 2);
    drop((alias, planned));

    dynwinrt::ensure_winrt_apartment()?;
    let buffer = MemoryBuffer::Create(16)?;
    let reference = buffer.CreateReference()?;
    let owner = WinRTValue::object(buffer.cast()?);
    let pin = dynwinrt::acquire_memory_buffer_lease_from_buffer(&owner)?;
    let other = dynwinrt::acquire_memory_buffer_lease_from_reference_with_parent(
        &WinRTValue::object(reference.cast()?),
        owner.as_object().as_ref(),
    )?;
    assert_eq!(
        Diagnostics::snapshot().memory_buffer_pins,
        baseline.memory_buffer_pins + 2
    );
    drop((pin, other));
    reference.Close()?;
    buffer.Close()?;

    let name = HSTRING::from(format!(
        r"\\.\pipe\dynwinrt-diagnostics-{}",
        std::process::id()
    ));
    let handle = unsafe {
        CreateNamedPipeW(
            &name,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            None,
        )
    };
    assert!(!handle.is_invalid());
    let resource = unsafe { OwnedResource::adopt(handle.0 as usize, Cleanup::CloseHandle) }?;
    let pointer = unsafe { CoTaskMemAlloc(16) };
    let allocation = unsafe { OwnedResource::adopt(pointer as usize, Cleanup::CoTaskMemFree) }?;
    let io = IocpRuntime::shared()
        .unwrap()
        .prepare_connect_named_pipe(&resource)
        .unwrap();
    assert_eq!(
        Diagnostics::snapshot().win32_pending_io,
        baseline.win32_pending_io
    );
    let cancel = io.cancellation();
    let (tx, rx) = mpsc::channel();
    io.submit(1, tx).unwrap();
    assert!(resource.close().is_err());
    let busy = Diagnostics::snapshot();
    assert_eq!(busy.win32_resources, baseline.win32_resources + 2);
    assert_eq!(busy.win32_allocations, baseline.win32_allocations + 1);
    assert_eq!(busy.win32_pending_io, baseline.win32_pending_io + 1);
    cancel.cancel();
    let completion = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(completion.result().is_err());
    assert_eq!(
        Diagnostics::snapshot().win32_pending_io,
        baseline.win32_pending_io
    );
    drop((completion, allocation));
    resource.close()?;
    resource.close()?;

    let callback = Win32Callback::new(vec![], CallbackType::Void, None, |_| {
        Ok(CallbackValue::Void)
    })
    .unwrap();
    let (window, _messages) = Win32MessageWindow::new()?;
    assert_eq!(
        Diagnostics::snapshot().win32_callbacks,
        baseline.win32_callbacks + 1
    );
    assert_eq!(
        Diagnostics::snapshot().win32_message_windows,
        baseline.win32_message_windows + 1
    );
    callback.release();
    callback.release();
    window.close()?;
    window.close()?;
    assert_eq!(Diagnostics::snapshot(), baseline);
    drop((resource, callback, window));
    assert_eq!(Diagnostics::snapshot(), baseline);
    completion_retires_before_the_observer_is_dropped()
}

fn completion_retires_before_the_observer_is_dropped() -> dynwinrt::Result<()> {
    let (resume, gate) = mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let action = ThreadPool::RunAsync(&WorkItemHandler::new(move |_| {
        let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(10));
        Ok(())
    }))?;
    let info = AsyncInfo {
        info: action.cast()?,
        async_type: MetadataTable::new().async_action(),
    };
    let baseline = Diagnostics::snapshot();
    let observer = AsyncCompletion::attach(&info)?;
    // WinRT rejects a second SetCompleted. Its unpublished handler must
    // roll back without retiring the first registration.
    assert!(AsyncCompletion::attach(&info).is_err());
    let future = dynwinrt::WinRTAsyncFuture::from_completion(info, observer.clone());
    let active = Diagnostics::snapshot();
    assert_eq!(active.async_operations, baseline.async_operations + 1);
    assert_eq!(active.async_pending_waits, baseline.async_pending_waits + 1);
    resume.send(()).unwrap();
    assert_eq!(
        observer.wait_terminal_timeout(Duration::from_secs(10)),
        Some(dynwinrt::AsyncStatus::Completed)
    );
    assert_eq!(
        Diagnostics::snapshot().async_pending_waits,
        baseline.async_pending_waits
    );
    drop(future);
    assert_eq!(
        Diagnostics::snapshot().async_operations,
        baseline.async_operations
    );
    Ok(())
}
