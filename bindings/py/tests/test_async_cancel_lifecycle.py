# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Cancellation, callback-drain, resource-close, and apartment teardown tests."""

import asyncio
import gc
import os
import subprocess
import sys
import textwrap
import threading
import time
import types
import weakref

import pytest

import dynwinrt
from dynwinrt import (
    DynWinRTValue,
    RoApartment,
    projected_lifetime_scope,
    retry_pending_apartment_close,
    ro_initialize,
    ro_uninitialize,
    shutdown_python_callbacks,
)
from dynwinrt.dynwinrt import _DynWinRTAsync, _DynWinRTAsyncWithProgress

try:
    from dynwinrt.dynwinrt import _TestSlowCancelResource
except ImportError:
    _TestSlowCancelResource = None

requires_test_hooks = pytest.mark.skipif(
    _TestSlowCancelResource is None,
    reason="requires dynwinrt built with --features test-hooks",
)


def _run_child(code: str, *, timeout: int = 60) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env.update(
        PYTHONUNBUFFERED="1",
        PYTHONFAULTHANDLER="1",
        PYTHONDONTWRITEBYTECODE="1",
    )
    result = subprocess.run(
        [sys.executable, "-B", "-c", textwrap.dedent(code)],
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    assert result.returncode == 0, (
        f"exit 0x{result.returncode & 0xFFFFFFFF:08X}\n"
        f"STDOUT:\n{result.stdout}\nSTDERR:\n{result.stderr}"
    )
    return result


# ======================================================================
# Tests that run on default builds (real Windows APIs, no test-hooks)
# ======================================================================


def test_wait_terminal_validation_and_fast_completion(tmp_path):
    with pytest.raises(RuntimeError, match="not an async value"):
        DynWinRTValue.from_i32(1).wait_terminal()

    with RoApartment():
        from dynwinrt import DynWinRTMethodSig, DynWinRTType, WinGUID

        path = tmp_path / "wait-terminal.txt"
        path.write_text("ok")
        statics_iid = WinGUID.parse("5984c710-daf2-43c8-8bb4-a4d3eacfd03f")
        file_iid = WinGUID.parse("fa3f6186-4214-428c-a64c-14c9ac7315ea")
        file_type = DynWinRTType.runtime_class(
            "Windows.Storage.StorageFile", DynWinRTType.interface(file_iid)
        )
        statics = DynWinRTType.register_interface(
            "Tests.IStorageFileStaticsWaitTerminal", statics_iid
        ).add_method(
            "GetFileFromPathAsync",
            DynWinRTMethodSig()
            .add_in(DynWinRTType.hstring())
            .add_out(DynWinRTType.i_async_operation(file_type)),
        )
        factory = DynWinRTValue.activation_factory(
            "Windows.Storage.StorageFile"
        ).cast(statics_iid)
        before = dynwinrt.get_runtime_diagnostics().winrt.async_operations
        raw = statics.method(6).invoke(
            factory, [DynWinRTValue.from_hstring(str(path))]
        )
        assert dynwinrt.get_runtime_diagnostics().winrt.async_operations == before + 1
        with pytest.raises(TypeError, match="single-shot WinRT async operation"):
            dynwinrt.unwrap_native_value(raw)
        op = _DynWinRTAsync(raw, lambda v: v)
        for bad in (-1.0, float("nan"), float("inf"), 1e20, sys.float_info.max):
            with pytest.raises(ValueError):
                op.wait_terminal(bad)
            with pytest.raises(ValueError):
                raw.wait_terminal(bad)
        assert op.wait_terminal(5.0) is True
        assert raw.wait_terminal(0.0) is True
        # Huge finite Duration that overflows Windows QPC Instant::now() + d must not panic.
        assert op.wait_terminal(1e12) is True
        assert raw.wait_terminal(1e12) is True
        raw.release()
        assert dynwinrt.get_runtime_diagnostics().winrt.async_operations == before + 1
        op.release()
        assert dynwinrt.get_runtime_diagnostics().winrt.async_operations == before
        factory.release()


def test_httpclient_streaming_cancel_and_immediate_apartment_exit_subprocess():
    result = _run_child("""
        import asyncio
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        import threading
        import time
        from dynwinrt import (
            DynWinRTMethodSig, DynWinRTType, DynWinRTValue, RoApartment, WinGUID,
        )
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress

        chunk = b"streaming-chunk-" * 2048
        stop_server_stream = threading.Event()

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                total = len(chunk) * 64
                self.send_response(200)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Length", str(total))
                self.end_headers()
                for _ in range(64):
                    if stop_server_stream.is_set():
                        break
                    try:
                        self.wfile.write(chunk)
                        self.wfile.flush()
                    except OSError:
                        break
                    time.sleep(0.015)

            def log_message(self, format, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        host, port = server.server_address
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with RoApartment():
                uri_factory_iid = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
                client_iid = WinGUID.parse("7fda1151-3574-4880-a8ba-e6b1e0061f3d")
                ref_u64 = DynWinRTType.parameterized(
                    WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
                    [DynWinRTType.u64_type()],
                )
                stage = DynWinRTType.enum_type("Windows.Web.Http.HttpProgressStage")
                progress_struct = DynWinRTType.struct_type(
                    "Windows.Web.Http.HttpProgress",
                    [
                        stage,
                        DynWinRTType.u64_type(),
                        ref_u64,
                        DynWinRTType.u64_type(),
                        ref_u64,
                        DynWinRTType.u32_type(),
                    ],
                )
                uri_factory_t = DynWinRTType.register_interface(
                    "Tests.IUriFactoryHttpCancelSubprocess", uri_factory_iid
                ).add_method(
                    "CreateUri",
                    DynWinRTMethodSig().add_in(DynWinRTType.hstring()).add_out(DynWinRTType.object()),
                )
                client_t = DynWinRTType.register_interface(
                    "Tests.IHttpClientCancelSubprocess", client_iid
                )
                for name in ("DeleteAsync", "GetAsync", "GetWithOptionAsync", "GetBufferAsync", "GetInputStreamAsync"):
                    client_t = client_t.add_method(name, DynWinRTMethodSig())
                client_t = client_t.add_method(
                    "GetStringAsync",
                    DynWinRTMethodSig()
                    .add_in(DynWinRTType.object())
                    .add_out(DynWinRTType.i_async_operation_with_progress(DynWinRTType.hstring(), progress_struct)),
                )
                uri_factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri").cast(uri_factory_iid)
                uri = uri_factory_t.method(6).invoke(
                    uri_factory, [DynWinRTValue.from_hstring(f"http://{host}:{port}/stream")]
                )
                client = DynWinRTValue.activation_factory("Windows.Web.Http.HttpClient").activate()
                client_view = client.cast(client_iid)

                async def run():
                    raw = client_t.method(11).invoke(client_view, [uri])
                    op = _DynWinRTAsyncWithProgress(raw, lambda v: v.to_string(), lambda v: v.as_struct().get_u64(3))
                    seen = asyncio.Event()
                    tokens = []

                    def on_progress(bytes_received):
                        tokens.append(bytes_received)
                        seen.set()

                    op.progress(on_progress)
                    task = asyncio.create_task(op)
                    await asyncio.wait_for(seen.wait(), timeout=5)
                    task.cancel()
                    try:
                        await task
                    except asyncio.CancelledError:
                        pass
                    else:
                        raise AssertionError("expected CancelledError")
                    # Operation must already be terminal when await task returns.
                    assert raw.wait_terminal(0.0) is True

                asyncio.run(run())
        finally:
            stop_server_stream.set()
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)
        print("http-cancel-apartment-exit-ok", flush=True)
    """)
    assert "http-cancel-apartment-exit-ok" in result.stdout


# ======================================================================
# Synthetic slow-canceling COM fixture tests (Aion-equivalent lifecycle)
# ======================================================================


@requires_test_hooks
def test_slow_cancel_streaming_with_immediate_resource_close_and_apartment_exit_subprocess():
    """Exact Aion pattern: task.cancel() -> CancelledError -> immediate with-block close() -> RoApartment exit."""
    result = _run_child("""
        import asyncio
        from dynwinrt import RoApartment
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress, _TestSlowCancelResource

        with RoApartment():
            async def main():
                with _TestSlowCancelResource() as model:
                    with _TestSlowCancelResource() as ctx:
                        raw, probe = ctx.start_operation(
                            mode="slow_cancel",
                            agile=True,
                            progress_interval_ms=3,
                            cancel_delay_ms=80,
                            post_cancel_progress=4,
                        )
                        op = _DynWinRTAsyncWithProgress(
                            raw, lambda v: v.to_string(), lambda v: v.to_string()
                        )
                        tokens = []
                        first_token = asyncio.Event()
                        cancelled_flag = False

                        def on_token(tok):
                            assert not cancelled_flag, f"late Python progress after cancel: {tok}"
                            tokens.append(tok)
                            first_token.set()

                        op.progress(on_token)
                        task = asyncio.create_task(op)
                        await asyncio.wait_for(first_token.wait(), timeout=5)
                        cancelled_flag = True
                        task.cancel()
                        try:
                            await task
                        except asyncio.CancelledError:
                            pass
                        else:
                            raise AssertionError("expected CancelledError")

                        # Native cancel + slow unwind must have completed BEFORE leaving with ctx!
                        assert probe.cancel_count >= 1
                        assert probe.completed_invocations == 1
                        assert probe.post_cancel_progress_invocations >= 1
                        assert probe.status == 2  # AsyncStatus.Canceled
                    assert ctx.is_closed
                    assert not ctx.closed_while_active
                    assert ctx.use_after_close_count == 0
                assert model.is_closed
                assert not model.closed_while_active
                assert probe.wait_worker_exit(5000)

            asyncio.run(main())
        print("aion-slow-cancel-lifecycle-ok", flush=True)
    """)
    assert "aion-slow-cancel-lifecycle-ok" in result.stdout


@requires_test_hooks
def test_unwrap_rejection_preserves_progress_and_scope_cancel_drain():
    with RoApartment(), _TestSlowCancelResource() as ctx:
        with projected_lifetime_scope():
            raw, probe = ctx.start_operation(mode="slow_cancel", progress_interval_ms=2)
            progress = threading.Event()
            raw.on_progress(lambda _: progress.set())
            with pytest.raises(TypeError, match="single-shot WinRT async operation"):
                dynwinrt.unwrap_native_value(raw)
            progress.clear()
            assert progress.wait(5)
            raw.cancel()
        assert ctx.active_ops == 0
        assert probe.completed_invocations == 1
        assert probe.cancel_count >= 1
    assert not ctx.closed_while_active


@requires_test_hooks
def test_one_tick_task_cancel_drains_before_resource_close():
    """Cancelling a task after a single event-loop tick must still drain before close()."""
    with RoApartment():
        async def run():
            with _TestSlowCancelResource() as ctx:
                raw, probe = ctx.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=70,
                    post_cancel_progress=3,
                )
                op = _DynWinRTAsyncWithProgress(
                    raw, lambda v: v.to_string(), lambda v: v.to_string()
                )
                task = asyncio.create_task(op)
                await asyncio.sleep(0)
                task.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await task
                assert probe.cancel_count >= 1
                assert probe.completed_invocations == 1
                assert probe.status == 2
                assert ctx.active_ops == 0
            assert not ctx.closed_while_active
            assert ctx.use_after_close_count == 0
            assert probe.wait_worker_exit(5000)

        asyncio.run(run())


@requires_test_hooks
def test_burst_progress_callback_cancels_task_safely():
    """on_token calling task.cancel() during a burst of queued tokens must not break drain."""
    with RoApartment():
        async def run():
            with _TestSlowCancelResource() as ctx:
                raw, probe = ctx.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=1,
                    cancel_delay_ms=80,
                    post_cancel_progress=5,
                )
                op = _DynWinRTAsyncWithProgress(
                    raw, lambda v: v.to_string(), lambda v: v.to_string()
                )
                tokens = []
                task = asyncio.create_task(op)

                def on_token(tok):
                    tokens.append(tok)
                    if len(tokens) >= 3:
                        task.cancel()

                op.progress(on_token)
                with pytest.raises(asyncio.CancelledError):
                    await task
                assert probe.completed_invocations == 1
                assert probe.post_cancel_progress_invocations >= 1
                assert ctx.active_ops == 0
            assert not ctx.closed_while_active
            assert ctx.use_after_close_count == 0
            assert probe.wait_worker_exit(5000)

        asyncio.run(run())


@requires_test_hooks
@pytest.mark.parametrize("eager", [False, True])
def test_asyncio_wait_for_and_direct_await_cancel_wait_for_terminal(eager):
    if eager and not hasattr(asyncio, "eager_task_factory"):
        pytest.skip("eager_task_factory requires Python 3.12+")

    with RoApartment():
        async def run():
            if eager:
                asyncio.get_running_loop().set_task_factory(asyncio.eager_task_factory)

            # 1. asyncio.wait_for timeout cancels and waits for native terminal state
            with _TestSlowCancelResource() as ctx1:
                raw1, probe1 = ctx1.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=70,
                    post_cancel_progress=3,
                )
                op1 = _DynWinRTAsyncWithProgress(
                    raw1, lambda v: v.to_string(), lambda v: v.to_string()
                )
                with pytest.raises(TimeoutError):
                    await asyncio.wait_for(op1, timeout=0.02)
                assert probe1.completed_invocations == 1
                assert ctx1.active_ops == 0
            assert not ctx1.closed_while_active
            assert probe1.wait_worker_exit(5000)

            # 2. Enclosing task cancelled while directly awaiting `await op`
            with _TestSlowCancelResource() as ctx2:
                raw2, probe2 = ctx2.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=70,
                    post_cancel_progress=3,
                )
                op2 = _DynWinRTAsyncWithProgress(
                    raw2, lambda v: v.to_string(), lambda v: v.to_string()
                )
                started = asyncio.Event()

                async def caller():
                    started.set()
                    return await op2

                parent = asyncio.create_task(caller())
                await started.wait()
                await asyncio.sleep(0.01)
                parent.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await parent
                assert probe2.completed_invocations == 1
                assert ctx2.active_ops == 0
            assert not ctx2.closed_while_active
            assert probe2.wait_worker_exit(5000)

        asyncio.run(run())


