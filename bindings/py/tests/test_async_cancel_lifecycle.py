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
        raw = statics.method(6).invoke(
            factory, [DynWinRTValue.from_hstring(str(path))]
        )
        op = _DynWinRTAsync(raw, lambda v: v)
        for bad in (-1.0, float("nan"), float("inf")):
            with pytest.raises(ValueError, match="non-negative finite"):
                op.wait_terminal(bad)
            with pytest.raises(ValueError, match="non-negative finite"):
                raw.wait_terminal(bad)
        assert op.wait_terminal(5.0) is True
        assert raw.wait_terminal(0.0) is True
        op.release()
        raw.release()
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
                with pytest.raises(asyncio.CancelledError):
                    await op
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
        from dynwinrt import RoApartment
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

                # Calling wait() after cancel+wait_terminal must raise CancelledError (not E_ILLEGAL_METHOD_CALL or E_ILLEGAL_DELEGATE_ASSIGNMENT).
                try:
                    raw.wait()
                except asyncio.CancelledError:
                    pass
                else:
                    raise AssertionError("expected CancelledError from raw.wait()")

                raw.release()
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

