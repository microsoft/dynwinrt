# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Isolated, real PropertySet MapChanged/apartment lifetime regressions."""

import argparse
import os
import sys
import threading


def blocked_close(action):
    try:
        action()
    except RuntimeError as error:
        message = str(error)
        assert 'synchronous native callback' in message, message
        assert 'retry after the callback' in message, message
    else:
        raise AssertionError('final apartment uninitialization succeeded in a native callback')


def run_case(generated, mode, scenario):
    sys.path.insert(0, os.path.join(os.path.abspath(generated), "src"))
    import dynwinrt as dw
    from dynwinrt.dynwinrt import _dynwinrt_track_native
    from python_bindings import PropertySet

    class TrackedOwner:
        def __init__(self):
            self.releases = 0

        def release(self):
            self.releases += 1

    def switch_models():
        with dw.RoApartment(1 - mode) as opposite:
            assert 'active=true' in repr(opposite)

    def dispose(mapping, token):
        mapping.off_map_changed(token)
        dw.release_projected(mapping)

    def callback_pending_only():
        from dynwinrt.dynwinrt import _managed_apartment_depth

        assert _managed_apartment_depth() == 1
        try:
            dw.retry_pending_apartment_close()
        except RuntimeError as error:
            assert 'no failed RoApartment close' in str(error), error
        else:
            raise AssertionError('cleanup retry consumed a callback-deferred apartment')
        assert _managed_apartment_depth() == 1

    def foreign_error(action):
        errors = []

        def on_foreign_thread():
            try:
                action()
            except BaseException as error:
                errors.append(error)

        thread = threading.Thread(target=on_foreign_thread)
        thread.start()
        thread.join(timeout=5)
        assert not thread.is_alive() and len(errors) == 1, errors
        assert type(errors[0]) is RuntimeError, errors[0]
        return str(errors[0])

    if scenario in ('close', 'exit'):
        apartment = dw.RoApartment(mode)
        apartment.__enter__()
        events = []
        retained = []
        tracked = _dynwinrt_track_native(TrackedOwner())

        def on_changed(sender, args):
            events.append(args.key)
            if not retained:
                retained.extend((sender, args))
            assert sender[args.key] is None
            if scenario == 'close':
                blocked_close(apartment.close)
            else:
                blocked_close(lambda: apartment.__exit__(None, None, None))
            assert 'active=true' in repr(apartment)
            assert tracked.releases == 0 and not mapping._obj.is_released()
            assert args.key in sender

        mapping = PropertySet()
        token = mapping.on_map_changed(on_changed)
        mapping.insert('first', None)
        mapping.insert('second', None)
        assert events == ['first', 'second'], events
        assert tracked.releases == 0
        sender, args = retained
        assert args.key == 'first' and sender['first'] is None
        dispose(mapping, token)
        dw.release_projected(args)
        dw.release_projected(sender)
        if scenario == 'close':
            apartment.close()
            apartment.close()
        else:
            assert apartment.__exit__(None, None, None) is False
        assert 'active=false' in repr(apartment)
        assert tracked.releases == 1
        switch_models()

    elif scenario == 'nested':
        outer = dw.RoApartment(mode)
        inner = dw.RoApartment(mode)
        outer.__enter__()
        inner.__enter__()
        events = []
        tracked = _dynwinrt_track_native(TrackedOwner())

        def on_changed(sender, args):
            events.append(args.key)
            inner.close()
            assert 'active=false' in repr(inner)
            blocked_close(outer.close)
            assert tracked.releases == 0
            assert 'active=true' in repr(outer)
            assert sender[args.key] is None

        mapping = PropertySet()
        token = mapping.on_map_changed(on_changed)
        mapping.insert('nested', None)
        assert events == ['nested'], events
        dispose(mapping, token)
        outer.close()
        assert tracked.releases == 1
        switch_models()

    elif scenario == 'manual':
        dw.ro_initialize(mode)
        dw.ro_initialize(mode)
        events = []
        tracked = _dynwinrt_track_native(TrackedOwner())

        def on_changed(sender, args):
            events.append(args.key)
            dw.ro_uninitialize()
            blocked_close(dw.ro_uninitialize)
            assert tracked.releases == 0
            assert sender[args.key] is None

        mapping = PropertySet()
        token = mapping.on_map_changed(on_changed)
        mapping.insert('manual', None)
        assert events == ['manual'], events
        dispose(mapping, token)
        dw.ro_uninitialize()
        assert tracked.releases == 1
        switch_models()

    elif scenario == 'pending':
        outer = dw.RoApartment(mode)
        outer.__enter__()
        events = []

        def on_changed(sender, args):
            events.append(args.key)

            def unnamed_context():
                with dw.RoApartment(mode):
                    outer.close()

            blocked_close(unnamed_context)
            assert 'active=false' in repr(outer)
            try:
                dw.RoApartment.recover_pending()
            except RuntimeError as error:
                assert 'after' in str(error), error
            else:
                raise AssertionError('pending apartment recovered inside its native callback')
            assert sender[args.key] is None

        mapping = PropertySet()
        token = mapping.on_map_changed(on_changed)
        mapping.insert('pending', None)
        assert events == ['pending'], events
        callback_pending_only()

        wrong_thread = []

        def recover_on_wrong_thread():
            try:
                dw.RoApartment.recover_pending()
            except RuntimeError as error:
                wrong_thread.append(str(error))

        thread = threading.Thread(target=recover_on_wrong_thread)
        thread.start()
        thread.join(timeout=5)
        assert not thread.is_alive() and len(wrong_thread) == 1, wrong_thread
        assert 'on this thread' in wrong_thread[0], wrong_thread

        recovered = dw.RoApartment.recover_pending()
        assert 'active=true' in repr(recovered)
        try:
            dw.RoApartment.recover_pending()
        except RuntimeError as error:
            assert 'no dropped RoApartment' in str(error), error
        else:
            raise AssertionError('recovered the same pending apartment twice')
        dispose(mapping, token)
        recovered.close()
        switch_models()

    elif scenario == 'drop':
        outer = dw.RoApartment(mode)
        outer.__enter__()
        inner = dw.RoApartment(mode)
        inner.__enter__()

        def on_changed(sender, args):
            outer.close()
            inner_holder.pop()
            assert sender[args.key] is None

        inner_holder = [inner]
        del inner
        mapping = PropertySet()
        token = mapping.on_map_changed(on_changed)
        mapping.insert('dropped', None)
        callback_pending_only()
        recovered = dw.RoApartment.recover_pending()
        dispose(mapping, token)
        recovered.close()
        switch_models()

    elif scenario == 'pending_error':
        outer = dw.RoApartment(mode)
        outer.__enter__()
        unraisable = []
        original_hook = sys.unraisablehook
        sys.unraisablehook = unraisable.append

        def on_changed(_sender, _args):
            with dw.RoApartment(mode):
                outer.close()

        mapping = PropertySet()
        token = mapping.on_map_changed(on_changed)
        try:
            try:
                mapping.insert('pending-error', None)
            except OSError:
                pass
        finally:
            sys.unraisablehook = original_hook
        assert len(unraisable) == 1, unraisable
        assert isinstance(unraisable[0].exc_value, RuntimeError)
        assert 'synchronous native callback' in str(unraisable[0].exc_value)
        unraisable.clear()
        assert 'active=false' in repr(outer)
        callback_pending_only()
        recovered = dw.RoApartment.recover_pending()
        dispose(mapping, token)
        recovered.close()
        switch_models()

    elif scenario == 'foreign_enter':
        apartment = dw.RoApartment(mode)
        message = foreign_error(apartment.__enter__)
        assert 'OS thread where RoApartment was created' in message, message
        assert 'active=false' in repr(apartment)
        apartment.__enter__()
        mapping = PropertySet()
        dw.release_projected(mapping)
        apartment.close()
        switch_models()

    elif scenario in ('foreign_close', 'foreign_exit', 'foreign_manual'):
        apartment = dw.RoApartment(mode)
        apartment.__enter__()
        events = []
        mapping = PropertySet()
        token = mapping.on_map_changed(lambda _sender, args: events.append(args.key))
        if scenario == 'foreign_close':
            message = foreign_error(apartment.close)
        elif scenario == 'foreign_exit':
            message = foreign_error(lambda: apartment.__exit__(None, None, None))
        else:
            message = foreign_error(dw.ro_uninitialize)
            try:
                dw.ro_uninitialize()
            except RuntimeError as error:
                assert 'requires a successful ro_initialize()' in str(error), error
            else:
                raise AssertionError('manual uninitialize consumed a RoApartment context')
        if scenario == 'foreign_manual':
            assert 'requires a successful ro_initialize()' in message, message
        else:
            assert 'OS thread where RoApartment was created' in message, message
        assert 'active=true' in repr(apartment)
        mapping.insert('owner-still-active', None)
        assert events == ['owner-still-active'], events
        dispose(mapping, token)
        apartment.close()
        switch_models()

    elif scenario == 'foreign_drop':
        apartment = dw.RoApartment(mode)
        apartment.__enter__()
        events = []

        def on_changed(_sender, args):
            events.append(args.key)
            try:
                dw.RoApartment.recover_pending()
            except RuntimeError as error:
                assert 'native callback' in str(error), error
            else:
                raise AssertionError('foreign-dropped apartment recovered in a native callback')

        mapping = PropertySet()
        token = mapping.on_map_changed(on_changed)
        holder = [apartment]
        del apartment

        def drop_on_foreign_thread():
            value = holder.pop()
            del value

        thread = threading.Thread(target=drop_on_foreign_thread)
        thread.start()
        thread.join(timeout=5)
        assert not thread.is_alive() and not holder, holder
        mapping.insert('owner-still-active', None)
        assert events == ['owner-still-active'], events
        callback_pending_only()
        dispose(mapping, token)
        recovered = dw.RoApartment.recover_pending()
        assert 'active=true' in repr(recovered)
        recovered.close()
        switch_models()

    elif scenario in ('cleanup_retry', 'cleanup_recover'):
        from dynwinrt.dynwinrt import _dynwinrt_track_native, _managed_apartment_depth

        class FailingOwner:
            def __init__(self):
                self.attempts = 0

            def release(self):
                self.attempts += 1
                if self.attempts == 1:
                    raise RuntimeError('owner release failed')
                if scenario == 'cleanup_retry':
                    for action in (dw.retry_pending_apartment_close, dw.RoApartment.recover_pending):
                        try:
                            action()
                        except RuntimeError as error:
                            assert 'already in progress' in str(error), error
                        else:
                            raise AssertionError('a reentrant pending helper double-consumed the lease')

        try:
            with dw.RoApartment(mode):
                mapping = PropertySet()
                dw.release_projected(mapping)
                owner = _dynwinrt_track_native(FailingOwner())
        except RuntimeError as error:
            assert str(error) == 'owner release failed', error
        else:
            raise AssertionError('an unnamed context hid its owner-drain failure')
        assert owner.attempts == 1 and _managed_apartment_depth() == 1
        if scenario == 'cleanup_retry':
            dw.retry_pending_apartment_close()
        else:
            recovered = dw.RoApartment.recover_pending()
            assert f'apartment_type={mode}, active=true' in repr(recovered)
            try:
                dw.retry_pending_apartment_close()
            except RuntimeError as error:
                assert 'no failed RoApartment close' in str(error), error
            else:
                raise AssertionError('cleanup retry consumed an already recovered lease')
            assert _managed_apartment_depth() == 1 and owner.attempts == 1
            recovered.close()
        assert owner.attempts == 2 and _managed_apartment_depth() == 0
        for action in (dw.retry_pending_apartment_close, dw.RoApartment.recover_pending):
            try:
                action()
            except RuntimeError:
                pass
            else:
                raise AssertionError('a completed apartment lease was consumed twice')
        switch_models()

    elif scenario == 'exception':
        apartment = dw.RoApartment(mode)
        apartment.__enter__()
        unraisable = []
        original_hook = sys.unraisablehook
        sys.unraisablehook = unraisable.append

        def on_changed(_sender, _args):
            blocked_close(apartment.close)
            raise ValueError('handler failed after blocked close')

        mapping = PropertySet()
        token = mapping.on_map_changed(on_changed)
        try:
            try:
                mapping.insert('failed', None)
            except OSError:
                pass
        finally:
            sys.unraisablehook = original_hook
        assert len(unraisable) == 1, unraisable
        assert isinstance(unraisable[0].exc_value, ValueError)
        assert 'handler failed after blocked close' in str(unraisable[0].exc_value)
        mapping.off_map_changed(token)
        unraisable.clear()
        events = []
        token = mapping.on_map_changed(lambda _sender, args: events.append(args.key))
        mapping.insert('after', None)
        assert events == ['after'], events
        dispose(mapping, token)
        apartment.close()
        switch_models()

    else:
        raise AssertionError(f'unknown apartment scenario: {scenario}')

    print(f'PASS {scenario} apartment={mode}', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--generated', required=True)
    parser.add_argument('--mode', type=int, choices=[0, 1], required=True)
    parser.add_argument(
        '--scenario',
        choices=[
            'close', 'exit', 'nested', 'manual', 'pending', 'drop',
            'pending_error', 'exception', 'foreign_enter', 'foreign_close',
            'foreign_exit', 'foreign_manual', 'foreign_drop',
            'cleanup_retry', 'cleanup_recover',
        ],
        required=True,
    )
    args = parser.parse_args()
    sys.path.insert(0, os.path.dirname(__file__))
    from runtime_diagnostics import watch_diagnostics
    from dynwinrt import get_runtime_diagnostics

    with watch_diagnostics("winrt", get_runtime_diagnostics):
        run_case(args.generated, args.mode, args.scenario)