@requires_test_hooks
def test_op_cancel_inside_progress_callback_waits_for_terminal():
    with RoApartment():
        async def run():
            with _TestSlowCancelResource() as ctx:
                raw, probe = ctx.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=70,
                    post_cancel_progress=3,
                )
                op = _DynWinRTAsyncWithProgress(
                    raw, lambda v: v.to_string(), lambda v: v.to_string()
                )
                seen = []

                def on_token(tok):
                    seen.append(tok)
                    op.cancel()

                op.progress(on_token)
                with pytest.raises(asyncio.CancelledError):
                    await op
                assert len(seen) >= 1
                assert probe.completed_invocations == 1
                assert ctx.active_ops == 0
                # Direct re-await observes cached CancelledError.
                with pytest.raises(asyncio.CancelledError) as cancelled:
                    await op
                info = dynwinrt.inspect_error(cancelled.value)
                assert info.surface == "winrt" and info.code == "ERR_WINRT_CANCELED"
            assert not ctx.closed_while_active
            assert probe.wait_worker_exit(5000)

        asyncio.run(run())


@requires_test_hooks
def test_race_complete_on_cancel_and_error_modes():
    with RoApartment():
        async def run():
            # Race complete on cancel: await task still raises CancelledError after terminal state
            with _TestSlowCancelResource() as ctx1:
                raw1, probe1 = ctx1.start_operation(
                    mode="race_complete",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=50,
                    post_cancel_progress=2,
                    result_text="raced-ok",
                )
                op1 = _DynWinRTAsyncWithProgress(
                    raw1, lambda v: v.to_string(), lambda v: v.to_string()
                )
                task = asyncio.create_task(op1)
                await asyncio.sleep(0.01)
                task.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await task
                assert probe1.completed_invocations == 1
                assert probe1.status == 1  # AsyncStatus.Completed
            assert not ctx1.closed_while_active
            assert probe1.wait_worker_exit(5000)

            # Error mode surfaces exact OSError.winerror
            with _TestSlowCancelResource() as ctx2:
                raw2, probe2 = ctx2.start_operation(
                    mode="error",
                    agile=True,
                    progress_interval_ms=2,
                    initial_progress=2,
                    error_hresult=-2147024891,  # E_ACCESSDENIED
                )
                op2 = _DynWinRTAsyncWithProgress(
                    raw2, lambda v: v.to_string(), lambda v: v.to_string()
                )
                with pytest.raises(OSError) as exc_info:
                    await op2
                assert exc_info.value.winerror == -2147024891
                info = dynwinrt.inspect_error(exc_info.value)
                assert info.surface == "winrt" and info.code == "ERR_ACCESS_DENIED"
                with pytest.raises(OSError) as replay:
                    await op2
                assert replay.value is not exc_info.value
                assert dynwinrt.inspect_error(replay.value) == info
                assert probe2.completed_invocations == 1
            assert not ctx2.closed_while_active
            assert probe2.wait_worker_exit(5000)

        asyncio.run(run())


@requires_test_hooks
def test_hung_op_double_cancel_escape_hatch_and_fail_closed_apartment_retry():
    """Second cancel escapes a hung op; RoApartment/scope fail closed until settled, then retry succeeds."""
    result = _run_child("""
        import asyncio
        import time
        from dynwinrt import RoApartment, projected_lifetime_scope
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress, _TestSlowCancelResource

        apartment = RoApartment()
        apartment.__enter__()
        ctx = _TestSlowCancelResource()
        raw, probe = ctx.start_operation(
            mode="ignore_cancel",
            agile=True,
            progress_interval_ms=5,
        )
        op = _DynWinRTAsyncWithProgress(
            raw, lambda v: v.to_string(), lambda v: v.to_string()
        )

        async def run():
            task = asyncio.create_task(op)
            await asyncio.sleep(0.015)
            # First cancel starts drain; wait_for triggers SECOND cancel at 40ms escape hatch.
            task.cancel()
            t0 = time.monotonic()
            try:
                await asyncio.wait_for(task, timeout=0.04)
            except (asyncio.CancelledError, TimeoutError):
                pass
            elapsed = time.monotonic() - t0
            assert elapsed < 1.0, f"double cancel escape hatch hung ({elapsed}s)"
            assert probe.cancel_count >= 1
            assert probe.completed_invocations == 0

            # Closing apartment inside running asyncio loop with active cancelled op fails closed immediately.
            try:
                apartment.close()
            except RuntimeError as err:
                assert "cancelled" in str(err).lower() or "winding down" in str(err).lower(), err
            else:
                raise AssertionError("apartment closed while hung op was still running")

        asyncio.run(run())

        # Outside asyncio loop, wait_terminal(0.02) returns False without blocking forever.
        assert op.wait_terminal(0.02) is False
        # Release the hung native worker; now apartment close succeeds cleanly.
        probe.release_hung()
        assert op.wait_terminal(5.0) is True
        ctx.close()
        assert not ctx.closed_while_active
        apartment.close()
        assert probe.wait_worker_exit(5000)
        print("hung-op-double-cancel-and-retry-ok", flush=True)
    """)
    assert "hung-op-double-cancel-and-retry-ok" in result.stdout


@requires_test_hooks
def test_unawaited_cancel_and_release_drained_by_ro_apartment_and_scope():
    """Even after op.cancel(); op.release(), RoApartment and ProjectedLifetimeScope drain before teardown."""
    result = _run_child("""
        from dynwinrt import RoApartment, projected_lifetime_scope
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress, _TestSlowCancelResource

        # 1. ProjectedLifetimeScope drains even after op.release()
        with RoApartment():
            ctx1 = _TestSlowCancelResource()
            with projected_lifetime_scope():
                raw1, probe1 = ctx1.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=70,
                    post_cancel_progress=2,
                )
                op1 = _DynWinRTAsyncWithProgress(
                    raw1, lambda v: v.to_string(), lambda v: v.to_string()
                )
                op1.cancel()
                op1.release()
                raw1.release()
            # Scope exit must have drained the cancelled agile op!
            assert probe1.completed_invocations == 1
            ctx1.close()
            assert not ctx1.closed_while_active
            assert probe1.wait_worker_exit(5000)

        # 2. RoApartment.__exit__ drains even after op.release() and del op
        ctx2 = _TestSlowCancelResource()
        with RoApartment():
            raw2, probe2 = ctx2.start_operation(
                mode="slow_cancel",
                agile=True,
                progress_interval_ms=2,
                cancel_delay_ms=70,
                post_cancel_progress=2,
            )
            raw2.cancel()
            raw2.release()
            del raw2
        assert probe2.completed_invocations == 1
        ctx2.close()
        assert not ctx2.closed_while_active
        assert probe2.wait_worker_exit(5000)
        print("unawaited-cancel-drain-ok", flush=True)
    """)
    assert "unawaited-cancel-drain-ok" in result.stdout


@requires_test_hooks
def test_sync_cancel_and_wait_terminal_and_raw_on_progress():
    """Raw DynWinRTValue on_progress + cancel() + wait()/wait_terminal() reuses single SetCompleted."""
    result = _run_child("""
        import asyncio
        import gc
        import threading
        import weakref
        from dynwinrt import RoApartment, get_runtime_diagnostics
        from dynwinrt.dynwinrt import _TestSlowCancelResource

        with RoApartment():
            with _TestSlowCancelResource() as ctx:
                raw, probe = ctx.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=80,
                    post_cancel_progress=4,
                )
                assert get_runtime_diagnostics().winrt.async_operations == 1
                assert get_runtime_diagnostics().winrt.async_pending_waits == 0
                assert not raw.wait_terminal(0)
                assert get_runtime_diagnostics().winrt.async_pending_waits == 1
                got_progress = threading.Event()
                received = []
                cancelled = threading.Event()

                class RawObserver:
                    def __call__(self, value):
                        received.append(value.to_string())
                        got_progress.set()

                observer = RawObserver()
                observer_ref = weakref.ref(observer)
                raw.on_progress(observer)
                assert got_progress.wait(5), "raw progress never fired"

                raw.cancel()
                cancelled.set()
                # Short timeout returns False while still unwinding, then full wait settles cleanly.
                assert raw.wait_terminal(0.005) is False
                assert raw.wait_terminal(5.0) is True
                assert probe.completed_invocations == 1
                assert probe.post_cancel_progress_invocations >= 1
                assert get_runtime_diagnostics().winrt.async_pending_waits == 0

                # Calling wait() after cancel+wait_terminal must raise CancelledError (not E_ILLEGAL_METHOD_CALL or E_ILLEGAL_DELEGATE_ASSIGNMENT).
                try:
                    raw.wait()
                except asyncio.CancelledError:
                    pass
                else:
                    raise AssertionError("expected CancelledError from raw.wait()")

                raw.release()
                assert get_runtime_diagnostics().winrt.async_operations == 0
                del observer, raw
                gc.collect()
                assert observer_ref() is None, "raw progress observer was leaked"
            assert not ctx.closed_while_active
            assert probe.wait_worker_exit(5000)
        print("raw-progress-cancel-wait-ok", flush=True)
    """)
    assert "raw-progress-cancel-wait-ok" in result.stdout


@requires_test_hooks
def test_non_agile_async_operation_lifecycle_and_fail_closed_apartment():
    result = _run_child("""
        import asyncio
        from dynwinrt import RO_INIT_SINGLETHREADED, RoApartment
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress, _TestSlowCancelResource

        with RoApartment(RO_INIT_SINGLETHREADED) as apartment:
            # 1. Event-driven completion & cancellation drain on non-agile op
            async def run_normal_and_cancel():
                with _TestSlowCancelResource() as ctx1:
                    raw1, probe1 = ctx1.start_operation(
                        mode="complete",
                        agile=False,
                        progress_interval_ms=2,
                        initial_progress=2,
                        result_text="nonagile-ok",
                    )
                    op1 = _DynWinRTAsyncWithProgress(
                        raw1, lambda v: v.to_string(), lambda v: v.to_string()
                    )
                    assert await op1 == "nonagile-ok"
                    assert probe1.completed_invocations == 1
                assert not ctx1.closed_while_active
                assert probe1.wait_worker_exit(5000)

                with _TestSlowCancelResource() as ctx2:
                    raw2, probe2 = ctx2.start_operation(
                        mode="slow_cancel",
                        agile=False,
                        progress_interval_ms=2,
                        cancel_delay_ms=60,
                        post_cancel_progress=2,
                    )
                    op2 = _DynWinRTAsyncWithProgress(
                        raw2, lambda v: v.to_string(), lambda v: v.to_string()
                    )
                    task = asyncio.create_task(op2)
                    await asyncio.sleep(0.01)
                    task.cancel()
                    try:
                        await task
                    except asyncio.CancelledError:
                        pass
                    else:
                        raise AssertionError("expected CancelledError")
                    assert probe2.completed_invocations == 1
                assert not ctx2.closed_while_active
                assert probe2.wait_worker_exit(5000)

            asyncio.run(run_normal_and_cancel())

            # 2. Unsettled cancelled non-agile op fails closed at STA apartment close without blocking
            ctx3 = _TestSlowCancelResource()
            raw3, probe3 = ctx3.start_operation(
                mode="ignore_cancel",
                agile=False,
                progress_interval_ms=5,
            )
            raw3.cancel()
            try:
                apartment.close()
            except RuntimeError as err:
                assert "non-agile" in str(err), err
            else:
                raise AssertionError("STA apartment closed while non-agile op was still running")

            probe3.release_hung()
            assert probe3.wait_worker_exit(5000)
            ctx3.close()
            assert not ctx3.closed_while_active
        print("nonagile-lifecycle-ok", flush=True)
    """)
    assert "nonagile-lifecycle-ok" in result.stdout


@requires_test_hooks
def test_atexit_and_shutdown_gate_drain_slow_canceling_ops_subprocess():
    """Subprocess exiting immediately after cancel (with raw ro_initialize) must drain cleanly without 0xC0000005."""
    result = _run_child("""
        import threading
        from dynwinrt import ro_initialize
        from dynwinrt.dynwinrt import _TestSlowCancelResource

        ro_initialize(1)
        ctx = _TestSlowCancelResource()
        raw, probe = ctx.start_operation(
            mode="slow_cancel",
            agile=True,
            progress_interval_ms=2,
            cancel_delay_ms=100,
            post_cancel_progress=6,
        )
        seen = threading.Event()
        raw.on_progress(lambda v: seen.set())
        assert seen.wait(5)
        raw.cancel()
        # Exit process immediately without awaiting or calling RoApartment.__exit__!
        # atexit must close callback gate and drain the cancelled agile op before Py_FinalizeEx.
        print("atexit-drain-starting", flush=True)
    """)
    assert "atexit-drain-starting" in result.stdout

    result2 = _run_child("""
        import asyncio
        from dynwinrt import RoApartment, shutdown_python_callbacks
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress, _TestSlowCancelResource

        with RoApartment():
            async def run():
                with _TestSlowCancelResource() as ctx:
                    raw, probe = ctx.start_operation(
                        mode="slow_cancel",
                        agile=True,
                        progress_interval_ms=2,
                        cancel_delay_ms=60,
                        post_cancel_progress=3,
                    )
                    op = _DynWinRTAsyncWithProgress(
                        raw, lambda v: v.to_string(), lambda v: v.to_string()
                    )
                    seen = asyncio.Event()
                    op.progress(lambda _: seen.set())
                    task = asyncio.create_task(op)
                    await asyncio.wait_for(seen.wait(), timeout=5)
                    task.cancel()
                    try:
                        await task
                    except asyncio.CancelledError:
                        pass
                assert not ctx.closed_while_active
                assert probe.wait_worker_exit(5000)

            asyncio.run(run())
            shutdown_python_callbacks()
        print("shutdown-gate-clean-ok", flush=True)
    """)
    assert "shutdown-gate-clean-ok" in result2.stdout


@requires_test_hooks
def test_releasing_raw_value_preserves_projected_progress_callbacks():
    """Releasing the raw DynWinRTValue after wrapping in _DynWinRTAsyncWithProgress must not disable op.progress(cb)."""
    with RoApartment():
        async def run():
            # Case A: register op.progress(cb), then release raw DynWinRTValue
            with _TestSlowCancelResource() as ctx1:
                raw1, probe1 = ctx1.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=50,
                    post_cancel_progress=2,
                )
                op1 = _DynWinRTAsyncWithProgress(
                    raw1, lambda v: v.to_string(), lambda v: v.to_string()
                )
                tokens1 = []
                got_token1 = asyncio.Event()

                def on_token1(tok):
                    tokens1.append(tok)
                    got_token1.set()

                op1.progress(on_token1)
                # Releasing the raw wrapper must NOT kill projected progress delivery!
                raw1.release()
                assert raw1.is_released()

                task1 = asyncio.create_task(op1)
                await asyncio.wait_for(got_token1.wait(), timeout=5)
                assert len(tokens1) >= 1
                task1.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await task1
                assert probe1.completed_invocations == 1
            assert not ctx1.closed_while_active
            assert probe1.wait_worker_exit(5000)

            # Case B: release raw DynWinRTValue FIRST, then call op.progress(cb)
            with _TestSlowCancelResource() as ctx2:
                raw2, probe2 = ctx2.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=50,
                    post_cancel_progress=2,
                )
                op2 = _DynWinRTAsyncWithProgress(
                    raw2, lambda v: v.to_string(), lambda v: v.to_string()
                )
                raw2.release()
                tokens2 = []
                got_token2 = asyncio.Event()

                def on_token2(tok):
                    tokens2.append(tok)
                    got_token2.set()

                op2.progress(on_token2)
                task2 = asyncio.create_task(op2)
                await asyncio.wait_for(got_token2.wait(), timeout=5)
                assert len(tokens2) >= 1
                task2.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await task2
                assert probe2.completed_invocations == 1
            assert not ctx2.closed_while_active
            assert probe2.wait_worker_exit(5000)

        asyncio.run(run())


@requires_test_hooks
def test_cancelled_reawait_raises_fresh_cancelled_error_without_pinning_traceback():
    """Re-awaiting a cancelled operation must raise a fresh CancelledError and not pin the original exception/frame."""
    with RoApartment():
        async def run():
            for mode in ("task_cancel", "op_cancel"):
                with _TestSlowCancelResource() as ctx:
                    raw, probe = ctx.start_operation(
                        mode="slow_cancel",
                        agile=True,
                        progress_interval_ms=2,
                        cancel_delay_ms=40,
                        post_cancel_progress=2,
                    )
                    op = _DynWinRTAsyncWithProgress(
                        raw, lambda v: v.to_string(), lambda v: v.to_string()
                    )

                    async def capture_first():
                        if mode == "task_cancel":
                            task = asyncio.create_task(op)
                            await asyncio.sleep(0.01)
                            task.cancel()
                            try:
                                await task
                            except asyncio.CancelledError as exc:
                                return weakref.ref(exc), id(exc)
                        else:
                            seen = asyncio.Event()

                            def on_token(_tok):
                                seen.set()
                                op.cancel()

                            op.progress(on_token)
                            try:
                                await op
                            except asyncio.CancelledError as exc:
                                return weakref.ref(exc), id(exc)
                        raise AssertionError("expected CancelledError")

                    exc_ref, first_id = await capture_first()
                    # Let asyncio's Task wakeup callback drop its reference to the finished Task.
                    await asyncio.sleep(0)
                    gc.collect()
                    assert exc_ref() is None, (
                        f"{mode}: original CancelledError was pinned in result_box"
                    )

                    with pytest.raises(asyncio.CancelledError) as exc_info_1:
                        await op
                    with pytest.raises(asyncio.CancelledError) as exc_info_2:
                        await op
                    assert exc_info_1.value is not exc_info_2.value
                    assert id(exc_info_1.value) != first_id or exc_ref() is None
                    assert probe.completed_invocations == 1
                assert not ctx.closed_while_active
                assert probe.wait_worker_exit(5000)

        asyncio.run(run())


def test_reentrant_callback_gate_close_does_not_self_wait_subprocess():
    """Closing the atexit callback gate reentrantly from a native callback must not stall 5s waiting for itself."""
    result = _run_child("""
        import time
        from dynwinrt import (
            DynWinRTMethodSig, DynWinRTType, DynWinRTValue, DynWinRtDelegate,
            RoApartment, WinGUID,
        )
        from dynwinrt.dynwinrt import _dynwinrt_close_callback_gate

        elapsed_holder = []
        delegate_iid = WinGUID.parse("13fd99ec-a997-4497-aabc-247345013f26")
        obj_type = DynWinRTType.object()
        sig = DynWinRTMethodSig().add_in(obj_type).add_in(obj_type)

        def on_callback(_a, _b):
            t0 = time.monotonic()
            _dynwinrt_close_callback_gate()
            elapsed_holder.append(time.monotonic() - t0)

        with RoApartment():
            delegate = DynWinRtDelegate.create(delegate_iid, [obj_type, obj_type], on_callback)
            value = delegate.to_value().cast(delegate_iid)
            value.invoke_delegate(delegate_iid, sig, [DynWinRTValue.null_value(), DynWinRTValue.null_value()])
            value.release()
            delegate.release()

        assert len(elapsed_holder) == 1
        assert elapsed_holder[0] < 1.5, f"reentrant gate close self-waited: {elapsed_holder[0]:.2f}s"
        print(f"reentrant-gate-close-ok {elapsed_holder[0]:.4f}s", flush=True)
    """)
    assert "reentrant-gate-close-ok" in result.stdout


@requires_test_hooks
def test_failed_and_cancelled_ops_release_com_without_cycle_or_apartment_escape():
    """Failed/cancelled ops must not leak COM via result_box<->driver cycles or outlive RoApartment."""
    result = _run_child("""
        import asyncio
        import gc
        import weakref
        from dynwinrt import RoApartment
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress, _TestSlowCancelResource

        # 1. Failed WinRT OSError + converter exception: no Rust<->Python cycle leak on gc.collect()
        with RoApartment():
            async def check_no_cycle_leak():
                # (a) WinRT OSError
                ctx1 = _TestSlowCancelResource()
                raw1, probe1 = ctx1.start_operation(
                    mode="error",
                    agile=True,
                    progress_interval_ms=2,
                    initial_progress=1,
                    error_hresult=-2147024891,  # E_ACCESSDENIED
                )
                op1 = _DynWinRTAsyncWithProgress(
                    raw1, lambda v: v.to_string(), lambda v: v.to_string()
                )
                raw1.release()
                del raw1
                op1_ref = weakref.ref(op1)
                try:
                    await op1
                except PermissionError as err:
                    assert err.winerror == -2147024891
                else:
                    raise AssertionError("expected PermissionError")
                # Repeated await still replays exact PermissionError + winerror without cycle
                try:
                    await op1
                except PermissionError as err2:
                    assert err2.winerror == -2147024891
                else:
                    raise AssertionError("expected replayed PermissionError")
                del op1
                gc.collect()
                assert probe1.wait_worker_exit(5000)
                gc.collect()
                assert op1_ref() is None, "failed _DynWinRTAsyncWithProgress leaked via cycle"
                assert probe1.com_destroyed, "IAsyncInfo COM object leaked after failed op"
                ctx1.close()

                # (b) Arbitrary converter exception
                ctx2 = _TestSlowCancelResource()
                raw2, probe2 = ctx2.start_operation(
                    mode="complete",
                    agile=True,
                    progress_interval_ms=2,
                    initial_progress=1,
                    result_text="trigger-converter-error",
                )
                calls = 0

                def bad_converter(_v):
                    nonlocal calls
                    calls += 1
                    raise LookupError("converter exploded")

                op2 = _DynWinRTAsyncWithProgress(raw2, bad_converter, lambda v: v.to_string())
                raw2.release()
                del raw2
                op2_ref = weakref.ref(op2)
                for _ in range(2):
                    try:
                        await op2
                    except LookupError as err:
                        assert str(err) == "converter exploded"
                    else:
                        raise AssertionError("expected LookupError")
                assert calls == 1
                del op2
                gc.collect()
                assert probe2.wait_worker_exit(5000)
                gc.collect()
                assert op2_ref() is None, "converter-failed op leaked via cycle"
                assert probe2.com_destroyed, "IAsyncInfo leaked after converter exception"
                ctx2.close()

            asyncio.run(check_no_cycle_leak())

        # 2. Holding caught OSError, CancelledError, or unstarted __await__() across RoApartment exit
        # must still release IAsyncInfo BEFORE RoUninitialize().
        caught_os_error = None
        caught_cancel_error = None
        unstarted_coro = None
        probes = []
        with RoApartment():
            async def run_and_hold():
                global caught_os_error, caught_cancel_error, unstarted_coro

                # Caught OSError from temporary op
                ctx_err = _TestSlowCancelResource()
                raw_err, probe_err = ctx_err.start_operation(
                    mode="error",
                    agile=True,
                    progress_interval_ms=2,
                    initial_progress=1,
                    error_hresult=-2147024891,
                )
                probes.append((ctx_err, probe_err))
                try:
                    await _DynWinRTAsyncWithProgress(
                        raw_err, lambda v: v.to_string(), lambda v: v.to_string()
                    )
                except OSError as exc:
                    caught_os_error = exc
                raw_err.release()

                # Caught CancelledError from task.cancel()
                ctx_can = _TestSlowCancelResource()
                raw_can, probe_can = ctx_can.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=40,
                    post_cancel_progress=2,
                )
                probes.append((ctx_can, probe_can))
                op_can = _DynWinRTAsyncWithProgress(
                    raw_can, lambda v: v.to_string(), lambda v: v.to_string()
                )
                task = asyncio.create_task(op_can)
                await asyncio.sleep(0.01)
                task.cancel()
                try:
                    await task
                except asyncio.CancelledError as exc:
                    caught_cancel_error = exc
                raw_can.release()

                # Unstarted __await__() coroutine on an already-completed op
                ctx_unstarted = _TestSlowCancelResource()
                raw_u, probe_u = ctx_unstarted.start_operation(
                    mode="complete",
                    agile=True,
                    progress_interval_ms=1,
                    initial_progress=1,
                    result_text="done",
                )
                probes.append((ctx_unstarted, probe_u))
                assert probe_u.wait_worker_exit(5000)
                op_u = _DynWinRTAsyncWithProgress(
                    raw_u, lambda v: v.to_string(), lambda v: v.to_string()
                )
                unstarted_coro = op_u.__await__()
                raw_u.release()

            asyncio.run(run_and_hold())

        # Still holding caught_os_error, caught_cancel_error, and unstarted_coro AFTER RoApartment exit!
        assert caught_os_error is not None
        assert caught_cancel_error is not None
        assert unstarted_coro is not None
        for ctx, probe in probes:
            assert probe.wait_worker_exit(5000)
            assert probe.com_destroyed, "IAsyncInfo outlived RoApartment exit!"
            ctx.close()
        unstarted_coro.close()
        print("no-cycle-and-no-apartment-escape-ok", flush=True)
    """)
    assert "no-cycle-and-no-apartment-escape-ok" in result.stdout


@requires_test_hooks
def test_projected_lifetime_scope_is_isolated_from_unrelated_cancelling_task():
    """Task B's projected_lifetime_scope() must close cleanly while Task A cancels an op, whereas Task A's own scope fails closed."""
    with RoApartment():
        async def run():
            ctx_a = _TestSlowCancelResource()
            raw_a, probe_a = ctx_a.start_operation(
                mode="slow_cancel",
                agile=True,
                progress_interval_ms=2,
                cancel_delay_ms=120,
                post_cancel_progress=4,
            )
            op_a = _DynWinRTAsyncWithProgress(
                raw_a, lambda v: v.to_string(), lambda v: v.to_string()
            )
            cancel_started = asyncio.Event()

            async def task_a():
                inner = asyncio.create_task(op_a)
                await asyncio.sleep(0.01)
                inner.cancel()
                await asyncio.sleep(0)
                cancel_started.set()
                with pytest.raises(asyncio.CancelledError):
                    await inner

            async def task_b():
                await cancel_started.wait()
                # Task A's op is mid-cancel in PENDING_CANCELLED_OPS on this same thread/loop.
                # Unrelated Task B's projected_lifetime_scope() must close with zero interference!
                with projected_lifetime_scope() as scope_b:
                    val = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
                    assert not val.is_released()
                assert scope_b.disposed
                assert val.is_released()

            await asyncio.gather(task_a(), task_b())
            assert probe_a.wait_worker_exit(5000)
            ctx_a.close()
            assert not ctx_a.closed_while_active

            # Conversely, a scope that OWNS a winding-down cancelled op must fail closed with a scope-specific message.
            ctx_owned = _TestSlowCancelResource()
            scope_owned = projected_lifetime_scope()
            scope_owned.__enter__()
            raw_o, probe_o = ctx_owned.start_operation(
                mode="ignore_cancel",
                agile=True,
                progress_interval_ms=5,
            )
            raw_o.cancel()
            raw_o.release()
            with pytest.raises(RuntimeError, match="cannot close the projection lifetime scope"):
                scope_owned.close()
            assert not scope_owned.disposed

            # Settling the op allows retrying scope_owned.close() cleanly.
            probe_o.release_hung()
            assert probe_o.wait_worker_exit(5000)
            scope_owned.close()
            assert scope_owned.disposed
            ctx_owned.close()

        asyncio.run(run())


@requires_test_hooks
def test_shutdown_python_callbacks_drains_or_fails_closed_on_cancelled_ops_subprocess():
    """shutdown_python_callbacks() must fail closed on unsettled ops (preserving retry) and drain agile ops."""
    result = _run_child("""
        import asyncio
        from dynwinrt import (
            RO_INIT_SINGLETHREADED, RoApartment, shutdown_python_callbacks,
        )
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress, _TestSlowCancelResource

        # 1. Unsettled non-agile cancelled op fails closed without closing callback gate; retry succeeds after settling.
        with RoApartment(RO_INIT_SINGLETHREADED):
            ctx_na = _TestSlowCancelResource()
            raw_na, probe_na = ctx_na.start_operation(
                mode="ignore_cancel",
                agile=False,
                progress_interval_ms=5,
            )
            raw_na.cancel()
            try:
                shutdown_python_callbacks()
            except RuntimeError as err:
                assert "non-agile" in str(err), err
            else:
                raise AssertionError("shutdown_python_callbacks closed gate while non-agile op unsettled")

            # Gate must still be open because shutdown_python_callbacks failed closed!
            ctx_ag = _TestSlowCancelResource()
            raw_ag, probe_ag = ctx_ag.start_operation(
                mode="slow_cancel",
                agile=True,
                progress_interval_ms=2,
                cancel_delay_ms=60,
                post_cancel_progress=2,
            )
            raw_ag.on_progress(lambda _: None)  # succeeds only if callback gate is still open

            probe_na.release_hung()
            assert probe_na.wait_worker_exit(5000)
            ctx_na.close()

            # 2. Agile slow-canceling op is drained cleanly by shutdown_python_callbacks().
            raw_ag.cancel()
            shutdown_python_callbacks()
            assert probe_ag.completed_invocations == 1
            assert probe_ag.wait_worker_exit(5000)
            ctx_ag.close()
            assert not ctx_ag.closed_while_active

        print("shutdown-python-callbacks-drain-ok", flush=True)
    """)
    assert "shutdown-python-callbacks-drain-ok" in result.stdout


@requires_test_hooks
def test_reentrant_wait_and_wait_terminal_inside_raw_on_progress_fail_closed():
    """Calling raw.wait() or raw.wait_terminal() inside that op's own on_progress callback must raise instead of deadlocking."""
    with RoApartment():
        with _TestSlowCancelResource() as ctx:
            raw, probe = ctx.start_operation(
                mode="slow_cancel",
                agile=True,
                progress_interval_ms=3,
                cancel_delay_ms=30,
                post_cancel_progress=1,
            )
            errors = []
            done = threading.Event()

            def on_progress(_value):
                if done.is_set():
                    return
                for fn in (raw.wait, lambda: raw.wait_terminal(5.0)):
                    try:
                        fn()
                    except RuntimeError as err:
                        errors.append(str(err))
                    else:
                        errors.append("UNEXPECTED_SUCCESS")
                done.set()

            raw.on_progress(on_progress)
            assert done.wait(5), "on_progress never fired"
            raw.cancel()
            assert raw.wait_terminal(5.0) is True
            assert probe.wait_worker_exit(5000)
            assert len(errors) == 2
            assert all("reentrantly" in msg for msg in errors), errors
        assert not ctx.closed_while_active


@requires_test_hooks
def test_double_cancel_records_cancelled_even_if_op_later_completes():
    """After double-cancel escapes, even an op that finishes as Completed in the background must still report CancelledError on re-await."""
    with RoApartment():
        async def run():
            # 1. Hung ignore_cancel op
            ctx1 = _TestSlowCancelResource()
            raw1, probe1 = ctx1.start_operation(
                mode="ignore_cancel",
                agile=True,
                progress_interval_ms=5,
            )
            op1 = _DynWinRTAsyncWithProgress(
                raw1, lambda v: v.to_string(), lambda v: v.to_string()
            )
            task1 = asyncio.create_task(op1)
            await asyncio.sleep(0.015)
            task1.cancel()
            with pytest.raises((asyncio.CancelledError, TimeoutError)):
                await asyncio.wait_for(task1, timeout=0.04)

            probe1.release_hung()
            assert probe1.wait_worker_exit(5000)
            await asyncio.sleep(0.02)

            with pytest.raises(asyncio.CancelledError):
                await op1
            ctx1.close()
            assert not ctx1.closed_while_active

            # 2. race_complete op that transitions to AsyncStatus::Completed (1) after double-cancel
            ctx2 = _TestSlowCancelResource()
            raw2, probe2 = ctx2.start_operation(
                mode="race_complete",
                agile=True,
                progress_interval_ms=5,
                cancel_delay_ms=120,
                post_cancel_progress=2,
                result_text="should-not-be-returned",
            )
            op2 = _DynWinRTAsyncWithProgress(
                raw2, lambda v: v.to_string(), lambda v: v.to_string()
            )
            task2 = asyncio.create_task(op2)
            await asyncio.sleep(0.015)
            task2.cancel()
            with pytest.raises((asyncio.CancelledError, TimeoutError)):
                await asyncio.wait_for(task2, timeout=0.03)

            assert probe2.wait_worker_exit(5000)
            assert probe2.status == 1  # AsyncStatus::Completed
            await asyncio.sleep(0.02)

            with pytest.raises(asyncio.CancelledError):
                await op2
            ctx2.close()
            assert not ctx2.closed_while_active

        asyncio.run(run())


@requires_test_hooks
def test_wait_terminal_huge_timeout_on_pending_op_does_not_panic():
    """wait_terminal(1e12) on a live pending op overflows QPC deadline math and must fall back cleanly."""
    with RoApartment():
        with _TestSlowCancelResource() as ctx:
            raw, probe = ctx.start_operation(
                mode="complete",
                agile=True,
                progress_interval_ms=5,
                initial_progress=2,
                result_text="done",
            )
            assert raw.wait_terminal(1e12) is True
            assert probe.wait_worker_exit(5000)
        assert not ctx.closed_while_active


@requires_test_hooks
def test_os_error_and_builtin_subclass_replay_preserves_type_args_and_no_leaks():
    """Repeated awaits replay exact OSError/subclass types, .args, .winerror, and leak no refs."""
    with RoApartment():
        async def run():
            # (a) WinRT HRESULT OSError (4-tuple args when filename2 is None)
            with _TestSlowCancelResource() as ctx:
                raw, probe = ctx.start_operation(
                    mode="error",
                    agile=True,
                    progress_interval_ms=1,
                    initial_progress=1,
                    error_hresult=-2147024891,  # E_ACCESSDENIED -> PermissionError
                )
                op = _DynWinRTAsyncWithProgress(
                    raw, lambda v: v.to_string(), lambda v: v.to_string()
                )
                raw.release()
                del raw
                op_ref = weakref.ref(op)

                with pytest.raises(PermissionError) as first:
                    await op
                with pytest.raises(PermissionError) as second:
                    await op

                assert type(first.value) is PermissionError
                assert type(second.value) is PermissionError
                assert first.value is not second.value
                assert second.value.winerror == -2147024891
                assert second.value.errno == first.value.errno
                assert second.value.strerror == first.value.strerror
                assert second.value.filename is None
                assert second.value.filename2 is None
                assert len(second.value.args) == 4
                assert second.value.args == first.value.args

                del first, second, op
                assert probe.wait_worker_exit(5000)
                gc.collect()
                assert op_ref() is None
                assert probe.com_destroyed

            # (b)-(e) Single-arg OSError, built-in subclasses, structured subclasses,
            # BlockingIOError(characters_written), and 5-arg OSError with filename=None
            converter_cases = [
                (
                    lambda: OSError("custom message"),
                    OSError,
                    ("custom message",),
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    lambda: TimeoutError("converter timed out"),
                    TimeoutError,
                    ("converter timed out",),
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    lambda: FileNotFoundError("missing.txt"),
                    FileNotFoundError,
                    ("missing.txt",),
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    lambda: PermissionError("denied"),
                    PermissionError,
                    ("denied",),
                    None,
                    None,
                    None,
                    None,
                ),
                (
                    lambda: FileNotFoundError(2, "no file", "a.txt"),
                    FileNotFoundError,
                    (2, "no file"),
                    2,
                    "no file",
                    "a.txt",
                    None,
                ),
                (
                    lambda: FileNotFoundError(999, "weird", "a.txt"),
                    FileNotFoundError,
                    (999, "weird"),
                    999,
                    "weird",
                    "a.txt",
                    None,
                ),
                (
                    lambda: BlockingIOError(11, "would block", 42),
                    BlockingIOError,
                    (11, "would block", 42),
                    11,
                    "would block",
                    None,
                    42,
                ),
                (
                    lambda: OSError(22, "msg", None, None, "f2"),
                    OSError,
                    (22, "msg", None, None, "f2"),
                    22,
                    "msg",
                    None,
                    None,
                ),
            ]
            for (
                make_exc,
                expected_cls,
                expected_args,
                expected_errno,
                expected_strerror,
                expected_filename,
                expected_chars_written,
            ) in converter_cases:
                with _TestSlowCancelResource() as ctx:
                    raw, probe = ctx.start_operation(
                        mode="complete",
                        agile=True,
                        progress_interval_ms=1,
                        initial_progress=1,
                        result_text="ok",
                    )
                    calls = 0

                    def failing_converter(_v, factory=make_exc):
                        nonlocal calls
                        calls += 1
                        raise factory()

                    op = _DynWinRTAsyncWithProgress(
                        raw, failing_converter, lambda v: v.to_string()
                    )
                    raw.release()
                    del raw
                    op_ref = weakref.ref(op)

                    with pytest.raises(expected_cls) as first:
                        await op
                    with pytest.raises(expected_cls) as second:
                        await op

                    assert calls == 1
                    assert type(first.value) is expected_cls
                    assert type(second.value) is expected_cls
                    assert first.value is not second.value
                    assert second.value.args == expected_args
                    assert second.value.errno == expected_errno
                    assert second.value.strerror == expected_strerror
                    assert second.value.filename == expected_filename
                    assert second.value.filename2 is None
                    assert getattr(second.value, "winerror", None) is None
                    assert getattr(second.value, "characters_written", None) == expected_chars_written

                    del first, second, op
                    assert probe.wait_worker_exit(5000)
                    gc.collect()
                    assert op_ref() is None
                    assert probe.com_destroyed

        asyncio.run(run())


@requires_test_hooks
def test_cross_thread_agile_await_and_unstarted_driver_close_cleanly():
    """Agile op created on Thread 1 can have __await__() called and be awaited on Thread 2 inside Thread 2's RoApartment + scope."""
    result = _run_child("""
        import asyncio
        import threading
        from dynwinrt import RoApartment, projected_lifetime_scope
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress, _TestSlowCancelResource

        with RoApartment():
            ctx1 = _TestSlowCancelResource()
            raw1, probe1 = ctx1.start_operation(
                mode="complete",
                agile=True,
                progress_interval_ms=2,
                initial_progress=2,
                result_text="cross-thread-awaited",
            )
            op1 = _DynWinRTAsyncWithProgress(
                raw1, lambda v: v.to_string(), lambda v: v.to_string()
            )
            raw1.release()

            ctx2 = _TestSlowCancelResource()
            raw2, probe2 = ctx2.start_operation(
                mode="complete",
                agile=True,
                progress_interval_ms=1,
                initial_progress=1,
                result_text="cross-thread-unstarted",
            )
            assert probe2.wait_worker_exit(5000)
            op2 = _DynWinRTAsyncWithProgress(
                raw2, lambda v: v.to_string(), lambda v: v.to_string()
            )
            raw2.release()

            worker_errors = []
            worker_result = []

            def worker():
                try:
                    with RoApartment(), projected_lifetime_scope() as scope:
                        async def run_on_worker():
                            # 1. Full await of Thread 1's agile op on Thread 2
                            value = await op1
                            worker_result.append(value)

                            # 2. Unstarted __await__() driver tracked by Thread 2's scope/apartment
                            unstarted = op2.__await__()
                            # Let call_soon settle terminal_future on Thread 2's loop
                            await asyncio.sleep(0)
                            return unstarted

                        unstarted_coro = asyncio.run(run_on_worker())
                    assert scope.disposed
                    unstarted_coro.close()
                except BaseException as exc:
                    worker_errors.append(exc)

            t = threading.Thread(target=worker)
            t.start()
            t.join(timeout=15)
            assert not t.is_alive(), "worker thread timed out"
            assert not worker_errors, f"worker raised: {worker_errors!r}"
            assert worker_result == ["cross-thread-awaited"]

            assert probe1.wait_worker_exit(5000)
            ctx1.close()
            ctx2.close()
            assert not ctx1.closed_while_active
            assert not ctx2.closed_while_active

        print("cross-thread-agile-driver-ok", flush=True)
    """)
    assert "cross-thread-agile-driver-ok" in result.stdout


# ======================================================================
# Regression tests for wait_terminal settlement race, immediate unstarted
# task cancellation, and non-agile apartment affinity enforcement
# ======================================================================


def test_wait_terminal_concurrent_with_await_fileio_read_buffer(tmp_path):
    """Concurrent asyncio.to_thread(op.wait_terminal) must never hang an awaiting Task (real FileIO)."""
    payload = b"dynwinrt-wait-terminal-race-" * 2048
    path = tmp_path / "wait-terminal-fileio.bin"
    path.write_bytes(payload)

    result = _run_child(f"""
        import asyncio
        from dynwinrt import (
            DynWinRTMethodSig, DynWinRTType, DynWinRTValue, RoApartment, WinGUID,
        )
        from dynwinrt.dynwinrt import _DynWinRTAsync

        expected = b"dynwinrt-wait-terminal-race-" * 2048
        file_path = {str(path)!r}

        with RoApartment():
            storage_file_statics_iid = WinGUID.parse("5984c710-daf2-43c8-8bb4-a4d3eacfd03f")
            storage_file_iid = WinGUID.parse("fa3f6186-4214-428c-a64c-14c9ac7315ea")
            file_io_statics_iid = WinGUID.parse("887411eb-7f54-4732-a5f0-5e43e3b8c2f5")
            ibuffer_iid = WinGUID.parse("905a0fe0-bc53-11df-8c49-001e4fc686da")

            storage_file_type = DynWinRTType.runtime_class(
                "Windows.Storage.StorageFile", DynWinRTType.interface(storage_file_iid)
            )
            ibuffer_type = DynWinRTType.interface(ibuffer_iid)

            storage_statics = DynWinRTType.register_interface(
                "Tests.IStorageFileStaticsWaitTerminalRace", storage_file_statics_iid
            ).add_method(
                "GetFileFromPathAsync",
                DynWinRTMethodSig()
                .add_in(DynWinRTType.hstring())
                .add_out(DynWinRTType.i_async_operation(storage_file_type)),
            )
            file_io_statics = DynWinRTType.register_interface(
                "Tests.IFileIOStaticsWaitTerminalRace", file_io_statics_iid
            )
            for placeholder in (
                "ReadTextAsync",
                "ReadTextWithEncodingAsync",
                "WriteTextAsync",
                "WriteTextWithEncodingAsync",
                "AppendTextAsync",
                "AppendTextWithEncodingAsync",
                "ReadLinesAsync",
                "ReadLinesWithEncodingAsync",
                "WriteLinesAsync",
                "WriteLinesWithEncodingAsync",
                "AppendLinesAsync",
                "AppendLinesWithEncodingAsync",
            ):
                file_io_statics = file_io_statics.add_method(placeholder, DynWinRTMethodSig())
            file_io_statics = file_io_statics.add_method(
                "ReadBufferAsync",
                DynWinRTMethodSig()
                .add_in(DynWinRTType.interface(storage_file_iid))
                .add_out(DynWinRTType.i_async_operation(ibuffer_type)),
            )

            storage_factory = DynWinRTValue.activation_factory(
                "Windows.Storage.StorageFile"
            ).cast(storage_file_statics_iid)
            file_io_factory = DynWinRTValue.activation_factory(
                "Windows.Storage.FileIO"
            ).cast(file_io_statics_iid)

            async def run():
                file_raw = storage_statics.method(6).invoke(
                    storage_factory, [DynWinRTValue.from_hstring(file_path)]
                )
                storage_file = await _DynWinRTAsync(file_raw, lambda v: v)
                file_raw.release()

                for _ in range(25):
                    read_raw = file_io_statics.method(18).invoke(
                        file_io_factory, [storage_file]
                    )
                    op = _DynWinRTAsync(read_raw, lambda v: v)
                    task = asyncio.create_task(op)
                    await asyncio.sleep(0)
                    assert await asyncio.to_thread(op.wait_terminal, 5.0) is True
                    buf = await asyncio.wait_for(task, timeout=5.0)
                    assert buf.to_bytes() == expected
                    buf.release()
                    op.release()
                    read_raw.release()

                storage_file.release()

            asyncio.run(run())
            file_io_factory.release()
            storage_factory.release()
        print("fileio-wait-terminal-ok", flush=True)
    """)
    assert "fileio-wait-terminal-ok" in result.stdout


def test_immediate_cancel_unstarted_httpclient_task_drains_before_return_subprocess():
    """Cancelling an unstarted HttpClient task (without awaiting a tick) must drain to terminal before returning."""
    result = _run_child("""
        import asyncio
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        import threading
        import time
        from dynwinrt import (
            DynWinRTMethodSig, DynWinRTType, DynWinRTValue, RoApartment, WinGUID,
        )
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress

        chunk = b"immediate-cancel-chunk-" * 1024
        stop_server_stream = threading.Event()

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                total = len(chunk) * 64
                self.send_response(200)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Length", str(total))
                self.end_headers()
                for _ in range(64):
                    if stop_server_stream.is_set():
                        break
                    try:
                        self.wfile.write(chunk)
                        self.wfile.flush()
                    except OSError:
                        break
                    time.sleep(0.015)

            def log_message(self, format, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        host, port = server.server_address
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with RoApartment():
                uri_factory_iid = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
                client_iid = WinGUID.parse("7fda1151-3574-4880-a8ba-e6b1e0061f3d")
                ref_u64 = DynWinRTType.parameterized(
                    WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
                    [DynWinRTType.u64_type()],
                )
                stage = DynWinRTType.enum_type("Windows.Web.Http.HttpProgressStage")
                progress_struct = DynWinRTType.struct_type(
                    "Windows.Web.Http.HttpProgress",
                    [
                        stage,
                        DynWinRTType.u64_type(),
                        ref_u64,
                        DynWinRTType.u64_type(),
                        ref_u64,
                        DynWinRTType.u32_type(),
                    ],
                )
                uri_factory_t = DynWinRTType.register_interface(
                    "Tests.IUriFactoryImmediateHttpCancel", uri_factory_iid
                ).add_method(
                    "CreateUri",
                    DynWinRTMethodSig()
                    .add_in(DynWinRTType.hstring())
                    .add_out(DynWinRTType.object()),
                )
                client_t = DynWinRTType.register_interface(
                    "Tests.IHttpClientImmediateCancel", client_iid
                )
                for name in (
                    "DeleteAsync",
                    "GetAsync",
                    "GetWithOptionAsync",
                    "GetBufferAsync",
                    "GetInputStreamAsync",
                ):
                    client_t = client_t.add_method(name, DynWinRTMethodSig())
                client_t = client_t.add_method(
                    "GetStringAsync",
                    DynWinRTMethodSig()
                    .add_in(DynWinRTType.object())
                    .add_out(
                        DynWinRTType.i_async_operation_with_progress(
                            DynWinRTType.hstring(), progress_struct
                        )
                    ),
                )
                uri_factory = DynWinRTValue.activation_factory(
                    "Windows.Foundation.Uri"
                ).cast(uri_factory_iid)
                uri = uri_factory_t.method(6).invoke(
                    uri_factory,
                    [DynWinRTValue.from_hstring(f"http://{host}:{port}/stream")],
                )
                client = DynWinRTValue.activation_factory(
                    "Windows.Web.Http.HttpClient"
                ).activate()
                client_view = client.cast(client_iid)

                async def run():
                    raw = client_t.method(11).invoke(client_view, [uri])
                    op = _DynWinRTAsyncWithProgress(
                        raw,
                        lambda v: v.to_string(),
                        lambda v: v.as_struct().get_u64(3),
                    )
                    task = asyncio.create_task(op)
                    task.cancel("immediate-http-cancel")
                    try:
                        await asyncio.wait_for(task, timeout=10.0)
                    except asyncio.CancelledError as exc:
                        assert exc.args == ("immediate-http-cancel",), exc.args
                    else:
                        raise AssertionError("expected CancelledError")
                    assert raw.wait_terminal(0.0) is True
                    op.release()
                    raw.release()

                asyncio.run(run())
        finally:
            stop_server_stream.set()
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)
        print("http-immediate-cancel-ok", flush=True)
    """)
    assert "http-immediate-cancel-ok" in result.stdout


@requires_test_hooks
@pytest.mark.parametrize("unstarted", [False, True])
def test_cross_loop_await_does_not_cancel_first_waiter(unstarted):
    with (
        RoApartment(),
        _TestSlowCancelResource() as ctx,
        asyncio.Runner() as owner,
        asyncio.Runner() as other,
    ):
        raw, probe = ctx.start_operation(mode="ignore_cancel", agile=True, result_text="owner result")
        op = _DynWinRTAsyncWithProgress(raw, lambda v: v.to_string(), lambda v: v.to_string())

        async def wait():
            return await op

        async def start():
            task = asyncio.create_task(wait())
            await asyncio.sleep(0)
            return task, op.__await__() if unstarted else None

        @types.coroutine
        def resume(iterator):
            return (yield from iterator)

        async def wrong_loop():
            with pytest.raises(RuntimeError, match="attached to a different loop"):
                if unstarted:
                    await resume(iterator)
                else:
                    await op
            if not unstarted:
                with pytest.raises(RuntimeError, match="attached to a different loop"):
                    op.__await__()

        task, iterator = owner.run(start())
        try:
            assert probe.status == 0 and not task.done()
            other.run(wrong_loop())
            assert probe.cancel_count == 0
        finally:
            probe.release_hung()
            result = owner.run(asyncio.wait_for(task, timeout=5))
        assert result == "owner result"
        assert other.run(wait()) == result
        assert probe.cancel_count == 0
        op.release()
        raw.release()


@requires_test_hooks
def test_wait_terminal_concurrent_with_await_slow_cancel_resource():
    """Concurrent wait_terminal() must settle awaiting tasks for both normal completion and cancellation."""
    with RoApartment():
        async def run():
            # 1. Normal completion with progress (gated so attach() deterministically
            #    runs while Started even under PYTHONASYNCIODEBUG=1)
            for idx in range(15):
                with _TestSlowCancelResource() as ctx:
                    raw, probe = ctx.start_operation(
                        mode="ignore_cancel",
                        agile=True,
                        progress_interval_ms=2,
                        result_text=f"wt-ok-{idx}",
                    )
                    op = _DynWinRTAsyncWithProgress(
                        raw, lambda v: v.to_string(), lambda v: v.to_string()
                    )
                    seen = []
                    op.progress(seen.append)
                    task = asyncio.create_task(op)
                    await asyncio.sleep(0)
                    assert probe.status == 0  # AsyncStatus.Started
                    waiter = asyncio.create_task(asyncio.to_thread(op.wait_terminal, 5.0))
                    probe.release_hung()
                    assert await waiter is True
                    result = await asyncio.wait_for(task, timeout=5.0)
                    assert result == f"wt-ok-{idx}"
                    assert probe.completed_invocations == 1
                    assert ctx.active_ops == 0
                    op.release()
                    raw.release()
                assert not ctx.closed_while_active
                assert probe.wait_worker_exit(5000)

            # 1b. Pre-completed operation: attach() observes already-terminal status
            #     without installing a completion callback.
            with _TestSlowCancelResource() as ctx_pre:
                raw_pre, probe_pre = ctx_pre.start_operation(
                    mode="complete",
                    agile=True,
                    progress_interval_ms=1,
                    initial_progress=1,
                    result_text="wt-precompleted",
                )
                assert probe_pre.wait_worker_exit(5000)
                op_pre = _DynWinRTAsyncWithProgress(
                    raw_pre, lambda v: v.to_string(), lambda v: v.to_string()
                )
                task_pre = asyncio.create_task(op_pre)
                assert await asyncio.to_thread(op_pre.wait_terminal, 5.0) is True
                assert await asyncio.wait_for(task_pre, timeout=5.0) == "wt-precompleted"
                assert probe_pre.completed_invocations == 0
                assert ctx_pre.active_ops == 0
                op_pre.release()
                raw_pre.release()
            assert not ctx_pre.closed_while_active

            # 2. Slow cancellation with concurrent wait_terminal()
            for _ in range(10):
                with _TestSlowCancelResource() as ctx:
                    raw, probe = ctx.start_operation(
                        mode="slow_cancel",
                        agile=True,
                        progress_interval_ms=2,
                        cancel_delay_ms=30,
                        post_cancel_progress=3,
                    )
                    op = _DynWinRTAsyncWithProgress(
                        raw, lambda v: v.to_string(), lambda v: v.to_string()
                    )
                    op.progress(lambda _: None)
                    task = asyncio.create_task(op)
                    await asyncio.sleep(0)
                    task.cancel()
                    assert await asyncio.to_thread(op.wait_terminal, 5.0) is True
                    with pytest.raises(asyncio.CancelledError):
                        await asyncio.wait_for(task, timeout=5.0)
                    assert probe.completed_invocations == 1
                    assert ctx.active_ops == 0
                    op.release()
                    raw.release()
                assert not ctx.closed_while_active
                assert probe.wait_worker_exit(5000)

        asyncio.run(run())


@requires_test_hooks
def test_immediate_cancel_unstarted_task_drains_slow_cancel_race_complete_and_double_cancel():
    """task = asyncio.create_task(op); task.cancel(); await task (no sleep(0)) must drain native unwind."""
    class CustomCancelledError(asyncio.CancelledError):
        pass

    with RoApartment():
        async def run():
            # 1. slow_cancel with progress registered before create_task + custom cancel reason + no exc pinning
            with _TestSlowCancelResource() as ctx1:
                raw1, probe1 = ctx1.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=80,
                    post_cancel_progress=4,
                )
                op1 = _DynWinRTAsyncWithProgress(
                    raw1, lambda v: v.to_string(), lambda v: v.to_string()
                )
                cancelled_flag = False

                def on_token(tok):
                    assert not cancelled_flag, f"late progress after immediate cancel: {tok}"

                op1.progress(on_token)

                async def run_immediate_cancel():
                    nonlocal cancelled_flag
                    task = asyncio.create_task(op1)
                    cancelled_flag = True
                    task.cancel("immediate-reason")
                    try:
                        await task
                    except asyncio.CancelledError as exc:
                        assert exc.args == ("immediate-reason",)
                        return weakref.ref(exc)
                    raise AssertionError("expected CancelledError")

                exc_ref = await run_immediate_cancel()
                assert probe1.cancel_count >= 1
                assert probe1.completed_invocations == 1
                assert probe1.post_cancel_progress_invocations >= 1
                assert ctx1.active_ops == 0
            assert not ctx1.closed_while_active
            assert ctx1.use_after_close_count == 0
            assert probe1.wait_worker_exit(5000)

            await asyncio.sleep(0)
            gc.collect()
            assert exc_ref() is None, "immediate-cancel CancelledError was pinned"
            with pytest.raises(asyncio.CancelledError):
                await op1

            # 2. race_complete: op finishes Completed during immediate cancel drain -> still raises CancelledError
            with _TestSlowCancelResource() as ctx2:
                raw2, probe2 = ctx2.start_operation(
                    mode="race_complete",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=50,
                    post_cancel_progress=2,
                    result_text="raced-immediate",
                )
                op2 = _DynWinRTAsyncWithProgress(
                    raw2, lambda v: v.to_string(), lambda v: v.to_string()
                )
                task2 = asyncio.create_task(op2)
                task2.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await task2
                assert probe2.completed_invocations == 1
                assert probe2.status == 1  # AsyncStatus.Completed
                assert ctx2.active_ops == 0
                with pytest.raises(asyncio.CancelledError):
                    await op2
            assert not ctx2.closed_while_active
            assert ctx2.use_after_close_count == 0
            assert probe2.wait_worker_exit(5000)

            # 3. ignore_cancel: second cancel remains an escape hatch
            ctx3 = _TestSlowCancelResource()
            raw3, probe3 = ctx3.start_operation(
                mode="ignore_cancel",
                agile=True,
                progress_interval_ms=5,
            )
            op3 = _DynWinRTAsyncWithProgress(
                raw3, lambda v: v.to_string(), lambda v: v.to_string()
            )
            task3 = asyncio.create_task(op3)
            task3.cancel()
            t0 = time.monotonic()
            with pytest.raises((asyncio.CancelledError, TimeoutError)):
                await asyncio.wait_for(task3, timeout=0.04)
            elapsed = time.monotonic() - t0
            assert elapsed < 1.0, f"double cancel escape hatch hung ({elapsed}s)"
            assert probe3.cancel_count >= 1
            assert probe3.completed_invocations == 0
            probe3.release_hung()
            assert await asyncio.to_thread(op3.wait_terminal, 5.0) is True
            assert probe3.wait_worker_exit(5000)
            with pytest.raises(asyncio.CancelledError):
                await op3
            ctx3.close()
            assert not ctx3.closed_while_active

            # 4. op.release() before await task (before start) and while draining (after 1 tick)
            with _TestSlowCancelResource() as ctx4a:
                raw4a, probe4a = ctx4a.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=40,
                    post_cancel_progress=2,
                )
                op4a = _DynWinRTAsync(raw4a, lambda v: v.to_string())
                task4a = asyncio.create_task(op4a)
                task4a.cancel()
                op4a.release()
                with pytest.raises(asyncio.CancelledError):
                    await task4a
                assert await asyncio.to_thread(raw4a.wait_terminal, 5.0) is True
                raw4a.release()
            assert not ctx4a.closed_while_active
            assert probe4a.wait_worker_exit(5000)

            with _TestSlowCancelResource() as ctx4b:
                raw4b, probe4b = ctx4b.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=50,
                    post_cancel_progress=2,
                )
                op4b = _DynWinRTAsync(raw4b, lambda v: v.to_string())
                task4b = asyncio.create_task(op4b)
                task4b.cancel()
                await asyncio.sleep(0)
                op4b.release()
                with pytest.raises(asyncio.CancelledError):
                    await task4b
                assert probe4b.completed_invocations == 1
                assert ctx4b.active_ops == 0
                raw4b.release()
            assert not ctx4b.closed_while_active
            assert probe4b.wait_worker_exit(5000)

            # 5. Subclass & legacy 2-arg throw(CancelledError, msg) inside running event loop
            with _TestSlowCancelResource() as ctx5:
                raw5, probe5 = ctx5.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=40,
                    post_cancel_progress=2,
                )
                op5 = _DynWinRTAsync(raw5, lambda v: v.to_string())
                yielded = op5.throw(CustomCancelledError("sub-cancel"))
                assert isinstance(yielded, asyncio.Future)
                assert getattr(yielded, "_asyncio_future_blocking", False) is True
                done5 = asyncio.Event()
                yielded.add_done_callback(lambda _: done5.set())
                await asyncio.wait_for(done5.wait(), timeout=5.0)
                with pytest.raises(CustomCancelledError) as sub_exc:
                    op5.send(None)
                assert sub_exc.value.args == ("sub-cancel",)
                assert probe5.completed_invocations == 1
                assert ctx5.active_ops == 0
                raw5.release()
            assert not ctx5.closed_while_active
            assert probe5.wait_worker_exit(5000)

            with _TestSlowCancelResource() as ctx6:
                raw6, probe6 = ctx6.start_operation(
                    mode="slow_cancel",
                    agile=True,
                    progress_interval_ms=2,
                    cancel_delay_ms=40,
                    post_cancel_progress=2,
                )
                op6 = _DynWinRTAsync(raw6, lambda v: v.to_string())
                yielded = op6.throw(asyncio.CancelledError, "legacy-cancel")
                assert isinstance(yielded, asyncio.Future)
                assert getattr(yielded, "_asyncio_future_blocking", False) is True
                done6 = asyncio.Event()
                yielded.add_done_callback(lambda _: done6.set())
                await asyncio.wait_for(done6.wait(), timeout=5.0)
                with pytest.raises(asyncio.CancelledError) as leg_exc:
                    op6.send(None)
                assert leg_exc.value.args == ("legacy-cancel",)
                assert probe6.completed_invocations == 1
                assert ctx6.active_ops == 0
                raw6.release()
            assert not ctx6.closed_while_active
            assert probe6.wait_worker_exit(5000)

        asyncio.run(run())

        # 6. throw(CancelledError) outside any running event loop remains synchronous and closes coroutine
        with _TestSlowCancelResource() as ctx_sync:
            raw_s, probe_s = ctx_sync.start_operation(
                mode="slow_cancel",
                agile=True,
                progress_interval_ms=2,
                cancel_delay_ms=30,
                post_cancel_progress=1,
            )
            op_s = _DynWinRTAsync(raw_s, lambda v: v.to_string())
            with pytest.raises(asyncio.CancelledError, match="sync-no-loop"):
                op_s.throw(asyncio.CancelledError("sync-no-loop"))
            with pytest.raises(RuntimeError, match="closed WinRT async coroutine"):
                op_s.__await__()
            assert op_s.wait_terminal(5.0) is True
            op_s.release()
            raw_s.release()
        assert not ctx_sync.closed_while_active
        assert probe_s.wait_worker_exit(5000)


@requires_test_hooks
def test_non_agile_async_wrappers_enforce_apartment_affinity_across_all_entrypoints_subprocess():
    """All entrypoints on non-agile _DynWinRTAsync/_DynWinRTAsyncWithProgress must fail closed off-thread without mutating state."""
    result = _run_child("""
        import asyncio
        import threading
        from dynwinrt import RO_INIT_SINGLETHREADED, RoApartment
        from dynwinrt.dynwinrt import (
            _DynWinRTAsync,
            _DynWinRTAsyncWithProgress,
            _TestSlowCancelResource,
        )

        def probe_all_entrypoints_from_mta(op, *, with_progress: bool):
            errors = []

            def worker():
                with RoApartment():
                    checks = [
                        ("id", lambda: op.id),
                        ("status", lambda: op.status),
                        ("error_code", lambda: op.error_code),
                        ("cancel", lambda: op.cancel()),
                        ("wait", lambda: op.wait()),
                        ("wait_terminal", lambda: op.wait_terminal(0.1)),
                        ("__await__", lambda: op.__await__()),
                        ("send", lambda: op.send(None)),
                        ("throw_value_error", lambda: op.throw(ValueError("x"))),
                        ("throw_cancelled", lambda: op.throw(asyncio.CancelledError("x"))),
                        ("close", lambda: op.close()),
                    ]
                    if with_progress:
                        checks.append(("progress_no_loop", lambda: op.progress(lambda _: None)))

                    for name, fn in checks:
                        try:
                            fn()
                        except RuntimeError as err:
                            if "owning COM apartment" not in str(err):
                                errors.append(f"{name}: wrong RuntimeError: {err}")
                        except BaseException as err:
                            errors.append(f"{name}: unexpected {type(err).__name__}: {err}")
                        else:
                            errors.append(f"{name}: unexpectedly succeeded on foreign thread")

                    async def foreign_async_probes():
                        try:
                            await op
                        except RuntimeError as err:
                            if "owning COM apartment" not in str(err):
                                errors.append(f"await: wrong RuntimeError: {err}")
                        except BaseException as err:
                            errors.append(f"await: unexpected {type(err).__name__}: {err}")
                        else:
                            errors.append("await: unexpectedly succeeded on foreign thread")

                        if with_progress:
                            try:
                                op.progress(lambda _: None)
                            except RuntimeError as err:
                                if "owning COM apartment" not in str(err):
                                    errors.append(f"progress_in_loop: wrong RuntimeError: {err}")
                            except BaseException as err:
                                errors.append(
                                    f"progress_in_loop: unexpected {type(err).__name__}: {err}"
                                )
                            else:
                                errors.append(
                                    "progress_in_loop: unexpectedly succeeded on foreign thread"
                                )

                    asyncio.run(foreign_async_probes())

            t = threading.Thread(target=worker)
            t.start()
            t.join(timeout=15)
            assert not t.is_alive(), "MTA probe thread timed out"
            assert not errors, "foreign-thread affinity violations:\\n" + "\\n".join(errors)

        with RoApartment(RO_INIT_SINGLETHREADED):
            # 1. Non-agile _DynWinRTAsync: reject all foreign probes with zero native side effects,
            #    then complete normally via create_task() on the owning STA thread.
            with _TestSlowCancelResource() as ctx1:
                raw1, probe1 = ctx1.start_operation(
                    mode="ignore_cancel",
                    agile=False,
                    progress_interval_ms=3,
                    result_text="sta-async-ok",
                )
                op1 = _DynWinRTAsync(raw1, lambda v: v.to_string())
                probe_all_entrypoints_from_mta(op1, with_progress=False)
                assert probe1.cancel_count == 0
                assert probe1.status == 0  # AsyncStatus.Started

                async def finish_op1():
                    task = asyncio.create_task(op1)
                    await asyncio.sleep(0)
                    assert probe1.status == 0  # attached while Started
                    probe1.release_hung()
                    return await task

                assert asyncio.run(finish_op1()) == "sta-async-ok"
                assert probe1.completed_invocations == 1
                assert probe1.cancel_count == 0
                op1.release()
                raw1.release()
            assert not ctx1.closed_while_active
            assert probe1.wait_worker_exit(5000)

            # 2. Non-agile _DynWinRTAsyncWithProgress: reject all foreign probes (including progress()),
            #    then register progress() and complete normally on the owning STA thread.
            with _TestSlowCancelResource() as ctx2:
                raw2, probe2 = ctx2.start_operation(
                    mode="ignore_cancel",
                    agile=False,
                    progress_interval_ms=5,
                    result_text="sta-progress-ok",
                )
                op2 = _DynWinRTAsyncWithProgress(
                    raw2, lambda v: v.to_string(), lambda v: v.to_string()
                )
                probe_all_entrypoints_from_mta(op2, with_progress=True)
                assert probe2.cancel_count == 0
                assert probe2.status == 0  # AsyncStatus.Started

                async def finish_op2():
                    seen = []
                    op2.progress(seen.append)
                    task = asyncio.create_task(op2)
                    await asyncio.sleep(0)
                    assert probe2.status == 0  # attached while Started
                    probe2.release_hung()
                    return await task

                assert asyncio.run(finish_op2()) == "sta-progress-ok"
                assert probe2.completed_invocations == 1
                assert probe2.cancel_count == 0
                op2.release()
                raw2.release()
            assert not ctx2.closed_while_active
            assert probe2.wait_worker_exit(5000)

            # 3. Non-agile slow_cancel: after rejected foreign probes, immediate cancel drains on STA.
            with _TestSlowCancelResource() as ctx3:
                raw3, probe3 = ctx3.start_operation(
                    mode="slow_cancel",
                    agile=False,
                    progress_interval_ms=2,
                    cancel_delay_ms=50,
                    post_cancel_progress=2,
                )
                op3 = _DynWinRTAsyncWithProgress(
                    raw3, lambda v: v.to_string(), lambda v: v.to_string()
                )
                probe_all_entrypoints_from_mta(op3, with_progress=True)
                assert probe3.cancel_count == 0

                async def cancel_op3():
                    task = asyncio.create_task(op3)
                    task.cancel("sta-cancel")
                    try:
                        await task
                    except asyncio.CancelledError as exc:
                        assert exc.args == ("sta-cancel",)
                    else:
                        raise AssertionError("expected CancelledError")

                asyncio.run(cancel_op3())
                assert probe3.cancel_count >= 1
                assert probe3.completed_invocations == 1
                op3.release()
                raw3.release()
            assert not ctx3.closed_while_active
            assert probe3.wait_worker_exit(5000)

            # 4. Agile op remains accessible across threads (wait_terminal, id, status).
            with _TestSlowCancelResource() as ctx4:
                raw4, probe4 = ctx4.start_operation(
                    mode="complete",
                    agile=True,
                    progress_interval_ms=2,
                    initial_progress=2,
                    result_text="agile-cross-ok",
                )
                op4 = _DynWinRTAsync(raw4, lambda v: v.to_string())

                async def check_agile():
                    task = asyncio.create_task(op4)
                    await asyncio.sleep(0)
                    cross_id = await asyncio.to_thread(lambda: op4.id)
                    assert cross_id >= 0
                    assert await asyncio.to_thread(op4.wait_terminal, 5.0) is True
                    return await asyncio.wait_for(task, timeout=5.0)

                assert asyncio.run(check_agile()) == "agile-cross-ok"
                op4.release()
                raw4.release()
            assert not ctx4.closed_while_active
            assert probe4.wait_worker_exit(5000)

        print("non-agile-affinity-all-entrypoints-ok", flush=True)
    """)
    assert "non-agile-affinity-all-entrypoints-ok" in result.stdout


@requires_test_hooks
def test_async_info_properties_match_winrt_semantics_and_thread_affinity():
    """id, status, and error_code mirror IAsyncInfo across Started, Completed, Canceled, Error, release, and non-agile threads."""
    result = _run_child("""
        import asyncio
        import threading
        from enum import IntEnum
        import dynwinrt
        from dynwinrt import AsyncStatus, RoApartment
        from dynwinrt.dynwinrt import (
            _DynWinRTAsync,
            _DynWinRTAsyncWithProgress,
            _TestSlowCancelResource,
        )

        assert "AsyncStatus" in dynwinrt.__all__
        assert issubclass(AsyncStatus, IntEnum)
        assert (
            AsyncStatus.Started,
            AsyncStatus.Completed,
            AsyncStatus.Canceled,
            AsyncStatus.Error,
        ) == (0, 1, 2, 3)

        with RoApartment():
            ctx = _TestSlowCancelResource()

            # 1. Completed operation on _DynWinRTAsyncWithProgress
            raw_ok, probe_ok = ctx.start_operation(
                mode="complete",
                agile=True,
                progress_interval_ms=2,
                initial_progress=1,
                result_text="done",
            )
            op_ok = _DynWinRTAsyncWithProgress(
                raw_ok, lambda v: v.to_string(), lambda v: v.to_string()
            )
            raw_ok.release()
            assert isinstance(op_ok.id, int) and op_ok.id >= 0
            assert op_ok.status in (AsyncStatus.Started, AsyncStatus.Completed)
            assert op_ok.error_code == 0
            assert asyncio.run(asyncio.wait_for(op_ok, timeout=5.0)) == "done"
            assert op_ok.status is AsyncStatus.Completed
            assert op_ok.status == 1
            assert op_ok.error_code == 0
            op_ok.release()
            try:
                _ = op_ok.status
            except RuntimeError as exc:
                assert "released" in str(exc)
            else:
                raise AssertionError("expected RuntimeError after release()")

            # 2. Failed operation with explicit HRESULT on _DynWinRTAsync
            expected_hr = -2147024891  # E_ACCESSDENIED (0x80070005)
            raw_err, probe_err = ctx.start_operation(
                mode="error",
                agile=True,
                progress_interval_ms=1,
                initial_progress=1,
                error_hresult=expected_hr,
            )
            op_err = _DynWinRTAsync(raw_err, lambda v: v.to_string())
            raw_err.release()
            assert probe_err.wait_worker_exit(5000)
            assert op_err.wait_terminal(5.0)
            assert isinstance(op_err.id, int) and op_err.id >= 0
            assert op_err.status is AsyncStatus.Error
            assert op_err.error_code == expected_hr

            # 3. Canceled operation
            raw_can, probe_can = ctx.start_operation(
                mode="slow_cancel",
                agile=True,
                progress_interval_ms=2,
                initial_progress=1,
                cancel_delay_ms=15,
            )
            op_can = _DynWinRTAsyncWithProgress(
                raw_can, lambda v: v.to_string(), lambda v: v.to_string()
            )
            raw_can.release()
            assert op_can.status is AsyncStatus.Started
            assert op_can.error_code == 0
            op_can.cancel()
            assert op_can.wait_terminal(5.0)
            assert op_can.status is AsyncStatus.Canceled
            assert op_can.error_code == 0

            # 4. Agile op can be read from a worker thread; non-agile op rejects wrong thread
            foreign_agile = []
            def read_agile():
                foreign_agile.append((op_err.id, op_err.status, op_err.error_code))
            t1 = threading.Thread(target=read_agile)
            t1.start()
            t1.join(timeout=5)
            assert foreign_agile == [(op_err.id, AsyncStatus.Error, expected_hr)]

            raw_sta, probe_sta = ctx.start_operation(
                mode="complete",
                agile=False,
                progress_interval_ms=1,
                initial_progress=1,
                result_text="sta",
            )
            op_sta = _DynWinRTAsync(raw_sta, lambda v: v.to_string())
            raw_sta.release()
            assert op_sta.wait() == "sta"
            assert op_sta.status is AsyncStatus.Completed
            foreign_errors = []
            def read_non_agile():
                try:
                    _ = op_sta.status
                except RuntimeError as exc:
                    foreign_errors.append(str(exc))
            t2 = threading.Thread(target=read_non_agile)
            t2.start()
            t2.join(timeout=5)
            assert foreign_errors and "owning COM apartment thread" in foreign_errors[0]

            assert probe_ok.wait_worker_exit(5000)
            assert probe_can.wait_worker_exit(5000)
            assert probe_sta.wait_worker_exit(5000)
            op_err.release()
            op_can.release()
            op_sta.release()
            ctx.close()

        print("async-info-ok", flush=True)
    """)
    assert "async-info-ok" in result.stdout



@requires_test_hooks
def test_implicit_mta_and_external_sta_cancelled_ops_do_not_block_same_thread_ro_apartment_sta():
    """Unsettled cancelled ops from implicit MTA or an earlier external STA must not block closing a same-thread RoApartment(STA), while ops owned by that STA still do."""
    result = _run_child("""
        import asyncio
        import ctypes
        from dynwinrt import (
            RO_INIT_SINGLETHREADED,
            DynWinRTValue,
            RoApartment,
        )
        from dynwinrt.dynwinrt import _TestSlowCancelResource

        # 1. Start and cancel unsettled non-agile and agile ops under implicit MTA (T, Mta, 0).
        factory = DynWinRTValue.activation_factory("Windows.Foundation.Uri")
        factory.release()

        ctx_mta_na = _TestSlowCancelResource()
        raw_mta_na, probe_mta_na = ctx_mta_na.start_operation(
            mode="ignore_cancel",
            agile=False,
            progress_interval_ms=5,
        )
        raw_mta_na.cancel()
        raw_mta_na.release()

        ctx_mta_ag = _TestSlowCancelResource()
        raw_mta_ag, probe_mta_ag = ctx_mta_ag.start_operation(
            mode="ignore_cancel",
            agile=True,
            progress_interval_ms=5,
        )
        raw_mta_ag.cancel()
        raw_mta_ag.release()

        # 2. Also create and cancel an unsettled op in an external STA (T, Sta, 0),
        # then return to implicit MTA.
        ole32 = ctypes.WinDLL("ole32")
        ole32.CoInitializeEx.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
        ole32.CoInitializeEx.restype = ctypes.c_long
        ole32.CoUninitialize.argtypes = []
        ole32.CoUninitialize.restype = None
        assert ole32.CoInitializeEx(None, 2) >= 0  # COINIT_APARTMENTTHREADED
        ctx_ext_sta = _TestSlowCancelResource()
        raw_ext_sta, probe_ext_sta = ctx_ext_sta.start_operation(
            mode="ignore_cancel",
            agile=False,
            progress_interval_ms=5,
        )
        raw_ext_sta.cancel()
        raw_ext_sta.release()
        ole32.CoUninitialize()

        # 3. Closing a same-thread RoApartment(STA) inside a running asyncio loop must
        # NOT be blocked by the implicit-MTA or external-STA cancelled ops.
        async def inside_loop():
            with RoApartment(RO_INIT_SINGLETHREADED):
                pass

            # 4. Conversely, an unsettled agile cancelled op owned by the RoApartment(STA)
            # itself MUST fail closed while the event loop is running, and succeed after settling.
            sta_loop = RoApartment(RO_INIT_SINGLETHREADED)
            sta_loop.__enter__()
            ctx_sta_ag = _TestSlowCancelResource()
            raw_sta_ag, probe_sta_ag = ctx_sta_ag.start_operation(
                mode="ignore_cancel",
                agile=True,
                progress_interval_ms=5,
            )
            raw_sta_ag.cancel()
            raw_sta_ag.release()
            try:
                sta_loop.close()
            except RuntimeError as err:
                assert "running asyncio event loop" in str(err), err
            else:
                raise AssertionError("RoApartment(STA) closed while its own agile op was unsettled on a running loop")

            probe_sta_ag.release_hung()
            assert probe_sta_ag.wait_worker_exit(5000)
            ctx_sta_ag.close()
            assert not ctx_sta_ag.closed_while_active
            sta_loop.close()

        asyncio.run(inside_loop())

        # 5. Outside the event loop, a non-agile cancelled op owned by RoApartment(STA)
        # itself MUST still fail closed until settled.
        sta_na = RoApartment(RO_INIT_SINGLETHREADED)
        sta_na.__enter__()
        ctx_sta_na = _TestSlowCancelResource()
        raw_sta_na, probe_sta_na = ctx_sta_na.start_operation(
            mode="ignore_cancel",
            agile=False,
            progress_interval_ms=5,
        )
        raw_sta_na.cancel()
        raw_sta_na.release()
        try:
            sta_na.close()
        except RuntimeError as err:
            assert "non-agile" in str(err), err
        else:
            raise AssertionError("RoApartment(STA) closed while its own non-agile op was unsettled")

        probe_sta_na.release_hung()
        assert probe_sta_na.wait_worker_exit(5000)
        ctx_sta_na.close()
        assert not ctx_sta_na.closed_while_active
        sta_na.close()

        # 6. Clean up all remaining hung background ops before process exit.
        for ctx, probe in (
            (ctx_mta_na, probe_mta_na),
            (ctx_mta_ag, probe_mta_ag),
            (ctx_ext_sta, probe_ext_sta),
        ):
            probe.release_hung()
            assert probe.wait_worker_exit(5000)
            ctx.close()
            assert not ctx.closed_while_active

        print("owner-scoped-cancelled-drain-ok", flush=True)
    """)
    assert "owner-scoped-cancelled-drain-ok" in result.stdout


@requires_test_hooks
def test_scope_close_after_cancelled_native_completion_does_not_strand_task():
    """Closing projected_lifetime_scope() right after native cancel completion must settle terminal_future rather than stranding await task."""
    with RoApartment():
        async def run():
            cases = [
                ("async", "unstarted", "ignore_cancel", False),
                ("async", "started", "ignore_cancel", False),
                ("async_with_progress", "unstarted", "ignore_cancel", False),
                ("async_with_progress", "started", "ignore_cancel", False),
                ("async", "unstarted", "slow_cancel", False),
                ("async_with_progress", "started", "slow_cancel", False),
                ("async", "unstarted", "ignore_cancel", True),
                ("async_with_progress", "started", "ignore_cancel", True),
            ]
            for iteration in range(12):
                kind, timing, mode, release_wrapper_first = cases[iteration % len(cases)]
                reason = f"scope-close-{kind}-{timing}-{mode}-{iteration}"
                with _TestSlowCancelResource() as ctx:
                    scope = projected_lifetime_scope()
                    scope.__enter__()
                    try:
                        raw, probe = ctx.start_operation(
                            mode=mode,
                            agile=True,
                            progress_interval_ms=2,
                            cancel_delay_ms=15,
                            post_cancel_progress=2,
                        )
                        if kind == "async":
                            op = _DynWinRTAsync(raw, lambda v: v.to_string())
                        else:
                            op = _DynWinRTAsyncWithProgress(
                                raw, lambda v: v.to_string(), lambda v: v.to_string()
                            )
                            op.progress(lambda _: None)

                        task = asyncio.create_task(op)
                        if timing == "unstarted":
                            task.cancel(reason)
                            await asyncio.sleep(0)
                        else:
                            await asyncio.sleep(0)
                            task.cancel(reason)
                            await asyncio.sleep(0)

                        if release_wrapper_first:
                            # Exercise DynWinRTAsyncDriver.release_owner directly when only
                            # the driver remains tracked in the scope.
                            op.release()

                        if mode == "ignore_cancel":
                            probe.release_hung()

                        # Wait for native completion WITHOUT yielding to asyncio so
                        # scope.close() races ahead of on_complete acquiring the GIL.
                        deadline = time.monotonic() + 3.0
                        while probe.completed_invocations == 0:
                            assert time.monotonic() < deadline, f"{reason}: worker never completed"

                        closed = False
                        while not closed:
                            try:
                                scope.close()
                                closed = True
                            except RuntimeError as exc:
                                if (
                                    "still winding down" in str(exc)
                                    and time.monotonic() < deadline
                                ):
                                    continue
                                raise
                    finally:
                        scope.__exit__(None, None, None)

                    with pytest.raises(asyncio.CancelledError) as caught:
                        await asyncio.wait_for(task, timeout=3.0)
                    assert caught.value.args == (reason,)
                    assert ctx.active_ops == 0
                    assert probe.wait_worker_exit(5000)
                assert not ctx.closed_while_active

        asyncio.run(run())


@requires_test_hooks
def test_direct_op_cancel_preserves_result_driver_until_awaited():
    """Direct op.cancel() must keep scope.close() failing closed until an awaiting task consumes GetResults()."""
    with RoApartment():
        async def run():
            cases = [
                ("async", "slow_cancel"),
                ("async", "race_complete"),
                ("async_with_progress", "slow_cancel"),
                ("async_with_progress", "race_complete"),
            ]
            for iteration in range(12):
                kind, mode = cases[iteration % len(cases)]
                expected_text = f"direct-cancel-{kind}-{mode}-{iteration}"
                with _TestSlowCancelResource() as ctx:
                    scope = projected_lifetime_scope()
                    scope.__enter__()
                    try:
                        raw, probe = ctx.start_operation(
                            mode=mode,
                            agile=True,
                            progress_interval_ms=2,
                            cancel_delay_ms=15,
                            post_cancel_progress=2,
                            result_text=expected_text,
                        )
                        if kind == "async":
                            op = _DynWinRTAsync(raw, lambda v: v.to_string())
                        else:
                            op = _DynWinRTAsyncWithProgress(
                                raw, lambda v: v.to_string(), lambda v: v.to_string()
                            )
                            op.progress(lambda _: None)

                        task = asyncio.create_task(op)
                        await asyncio.sleep(0)

                        # Direct op.cancel() (NOT task.cancel()) leaves `task` in the
                        # normal await branch that still needs `driver._get_results()`.
                        op.cancel()

                        # Wait for native completion WITHOUT yielding to asyncio so
                        # scope.close() races ahead of event-loop delivery.
                        deadline = time.monotonic() + 3.0
                        while probe.completed_invocations == 0:
                            assert time.monotonic() < deadline, (
                                f"{expected_text}: worker never completed"
                            )

                        # 1. Premature scope.close() before event-loop delivery must fail
                        #    closed (retryable) without detaching `driver.operation`.
                        with pytest.raises(
                            RuntimeError, match="WinRT async future is pending"
                        ):
                            scope.close()
                        assert not scope.disposed

                        # 2. Even if `terminal_future` has settled on the loop before the
                        #    task resumes to run `_get_results()`, scope.close() must still
                        #    fail closed until `task` finishes consuming the result.
                        if mode == "slow_cancel":
                            with pytest.raises(asyncio.CancelledError):
                                await asyncio.wait_for(task, timeout=3.0)
                        else:
                            value = await asyncio.wait_for(task, timeout=3.0)
                            assert value == expected_text

                        # 3. Retry scope.close() succeeds cleanly once `task` has finished.
                        scope.close()
                        assert scope.disposed
                    finally:
                        scope.__exit__(None, None, None)

                    assert ctx.active_ops == 0
                    assert probe.wait_worker_exit(5000)
                assert not ctx.closed_while_active

            # Deterministic post-terminal_future.done() window: `terminal_future` is
            # already done on the open loop, but the coroutine has not yet resumed to
            # invoke `driver._get_results(status)` (`result_box` is still empty).
            for kind, mode in cases:
                expected_text = f"post-done-{kind}-{mode}"
                with _TestSlowCancelResource() as ctx:
                    scope = projected_lifetime_scope()
                    scope.__enter__()
                    try:
                        raw, probe = ctx.start_operation(
                            mode=mode,
                            agile=True,
                            progress_interval_ms=2,
                            cancel_delay_ms=10,
                            post_cancel_progress=1,
                            result_text=expected_text,
                        )
                        if kind == "async":
                            op = _DynWinRTAsync(raw, lambda v: v.to_string())
                        else:
                            op = _DynWinRTAsyncWithProgress(
                                raw, lambda v: v.to_string(), lambda v: v.to_string()
                            )
                            op.progress(lambda _: None)

                        yielded = op.send(None)
                        assert isinstance(yielded, asyncio.Future)
                        settled = asyncio.Event()
                        yielded.add_done_callback(lambda _: settled.set())

                        op.cancel()
                        await asyncio.wait_for(settled.wait(), timeout=3.0)
                        assert yielded.done()

                        with pytest.raises(
                            RuntimeError, match="WinRT async future is pending"
                        ):
                            scope.close()
                        assert not scope.disposed

                        if mode == "slow_cancel":
                            with pytest.raises(asyncio.CancelledError):
                                op.send(None)
                        else:
                            with pytest.raises(StopIteration) as stop_info:
                                op.send(None)
                            assert stop_info.value.value == expected_text

                        scope.close()
                        assert scope.disposed
                    finally:
                        scope.__exit__(None, None, None)

                    assert ctx.active_ops == 0
                    assert probe.wait_worker_exit(5000)
                assert not ctx.closed_while_active

        asyncio.run(run())


def test_wait_and_wait_terminal_synchronize_concurrent_asyncio_import_subprocess():
    """loaded_asyncio must keep cold imports asyncio-free and synchronize with concurrent `import asyncio`."""
    result = _run_child("""
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        import importlib.abc
        import importlib.machinery
        import sys
        import threading
        import time

        assert "asyncio" not in sys.modules
        from dynwinrt import (
            DynWinRTMethodSig, DynWinRTType, DynWinRTValue, RoApartment, WinGUID,
        )
        from dynwinrt.dynwinrt import _DynWinRTAsyncWithProgress
        assert "asyncio" not in sys.modules

        http_release = threading.Event()
        request_entered = threading.Event()

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                request_entered.set()
                http_release.wait(10.0)
                body = b"concurrent-import-ok"
                self.send_response(200)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        host, port = server.server_address
        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()
        try:
            with RoApartment():
                uri_factory_iid = WinGUID.parse("44a9796f-723e-4fdf-a218-033e75b0c084")
                client_iid = WinGUID.parse("7fda1151-3574-4880-a8ba-e6b1e0061f3d")
                ref_u64 = DynWinRTType.parameterized(
                    WinGUID.parse("61c17706-2d65-11e0-9ae8-d48564015472"),
                    [DynWinRTType.u64_type()],
                )
                stage = DynWinRTType.enum_type("Windows.Web.Http.HttpProgressStage")
                progress_struct = DynWinRTType.struct_type(
                    "Windows.Web.Http.HttpProgress",
                    [
                        stage,
                        DynWinRTType.u64_type(),
                        ref_u64,
                        DynWinRTType.u64_type(),
                        ref_u64,
                        DynWinRTType.u32_type(),
                    ],
                )
                uri_factory_t = DynWinRTType.register_interface(
                    "Tests.IUriFactoryAsyncioImportRace", uri_factory_iid
                ).add_method(
                    "CreateUri",
                    DynWinRTMethodSig()
                    .add_in(DynWinRTType.hstring())
                    .add_out(DynWinRTType.object()),
                )
                client_t = DynWinRTType.register_interface(
                    "Tests.IHttpClientAsyncioImportRace", client_iid
                )
                for name in (
                    "DeleteAsync",
                    "GetAsync",
                    "GetWithOptionAsync",
                    "GetBufferAsync",
                    "GetInputStreamAsync",
                ):
                    client_t = client_t.add_method(name, DynWinRTMethodSig())
                client_t = client_t.add_method(
                    "GetStringAsync",
                    DynWinRTMethodSig()
                    .add_in(DynWinRTType.object())
                    .add_out(
                        DynWinRTType.i_async_operation_with_progress(
                            DynWinRTType.hstring(), progress_struct
                        )
                    ),
                )
                uri_factory = DynWinRTValue.activation_factory(
                    "Windows.Foundation.Uri"
                ).cast(uri_factory_iid)
                client = DynWinRTValue.activation_factory(
                    "Windows.Web.Http.HttpClient"
                ).activate()
                client_view = client.cast(client_iid)

                def start_op(tag):
                    uri = uri_factory_t.method(6).invoke(
                        uri_factory,
                        [DynWinRTValue.from_hstring(f"http://{host}:{port}/data/{tag}")],
                    )
                    try:
                        raw = client_t.method(11).invoke(client_view, [uri])
                    finally:
                        uri.release()
                    op = _DynWinRTAsyncWithProgress(
                        raw, lambda v: v.to_string(), lambda v: v
                    )
                    return raw, op

                # 1. Zero-import fast path: wait_terminal() and wait() must not import asyncio.
                raw1, op1 = start_op("fast")
                assert request_entered.wait(5.0)
                assert op1.wait_terminal(0.0) is False
                assert "asyncio" not in sys.modules
                http_release.set()
                assert op1.wait() == "concurrent-import-ok"
                assert "asyncio" not in sys.modules
                op1.release()
                raw1.release()

                # 2. Concurrent partially initialized `import asyncio`: wait() and wait_terminal()
                #    must synchronize via Python's per-module import lock instead of raising
                #    AttributeError on the half-initialized module.
                http_release.clear()
                request_entered.clear()
                import_entered = threading.Event()
                import_release = threading.Event()

                class _PausedAsyncioLoader(importlib.abc.Loader):
                    def __init__(self, inner):
                        self._inner = inner

                    def create_module(self, spec):
                        if hasattr(self._inner, "create_module"):
                            return self._inner.create_module(spec)
                        return None

                    def exec_module(self, module):
                        import_entered.set()
                        assert import_release.wait(5.0), "import_release timed out"
                        return self._inner.exec_module(module)

                class _PausedAsyncioFinder(importlib.abc.MetaPathFinder):
                    def find_spec(self, fullname, path, target=None):
                        if fullname != "asyncio":
                            return None
                        sys.meta_path.remove(self)
                        spec = importlib.machinery.PathFinder.find_spec(
                            fullname, path, target
                        )
                        if spec is not None and spec.loader is not None:
                            spec.loader = _PausedAsyncioLoader(spec.loader)
                        return spec

                sys.meta_path.insert(0, _PausedAsyncioFinder())

                raw2, op2 = start_op("wait")
                raw3, op3 = start_op("wait-terminal")
                assert request_entered.wait(5.0)

                errors = []
                results = {}

                def run_import():
                    try:
                        import asyncio as _asyncio
                        results["import"] = hasattr(_asyncio, "get_running_loop")
                    except BaseException as exc:
                        errors.append(("import", exc))

                def run_wait():
                    try:
                        results["wait"] = op2.wait()
                    except BaseException as exc:
                        errors.append(("wait", exc))

                def run_wait_terminal():
                    try:
                        results["wait_terminal"] = op3.wait_terminal(5.0)
                    except BaseException as exc:
                        errors.append(("wait_terminal", exc))

                t_import = threading.Thread(target=run_import)
                t_import.start()
                assert import_entered.wait(5.0), "paused asyncio import never started"
                assert "asyncio" in sys.modules
                assert not hasattr(sys.modules["asyncio"], "get_running_loop")

                t_wait = threading.Thread(target=run_wait)
                t_wt = threading.Thread(target=run_wait_terminal)
                t_wait.start()
                t_wt.start()

                time.sleep(0.05)
                assert not errors, f"unexpected early errors while asyncio importing: {errors}"

                import_release.set()
                http_release.set()
                t_import.join(timeout=10)
                t_wait.join(timeout=10)
                t_wt.join(timeout=10)
                assert not t_import.is_alive()
                assert not t_wait.is_alive()
                assert not t_wt.is_alive()
                assert not errors, f"concurrent asyncio import errors: {errors}"
                assert results == {
                    "import": True,
                    "wait": "concurrent-import-ok",
                    "wait_terminal": True,
                }

                op2.release()
                raw2.release()
                op3.release()
                raw3.release()
                client_view.release()
                client.release()
                uri_factory.release()
        finally:
            http_release.set()
            server.shutdown()
            server.server_close()
            server_thread.join(timeout=5)
        print("concurrent-asyncio-import-ok", flush=True)
    """)
    assert "concurrent-asyncio-import-ok" in result.stdout




